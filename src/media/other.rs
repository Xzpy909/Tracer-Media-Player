//! Reads all containers but Matroska and MP4, with `video-container-tracer`.

use std::io::{Read, Seek};

use subtitle_tracer::Format as SubtitleFormat;
use video_container_tracer::{Codec as Kind, Error, Format, Reader, Track, TrackKind};

use super::older::{Header, older_name};
use super::raw::{RawFormat, UNCOMPRESSED, unknown_pixels};
use super::source::{SourceError, known_language, subtitle_name};
use super::wave::wave_codec;
use super::{
    ALWAYS, AudioFormat, Codec, Coding, Color, Packet, PcmFormat, Stream, StreamKind, VideoFormat,
};

/// How much of the start of a file tells its format.
pub const START: u64 = 128 << 10;
/// Packets to look at for what the container does not tell.
const LOOK: usize = 400;
/// Pictures that show how long one takes.
const PICTURES: usize = 32;

impl From<Error> for SourceError {
    fn from(error: Error) -> SourceError {
        SourceError {
            tracer: Some("video-container-tracer"),
            what: error.to_string(),
            is_final: true,
        }
    }
}

/// The name of a format for people to read.
pub fn format_name(format: Format) -> &'static str {
    match format {
        Format::MpegTs => "MPEG-TS",
        Format::M2ts => "M2TS",
        Format::MpegPs => "MPEG-PS",
        Format::VideoCd => "Video CD",
        Format::MpegVideo => "MPEG video",
        Format::Avi => "AVI",
        Format::Flv => "FLV",
        Format::Asf => "ASF",
        Format::RealMedia => "RealMedia",
        Format::Ogg => "Ogg",
        Format::Dv => "DV",
        Format::Gxf => "GXF",
        Format::Lxf => "LXF",
        Format::Mxf => "MXF",
        Format::Wtv => "WTV",
        Format::DvrMs => "DVR-MS",
        Format::Pva => "PVA",
        Format::Tivo => "TiVo",
        Format::Nut => "NUT",
        Format::Y4m => "Y4M",
        Format::Bink => "Bink",
        Format::Smacker => "Smacker",
        Format::Flic => "FLIC",
        Format::Anim => "ANIM",
        Format::Psmf => "PMF",
        Format::Usm => "USM",
        Format::Nsv => "NSV",
        Format::Vivo => "VIVO",
        _ => "another container",
    }
}

/// All streams of a file. `again` opens it once more, to look at packets.
pub fn streams<R: Read + Seek>(
    reader: &Reader<R>,
    again: impl FnOnce() -> Result<Reader<R>, SourceError>,
) -> Result<Vec<Stream>, SourceError> {
    let tracks = reader.tracks().iter().enumerate();
    let mut streams: Vec<Stream> = tracks
        .map(|(index, track)| stream(index, track, reader.format()))
        .collect();
    // These say neither how long a picture takes nor which layer the sound is.
    let is_open = |stream: &&Stream| {
        stream.video.is_some() && stream.codec != Codec::Other
            || stream.codec == Codec::Mp3 && reader.tracks()[stream.index].format_tag().is_none()
    };
    let open: Vec<usize> = streams
        .iter()
        .filter(is_open)
        .map(|stream| stream.index)
        .collect();
    if !open.is_empty() {
        look(&mut again()?, &mut streams, &open)?;
    }
    Ok(streams)
}

/// Learns from the first packets of some streams.
fn look<R: Read + Seek>(
    reader: &mut Reader<R>,
    streams: &mut [Stream],
    open: &[usize],
) -> Result<(), SourceError> {
    reader.select(open);
    let mut times = vec![Vec::new(); streams.len()];
    let mut missing = open.to_vec();
    for _ in 0..LOOK {
        let Some(packet) = reader.next_packet()? else {
            break;
        };
        let (Some(stream), Some(times)) =
            (streams.get_mut(packet.track), times.get_mut(packet.track))
        else {
            continue;
        };
        let is_done = match &mut stream.video {
            Some(video) if packet.duration.is_some() => {
                video.frame_duration = packet.duration;
                true
            }
            Some(_) => {
                times.push(packet.time.or(packet.decode_time));
                times.len() >= PICTURES
            }
            None => {
                (stream.codec, stream.codec_name) = match packet.data.get(1).map(|b| b >> 1 & 3) {
                    Some(3) => (Codec::Mp1, "MP1".into()),
                    Some(2) => (Codec::Mp2, "MP2".into()),
                    _ => (Codec::Mp3, "MP3".into()),
                };
                true
            }
        };
        if is_done {
            missing.retain(|&index| index != packet.track);
        }
        if missing.is_empty() {
            break;
        }
    }
    for (stream, times) in streams.iter_mut().zip(times) {
        if let Some(video) = &mut stream.video
            && video.frame_duration.is_none()
        {
            video.frame_duration = usual_distance(times.into_iter().flatten().collect());
        }
    }
    Ok(())
}

/// How far pictures are apart, if that is mostly the same.
fn usual_distance(mut times: Vec<i64>) -> Option<i64> {
    // The newest ones may still lack some that are shown before them.
    times.sort_unstable();
    times.truncate(times.len().saturating_sub(4).max(3));
    let mut distances: Vec<i64> = times.windows(2).map(|pair| pair[1] - pair[0]).collect();
    distances.retain(|&distance| distance > 0);
    distances.sort_unstable();
    distances.get(distances.len() / 2).copied()
}

/// The format of a video for `video-tracer`.
fn older_codec(track: &Track, format: Format) -> Option<video_tracer::Codec> {
    use video_tracer::Codec as Older;
    Some(match track.codec() {
        Kind::Mpeg1Video | Kind::Mpeg2Video => Older::Mpeg2,
        Kind::Mpeg4Video => Older::Mpeg4,
        Kind::MsMpeg4V1 => Older::MsMpeg4V1,
        Kind::MsMpeg4V2 => Older::MsMpeg4V2,
        Kind::MsMpeg4V3 => Older::MsMpeg4V3,
        Kind::Wmv1 => Older::Wmv1,
        Kind::Wmv2 => Older::Wmv2,
        Kind::Wmv3 | Kind::Vc1 => Older::Vc1,
        Kind::H263 => Older::H263,
        Kind::SorensonH263 => Older::SorensonSpark,
        Kind::ProRes => Older::ProRes,
        Kind::Mjpeg => Older::MotionJpeg,
        Kind::DnxHd => Older::Dnxhd,
        Kind::Dv => Older::Dv,
        Kind::Ffv1 => Older::Ffv1,
        Kind::Theora => Older::Theora,
        Kind::Vp3 => Older::Vp3,
        // The first row is at the other end there.
        Kind::Vp6 if format == Format::Flv => Older::Vp6Flash,
        Kind::Vp6 => Older::Vp6,
        Kind::Vp6Alpha => Older::Vp6FlashAlpha,
        Kind::Other if track.kind() == TrackKind::Video => Older::from_fourcc(track.fourcc()?)?,
        _ => return None,
    })
}

/// How uncompressed pictures are stored.
fn raw_format(track: &Track, header: Option<&Header>) -> Option<RawFormat> {
    let is_open = match track.codec() {
        Kind::Uncompressed => true,
        Kind::Other => track.kind() == TrackKind::Video,
        _ => false,
    };
    if !is_open {
        return None;
    }
    if let Some(header) = header {
        return RawFormat::from_bitmap(header);
    }
    match track.fourcc() {
        Some(fourcc) => RawFormat::from_fourcc(fourcc),
        None => RawFormat::from_mxf(track.config()?),
    }
}

fn stream(index: usize, track: &Track, format: Format) -> Stream {
    let kind = match track.kind() {
        TrackKind::Video => StreamKind::Video,
        TrackKind::Audio => StreamKind::Audio,
        TrackKind::Subtitle => StreamKind::Subtitle,
        _ => StreamKind::Other,
    };
    let mut config = track.config().map(<[u8]>::to_vec);
    let mut blocked = track
        .is_encrypted()
        .then(|| "the track is encrypted".to_owned());
    let mut block = |why: &str| {
        blocked.get_or_insert_with(|| why.to_owned());
    };
    // What these files have is all that some formats tell.
    let header = track.windows_format().filter(|_| kind == StreamKind::Video);
    let header = header.and_then(Header::in_bitmap);
    let fourcc = track
        .fourcc()
        .or(header.as_ref().map(|header| header.fourcc));
    let mut color = Color::UNKNOWN;
    let raw = raw_format(track, header.as_ref()).map(|mut raw| {
        if let (Format::Y4m, Some(line)) = (format, track.config()) {
            color.full_range = raw.add_y4m(line);
        }
        raw
    });
    let windows = || track.windows_format().map(<[u8]>::to_vec);
    let subtitles = |format| (Codec::Subtitle(format), subtitle_name(format).to_owned());
    let named = |codec, name: &str| (codec, name.to_owned());
    let (codec, codec_name) = match track.codec() {
        Kind::H264 => named(Codec::H264, "H.264"),
        Kind::H264Mvc => {
            block("the player shows only one eye of 3D video");
            named(Codec::H264, "H.264 for the other eye")
        }
        Kind::Hevc => named(Codec::Hevc, "HEVC"),
        Kind::Av1 => named(Codec::Av1, "AV1"),
        Kind::Vp8 => named(Codec::Vp8, "VP8"),
        Kind::Vp9 => named(Codec::Vp9, "VP9"),
        Kind::Aac => named(Codec::Aac, "AAC"),
        Kind::AacLatm => {
            block("aac-tracer does not read LATM");
            named(Codec::Aac, "AAC in LATM")
        }
        Kind::Mp3 if track.format_tag() == Some(0x50) => named(Codec::Mp2, "MP2"),
        Kind::Mp3 => named(Codec::Mp3, "MP3"),
        Kind::Ac3 => named(Codec::Ac3, "AC-3"),
        Kind::Eac3 => named(Codec::Ac3, "E-AC-3"),
        Kind::Dts => named(Codec::Dts, "DTS"),
        Kind::TrueHd => named(Codec::TrueHd, "TrueHD"),
        Kind::Opus => named(Codec::Opus, "Opus"),
        Kind::Flac => named(Codec::Flac, "FLAC"),
        Kind::Vorbis => named(Codec::Vorbis, "Vorbis"),
        Kind::ALaw => named(Codec::ALaw, "A-law"),
        Kind::MuLaw => named(Codec::MuLaw, "µ-law"),
        Kind::Wma1 | Kind::Wma2 => {
            config = windows();
            named(Codec::Wma, "WMA")
        }
        Kind::WmaPro => {
            config = windows();
            named(Codec::Wma, "WMA Professional")
        }
        Kind::WmaLossless => {
            config = windows();
            named(Codec::Wma, "WMA Lossless")
        }
        Kind::Pcm => match track.audio().and_then(|audio| audio.pcm) {
            Some(pcm) => named(
                Codec::Pcm(PcmFormat {
                    bits: pcm.bits,
                    is_float: pcm.is_float,
                    is_signed: pcm.is_signed,
                    is_big_endian: pcm.is_big_endian,
                }),
                "PCM",
            ),
            None => named(Codec::Other, "PCM"),
        },
        Kind::Pgs => subtitles(SubtitleFormat::Pgs),
        Kind::TextSt => subtitles(SubtitleFormat::TextSt),
        Kind::DvbSubtitle => {
            // As in Matroska: the two pages of the first language.
            config = track.subtitle_pages().first().map(|page| {
                let ancillary = page.ancillary.unwrap_or(page.number);
                [page.number.to_be_bytes(), ancillary.to_be_bytes()].concat()
            });
            subtitles(SubtitleFormat::DvbSub)
        }
        Kind::Teletext => {
            let mut descriptors = track.descriptors().iter();
            let teletext = descriptors.find(|descriptor| descriptor.tag == 0x56);
            config = teletext.map(|descriptor| descriptor.data.clone());
            subtitles(SubtitleFormat::Teletext)
        }
        Kind::DvdSubtitle => subtitles(SubtitleFormat::VobSub),
        Kind::SvcdSubtitle => subtitles(SubtitleFormat::Svcd),
        Kind::CvdSubtitle => subtitles(SubtitleFormat::Cvd),
        Kind::Xsub => {
            config = track.fourcc().map(|fourcc| fourcc.to_vec());
            subtitles(SubtitleFormat::Xsub)
        }
        Kind::Text => subtitles(SubtitleFormat::Srt),
        Kind::Ssa => named(Codec::Ass, "ASS"),
        Kind::SubtitleFile => {
            block("the player does not read whole subtitle files inside of a video yet");
            named(Codec::Other, "a subtitle file")
        }
        kind => match (
            older_codec(track, format),
            track.windows_format().and_then(wave_codec),
        ) {
            (Some(_), _) if kind == Kind::Mpeg1Video => {
                named(Codec::Older(video_tracer::Codec::Mpeg2), "MPEG-1 video")
            }
            (Some(codec), _) => named(Codec::Older(codec), older_name(codec, fourcc)),
            (_, Some((codec, name, wave_config))) if track.kind() == TrackKind::Audio => {
                config = wave_config;
                named(codec, name)
            }
            _ if let Some(raw) = raw => named(Codec::Raw(raw), UNCOMPRESSED),
            _ if kind == Kind::Uncompressed => {
                block(&unknown_pixels(fourcc));
                named(Codec::Other, UNCOMPRESSED)
            }
            _ => (Codec::Other, other_name(kind, track)),
        },
    };
    let captions = match track.codec() {
        Kind::H264 => Some(SubtitleFormat::H264Captions),
        Kind::Hevc => Some(SubtitleFormat::HevcCaptions),
        Kind::Mpeg2Video => Some(SubtitleFormat::Mpeg2Captions),
        _ => None,
    };
    let mut language = track.language();
    if let Some(page) = track.subtitle_pages().first() {
        language = language.or(page.language.as_deref());
    }
    Stream {
        index,
        kind,
        codec,
        codec_name,
        config,
        language: language.and_then(known_language),
        title: track.name().map(str::to_owned),
        is_default: kind != StreamKind::Subtitle && !track.is_for_visual_impaired(),
        is_forced: false,
        captions,
        video: track.video().map(|video| {
            let (x, y) = video.pixel_aspect.unwrap_or((1, 1));
            let size = header.as_ref().and_then(|header| header.size);
            let (width, height) = size.unwrap_or((video.width, video.height));
            VideoFormat {
                width: video.width,
                height: video.height,
                pixel_aspect: x.max(1) as f32 / y.max(1) as f32,
                rotation: 0,
                frame_duration: None,
                color,
                coding: Coding {
                    width,
                    height,
                    fourcc,
                    bits_per_pixel: header.as_ref().and_then(|header| header.bits_per_pixel),
                    // The tracer finds out when pictures are shown.
                    has_decoding_times: false,
                },
            }
        }),
        audio: track.audio().map(|audio| AudioFormat {
            sample_rate: audio.sample_rate,
            channels: audio.channels,
        }),
        has_start_codes: matches!(codec, Codec::H264 | Codec::Hevc),
        blocked,
    }
}

/// The name of a codec without a tracer here.
fn other_name(kind: Kind, track: &Track) -> String {
    if kind != Kind::Other {
        // The names in the tracer are close to the usual ones.
        return format!("{kind:?}");
    }
    // The four letters or the number are all there is.
    let letters = track.fourcc().filter(|letters| {
        letters
            .iter()
            .all(|letter| letter.is_ascii_graphic() || *letter == b' ')
    });
    match (letters, track.format_tag()) {
        (Some(letters), _) => String::from_utf8_lossy(&letters).trim().to_owned(),
        (None, Some(tag)) => format!("format 0x{tag:04x}"),
        (None, None) => format!("stream type 0x{:02x}", track.stream_type()),
    }
}

/// Turns a packet into one for the decoders here.
pub fn packet(packet: video_container_tracer::Packet) -> Packet {
    Packet {
        stream: packet.track,
        time: packet.time,
        duration: packet.duration,
        is_key: packet.is_key,
        shown: ALWAYS,
        trim_start: packet.trim_start.max(0),
        trim_end: packet.trim_end.max(0),
        addition: None,
        data: packet.data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_distance_of_pictures() {
        // In the order of decoding, with one missing.
        let times = [0, 120, 40, 80, 240, 160, 200, 360, 280, 400, 480, 440];
        assert_eq!(usual_distance(times.to_vec()), Some(40));
        assert_eq!(usual_distance(vec![7]), None);
        assert_eq!(usual_distance(vec![0, 20]), Some(20));
    }
}
