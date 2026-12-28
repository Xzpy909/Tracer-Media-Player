//! AV2: the adapter for `av2-tracer`, and files that hold nothing else.
//!
//! A packet can have several temporal units, each of which gives one picture,
//! but often a later one. The packet only tells a single time.

use std::collections::{BTreeSet, VecDeque};
use std::io::Read;
use std::ops::Range;

use av2_tracer::{ChromaLayout, ChromaPosition, DecodeError, Frame, StreamReader};

use super::source::SourceError;
use super::video::{Adapter, Plane};
use super::{
    ALWAYS, Codec, Coding, Color, Packet, Picture, Stream, StreamKind, Trouble, TroubleKind,
    VideoFormat, guard,
};

const SECOND: i64 = 1_000_000_000;
/// OBU files do not say how fast they are. The program of the reference
/// software takes this.
const OBU_RATE: (u32, u32) = (30, 1);

// Types of OBUs, as in the AV2 specification.
const SEQUENCE_HEADER: u8 = 1;
const TEMPORAL_DELIMITER: u8 = 2;
const CLOSED_LOOP_KEY: u8 = 4;
const OPEN_LOOP_KEY: u8 = 5;
/// Those that are shown before an open key frame, but come after it.
const LEADING: [u8; 3] = [6, 11, 13];

/// The OBUs of a packet: their types, and all their bytes with the size in front.
/// It ends where the data makes no sense.
fn obus(data: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let mut rest = data;
    std::iter::from_fn(move || {
        let (mut size, mut length) = (0, 0);
        loop {
            let byte = *rest.get(length)?;
            size |= usize::from(byte & 127) << (7 * length);
            length += 1;
            if byte & 128 == 0 {
                break;
            }
            if length == 4 {
                return None;
            }
        }
        let kind = rest.get(length)? >> 2 & 31;
        let (obu, after) = rest.split_at_checked(length + size)?;
        rest = after;
        (size > 0).then_some((kind, obu))
    })
}

fn has(data: &[u8], kinds: &[u8]) -> bool {
    obus(data).any(|(kind, _)| kinds.contains(&kind))
}

/// Splits a packet into its temporal units.
fn units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = vec![0];
    let mut position = 0;
    for (kind, obu) in obus(data) {
        if kind == TEMPORAL_DELIMITER && position > 0 {
            starts.push(position);
        }
        position += obu.len();
    }
    starts.push(data.len());
    let ranges = starts.windows(2).map(|pair| &data[pair[0]..pair[1]]);
    ranges.filter(|unit| !unit.is_empty()).collect()
}

/// The sequence headers of a packet, which are what a decoder needs first.
pub(super) fn sequence_headers(data: &[u8]) -> Option<Vec<u8>> {
    let headers = obus(data).filter(|&(kind, _)| kind == SEQUENCE_HEADER);
    let headers: Vec<u8> = headers.flat_map(|(_, obu)| obu).copied().collect();
    (!headers.is_empty()).then_some(headers)
}

/// The OBUs in an `av2C` box, after its version and how many there are.
pub(super) fn config_in_mp4(config: &[u8]) -> Option<Vec<u8>> {
    sequence_headers(config.get(2..)?)?;
    config.get(2..).map(<[u8]>::to_vec)
}

/// How long a picture takes, from the times of the first packets. Some of these
/// have several pictures, but not all of them.
pub(super) fn picture_duration(mut times: Vec<i64>) -> Option<i64> {
    times.sort_unstable();
    times.dedup();
    let first = *times.first()?;
    let shortest = times.windows(2).map(|pair| pair[1] - pair[0]).min()? as f64;
    // Times can be rounded, which matters less from far away.
    let duration = times[1..].iter().fold(shortest, |duration, time| {
        let distance = (time - first) as f64;
        distance / (distance / duration).round().max(1.0)
    });
    Some(duration.round() as i64)
}

/// Decodes AV2, and finds out which picture belongs to which packet.
pub(super) struct Av2 {
    decoder: av2_tracer::Decoder,
    config: Vec<u8>,
    /// The time of the packet that comes next.
    time: Option<i64>,
    /// The last time of a packet that had one.
    last_time: i64,
    /// Times and tags of packets that still wait for their picture. The pictures
    /// come out in the order of time.
    expected: BTreeSet<(i64, i64)>,
    ready: VecDeque<(Option<i64>, Frame)>,
    /// Which one to show, if there are several videos in the stream.
    number: Option<u8>,
    is_at_start: bool,
    /// Whether to leave out pictures that need what was before the start.
    skips_leading: bool,
    /// Whether something failed since the last key frame.
    has_failed: bool,
}

impl Av2 {
    pub fn new(config: Option<&[u8]>) -> Av2 {
        let mut av2 = Av2 {
            decoder: av2_tracer::Decoder::new(),
            config: config.unwrap_or_default().to_vec(),
            time: None,
            last_time: 0,
            expected: BTreeSet::new(),
            ready: VecDeque::new(),
            number: None,
            is_at_start: true,
            skips_leading: false,
            has_failed: false,
        };
        av2.reset();
        av2
    }

    /// Takes the pictures of a temporal unit or of the end. With `key`, the last one
    /// is that of a key frame with this time.
    fn add(&mut self, frames: Vec<Frame>, key: Option<i64>) {
        if self.number.is_none() {
            self.number = frames.iter().map(Frame::stream).min();
        }
        let mut chosen: Vec<Frame> = Vec::new();
        for frame in frames {
            if Some(frame.stream()) != self.number {
                continue;
            }
            // Of several versions of a picture, the last one is the best.
            match chosen.last_mut() {
                Some(last) if last.layer() < frame.layer() => *last = frame,
                _ => chosen.push(frame),
            }
        }
        let count = chosen.len();
        for (index, frame) in chosen.into_iter().enumerate() {
            if let Some(time) = key.filter(|_| index + 1 == count) {
                // Earlier packets will not get their pictures any more.
                self.expected.retain(|&(expected, _)| expected >= time);
            }
            // Without a packet, it follows the picture before.
            let tag = self.expected.pop_first().map(|(_, tag)| tag);
            self.ready.push_back((tag, frame));
        }
    }
}

fn trouble(error: DecodeError) -> Trouble {
    let kind = match error {
        DecodeError::Unsupported(_) => TroubleKind::Unsupported,
        DecodeError::MissingReference => TroubleKind::Missing,
        _ => TroubleKind::Damaged,
    };
    Trouble::new(kind, error)
}

impl Adapter for Av2 {
    fn set_time(&mut self, time: Option<i64>) {
        self.time = time;
    }

    fn decode(&mut self, data: &[u8], tag: i64) -> Result<(), Trouble> {
        // Packets without a time keep their order.
        let time = self.time.unwrap_or(self.last_time);
        self.last_time = time;
        let mut is_expected = true;
        let mut result = Ok(());
        for (index, unit) in units(data).into_iter().enumerate() {
            if std::mem::take(&mut self.is_at_start) {
                self.skips_leading = has(unit, &[OPEN_LOOP_KEY]);
                // Then the time is that of a picture which is left out.
                is_expected = !(self.skips_leading && has(data, &LEADING));
            } else if self.skips_leading {
                if has(unit, &LEADING) {
                    is_expected &= index > 0;
                    continue;
                }
                self.skips_leading = false;
            }
            if std::mem::take(&mut is_expected) {
                self.expected.insert((time, tag));
            }
            let is_key = index == 0 && has(unit, &[CLOSED_LOOP_KEY]);
            match self.decoder.decode(unit) {
                Ok(frames) => {
                    let key = (is_key && self.has_failed).then_some(time);
                    self.has_failed &= !is_key;
                    self.add(frames, key);
                }
                Err(error) => {
                    self.has_failed = true;
                    self.expected.remove(&(time, tag));
                    result = result.and(Err(trouble(error)));
                }
            }
        }
        result
    }

    fn next(&mut self) -> Result<Option<Picture>, Trouble> {
        let Some((tag, frame)) = self.ready.pop_front() else {
            return Ok(None);
        };
        let color = frame.color();
        let codes = (color.primaries, color.transfer, color.matrix);
        // The container may know better than a video that says nothing.
        let is_unknown = codes == (2, 2, 2) && !color.full_range;
        let position = color.chroma_position;
        let planes = frame.planes();
        let planes = planes.map(|plane| Plane::words(plane.width(), plane.height(), plane.rows()));
        Ok(Some(Picture {
            tag,
            width: frame.width(),
            height: frame.height(),
            chroma_shift: chroma_shift(frame.layout()).unwrap_or((0, 0)),
            depth: (frame.bit_depth(), frame.bit_depth()),
            planes: planes.collect(),
            color: Color {
                primaries: color.primaries,
                transfer: color.transfer,
                matrix: color.matrix,
                full_range: (!is_unknown).then_some(color.full_range),
            },
            is_chroma_at_edge: (
                !matches!(
                    position,
                    ChromaPosition::Center | ChromaPosition::Top | ChromaPosition::Bottom
                ),
                matches!(position, ChromaPosition::TopLeft | ChromaPosition::Top),
            ),
            is_damaged: false,
        }))
    }

    fn flush(&mut self) {
        let frames = self.decoder.finish();
        self.add(frames, None);
    }

    fn reset(&mut self) {
        self.decoder = av2_tracer::Decoder::new();
        self.expected.clear();
        self.ready.clear();
        self.last_time = 0;
        self.is_at_start = true;
        self.skips_leading = false;
        self.has_failed = false;
        // If it is wrong, the packets have their own.
        let _ = self.decoder.decode(&self.config);
    }
}

/// How much smaller the color planes are, or `None` without color.
pub(super) fn chroma_shift(layout: ChromaLayout) -> Option<(u8, u8)> {
    let (x, y) = layout.shifts();
    (layout.planes() > 1).then_some((x as u8, y as u8))
}

/// An IVF or OBU file, as `av2-tracer` splits it. All of it is in memory.
pub(super) struct Av2File {
    data: Vec<u8>,
    packets: Vec<Entry>,
    next: usize,
    /// What is wrong after the last packet.
    error: Option<DecodeError>,
    is_ivf: bool,
}

struct Entry {
    place: Range<usize>,
    /// Without one, it follows the packets before.
    time: Option<i64>,
    is_key: bool,
}

impl From<DecodeError> for SourceError {
    fn from(error: DecodeError) -> SourceError {
        SourceError {
            tracer: Some("av2-tracer"),
            what: error.to_string(),
            is_final: true,
        }
    }
}

impl Av2File {
    /// Whether a file that starts like this is one of them.
    pub fn detect(start: &[u8]) -> bool {
        if start.starts_with(b"DKIF") {
            return start.get(8..12) == Some(b"AV02");
        }
        let first = obus(start).next();
        let is_delimiter = |(kind, obu): (u8, &[u8])| kind == TEMPORAL_DELIMITER && obu.len() <= 3;
        // Other data can start with the same bytes.
        first.is_some_and(is_delimiter)
            && guard(|| Ok(av2_tracer::read_info(start))).is_ok_and(|info| info.is_ok())
    }

    /// Reads the file, and gives its stream and how long it is.
    pub fn open(mut file: impl Read) -> Result<(Av2File, Stream, i64), SourceError> {
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;
        let is_ivf = data.starts_with(b"DKIF");
        let mut reader = StreamReader::new(&data)?;
        let (count, seconds) = reader.frame_rate().unwrap_or(OBU_RATE);
        let nanoseconds = |ticks: u64| {
            let time = i128::from(ticks) * i128::from(SECOND) * i128::from(seconds);
            i64::try_from(time / i128::from(count)).unwrap_or(i64::MAX / 4)
        };
        let (mut packets, mut error, mut pictures) = (Vec::new(), None, 0);
        for packet in &mut reader {
            let packet = match packet {
                Ok(packet) => packet,
                Err(found) => {
                    error = Some(found);
                    break;
                }
            };
            let start = packet.as_ptr().addr() - data.as_ptr().addr();
            let first = units(packet).into_iter().next().unwrap_or_default();
            let is_key = packets.is_empty() || has(first, &[CLOSED_LOOP_KEY]);
            let time = if is_ivf {
                let ticks = data[..start].last_chunk().copied().unwrap_or_default();
                Some(nanoseconds(u64::from_le_bytes(ticks)))
            } else {
                // Everything before a key frame is shown before it.
                is_key.then(|| nanoseconds(pictures))
            };
            packets.push(Entry {
                place: start..start + packet.len(),
                time,
                is_key,
            });
            pictures += 1;
        }
        let times = || packets.iter().filter_map(|packet| packet.time);
        let usual = nanoseconds(1).max(1);
        let duration = if is_ivf {
            picture_duration(times().take(super::source::LOOK).collect()).unwrap_or(usual)
        } else {
            usual
        };
        let first = packets.first().map_or(0..0, |packet| packet.place.clone());
        let config = sequence_headers(&data[first]);
        let info = config.as_deref().map(av2_tracer::read_info).transpose()?;
        let mut size = info.map_or((0, 0), |info| (info.max_width, info.max_height));
        let mut end = nanoseconds(pictures);
        if is_ivf {
            let number = |at: usize| u32::from(u16::from_le_bytes([data[at], data[at + 1]]));
            let written = (number(12), number(14));
            if written.0 > 0 && written.1 > 0 {
                size = written;
            }
            let last = packets.last().map_or(0..0, |packet| packet.place.clone());
            let rest = units(&data[last]).len() as i64;
            let last = packets.last().and_then(|packet| packet.time).unwrap_or(0);
            let end_of_last = last.saturating_add(duration.saturating_mul(rest));
            end = times()
                .max()
                .unwrap_or(0)
                .saturating_add(duration)
                .max(end_of_last);
        }
        let stream = Stream {
            index: 0,
            kind: StreamKind::Video,
            codec: Codec::Av2,
            codec_name: "AV2".into(),
            config,
            language: None,
            title: None,
            is_default: true,
            is_forced: false,
            captions: None,
            video: Some(VideoFormat {
                width: size.0,
                height: size.1,
                pixel_aspect: 1.0,
                rotation: 0,
                frame_duration: Some(duration),
                color: Color::UNKNOWN,
                coding: Coding {
                    width: size.0,
                    height: size.1,
                    fourcc: None,
                    bits_per_pixel: None,
                    has_decoding_times: false,
                },
            }),
            audio: None,
            has_start_codes: false,
            blocked: None,
        };
        let file = Av2File {
            data,
            packets,
            next: 0,
            error,
            is_ivf,
        };
        Ok((file, stream, end))
    }

    pub fn format(&self) -> &'static str {
        if self.is_ivf { "IVF" } else { "OBU" }
    }

    /// Goes to the last key frame at or before a time.
    pub fn seek(&mut self, time: i64) {
        let is_before = |packet: &Entry| packet.is_key && packet.time.is_some_and(|t| t <= time);
        self.next = self.packets.iter().rposition(is_before).unwrap_or(0);
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>, SourceError> {
        let Some(entry) = self.packets.get(self.next) else {
            return self
                .error
                .take()
                .map_or(Ok(None), |error| Err(error.into()));
        };
        self.next += 1;
        Ok(Some(Packet {
            stream: 0,
            time: entry.time,
            duration: None,
            is_key: entry.is_key,
            shown: ALWAYS,
            trim_start: 0,
            trim_end: 0,
            addition: None,
            data: self.data[entry.place.clone()].to_vec(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DELIMITER: [u8; 2] = [1, TEMPORAL_DELIMITER << 2];

    #[test]
    fn splits_packets() {
        let first = [&DELIMITER[..], &[2, SEQUENCE_HEADER << 2, 7], &[1, 7 << 2]].concat();
        let second = [&DELIMITER[..], &[2, 7 << 2, 9]].concat();
        let packet = [&first[..], &second].concat();
        assert_eq!(units(&packet), [&first[..], &second]);
        // MP4 files leave the delimiters out.
        assert_eq!(units(&first[2..]), [&first[2..]]);
        assert_eq!(sequence_headers(&packet).unwrap(), [2, 4, 7]);
        assert_eq!(sequence_headers(&second), None);
        assert_eq!(config_in_mp4(&[0, 0, 2, 4, 7]).unwrap(), [2, 4, 7]);
        // Damaged data must not get lost, so that the tracer can complain.
        assert_eq!(units(&[200, 200]), [&[200, 200]]);
        assert!(units(&[]).is_empty());
    }

    #[test]
    fn finds_how_long_pictures_take() {
        let times = [0, 40, 120, 200, 280, 80 * 8].map(|time| time * 1_000_000);
        assert_eq!(picture_duration(times.to_vec()), Some(40_000_000));
        // 60 per second, in whole milliseconds.
        let times = [0, 17, 50, 83, 117, 150, 200, 267, 1000].map(|time| time * 1_000_000);
        assert_eq!(picture_duration(times.to_vec()), Some(16_666_667));
        assert_eq!(picture_duration(vec![5]), None);
    }
}
