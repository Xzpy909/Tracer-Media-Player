//! Decodes files as fast as possible, to see what the tracers do with them.

use std::fmt::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::gaps::{Gap, GapKind, GapLog};
use crate::media::{
    AudioDecoder, Source, SourceError, Stream, StreamKind, Trouble, VideoDecoder, obstacle,
};

/// What came out of a file.
pub struct Report {
    /// The tracer that read it.
    pub container: &'static str,
    pub streams: Vec<StreamReport>,
    pub gaps: GapLog,
}

/// What came out of a stream.
pub struct StreamReport {
    pub stream: Stream,
    pub packets: u64,
    /// Decoded pictures, or samples of each sound channel.
    pub output: u64,
    pub sample_rate: u32,
    /// Time the decoder needed.
    pub time: Duration,
}

enum Decoder {
    Video(VideoDecoder),
    Audio(AudioDecoder),
    None,
}

struct Lane {
    report: StreamReport,
    decoder: Decoder,
    /// Times of the packets, by tag.
    times: Vec<Option<i64>>,
}

/// Decodes all streams of a file, or those packets that start before `limit`.
pub fn check(path: &Path, limit: Option<i64>) -> Result<Report, SourceError> {
    check_while(path, limit, || true)
}

/// Like `check`, but stops as soon as `goes_on` says no.
pub fn check_while(
    path: &Path,
    limit: Option<i64>,
    goes_on: impl Fn() -> bool,
) -> Result<Report, SourceError> {
    let mut source = Source::open(path)?;
    let mut gaps = GapLog::default();
    let mut lanes: Vec<Lane> = Vec::new();
    for stream in source.streams() {
        let decoder = match stream.kind {
            StreamKind::Video => VideoDecoder::new(stream).map(Decoder::Video),
            StreamKind::Audio => AudioDecoder::new(stream).map(Decoder::Audio),
            _ => obstacle(stream).map_or(Ok(Decoder::None), Err),
        };
        let decoder = decoder.unwrap_or_else(|trouble| {
            gaps.add_trouble(stream, trouble, None, None);
            Decoder::None
        });
        let report = StreamReport {
            stream: stream.clone(),
            packets: 0,
            output: 0,
            sample_rate: 0,
            time: Duration::ZERO,
        };
        lanes.push(Lane {
            report,
            decoder,
            times: Vec::new(),
        });
    }
    let is_used = |lane: &&Lane| !matches!(lane.decoder, Decoder::None);
    let used: Vec<usize> = lanes
        .iter()
        .filter(is_used)
        .map(|lane| lane.report.stream.index)
        .collect();
    source.select(&used);
    let mut errors = 0;
    while goes_on() {
        let packet = match source.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(error) => {
                errors += 1;
                let is_final = error.is_final || errors > 1000;
                add_source_error(&mut gaps, &source, error);
                if is_final {
                    break;
                }
                continue;
            }
        };
        if limit.is_some_and(|limit| packet.time.is_some_and(|time| time >= limit)) {
            break;
        }
        if let Some(lane) = lanes.get_mut(packet.stream) {
            lane.take(&packet.data, packet.time, &mut gaps);
        }
    }
    for lane in &mut lanes {
        lane.finish(&mut gaps);
    }
    Ok(Report {
        container: source.tracer(),
        streams: lanes.into_iter().map(|lane| lane.report).collect(),
        gaps,
    })
}

/// Logs an error of the tracer that reads the container.
pub(crate) fn add_source_error(gaps: &mut GapLog, source: &Source, error: SourceError) {
    gaps.add(Gap {
        kind: GapKind::Damaged,
        tracer: error.tracer.or(Some(source.tracer())),
        stream: None,
        codec: "container".into(),
        variant: String::new(),
        what: error.what,
        first: None,
        packet: None,
        count: 1,
    });
}

impl Lane {
    fn take(&mut self, data: &[u8], time: Option<i64>, gaps: &mut GapLog) {
        self.report.packets += 1;
        let start = Instant::now();
        let result = match &mut self.decoder {
            Decoder::Video(decoder) => {
                self.times.push(time);
                decoder.decode(data, self.times.len() as i64 - 1)
            }
            Decoder::Audio(decoder) => decoder.decode(data).map(|sound| {
                self.report.output += sound.len() as u64;
                self.report.sample_rate = sound.sample_rate;
            }),
            Decoder::None => Ok(()),
        };
        self.drain(gaps);
        self.report.time += start.elapsed();
        if let Err(trouble) = result {
            gaps.add_trouble(
                &self.report.stream,
                trouble,
                time,
                Some(self.report.packets - 1),
            );
        }
    }

    fn drain(&mut self, gaps: &mut GapLog) {
        let Decoder::Video(decoder) = &mut self.decoder else {
            return;
        };
        loop {
            match decoder.next_picture() {
                Ok(Some(picture)) => {
                    self.report.output += 1;
                    if picture.is_damaged {
                        let time = picture.tag.and_then(|tag| self.times[tag as usize]);
                        let packet = picture.tag.map(|tag| tag as u64);
                        let trouble = Trouble::damaged_picture();
                        gaps.add_trouble(&self.report.stream, trouble, time, packet);
                    }
                }
                Ok(None) => break,
                Err(trouble) => {
                    gaps.add_trouble(&self.report.stream, trouble, None, None);
                    break;
                }
            }
        }
    }

    fn finish(&mut self, gaps: &mut GapLog) {
        let start = Instant::now();
        if let Decoder::Video(decoder) = &mut self.decoder {
            decoder.flush();
        }
        self.drain(gaps);
        self.report.time += start.elapsed();
    }
}

impl Report {
    /// Whether everything that was tried gave something, without any gap.
    pub fn is_clean(&self) -> bool {
        self.gaps.list().is_empty()
    }

    /// For people to read. It names neither the file nor its title.
    pub fn text(&self) -> String {
        let mut text = format!("read by {}\n", self.container);
        for report in &self.streams {
            if !matches!(report.stream.kind, StreamKind::Video | StreamKind::Audio) {
                continue;
            }
            let stream = &report.stream;
            let tracer = stream.codec.tracer().unwrap_or("-");
            let _ = write!(
                text,
                "  {} {} ({tracer}): ",
                stream.index, stream.codec_name
            );
            let seconds = report.time.as_secs_f64().max(1e-9);
            let _ = match stream.kind {
                StreamKind::Video => write!(
                    text,
                    "{} packets, {} pictures, {:.1} per second",
                    report.packets,
                    report.output,
                    report.output as f64 / seconds
                ),
                _ => {
                    let length = report.output as f64 / f64::from(report.sample_rate.max(1));
                    let packets = report.packets;
                    write!(
                        text,
                        "{packets} packets, {length:.2} s, {:.0} times as fast",
                        length / seconds
                    )
                }
            };
            text.push('\n');
        }
        for line in self.gaps.report().lines() {
            let _ = writeln!(text, "  GAP {line}");
        }
        text
    }
}
