//! Files and decoders, with one shape for all tracers.

mod audio;
mod av2;
mod convert;
mod mix;
mod needed;
mod older;
mod other;
mod profile;
mod raw;
mod single;
mod source;
mod subtitle;
mod video;
mod wave;

pub use audio::{AudioDecoder, Sound};
pub use convert::{Light, SmallPicture, ToRgb, shrink};
pub use mix::{Mixer, Resampler, Speaker};
pub use profile::{SampleFormat, profile, sample_format};
pub use raw::RawFormat;
pub use single::SinglePictures;
pub(crate) use source::subtitle_name;
pub use source::{Source, SourceError};
pub use subtitle::SubtitleDecoder;
pub use video::{Picture, Plane, Samples, VideoDecoder};

use std::any::Any;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// How the names of files end that the player opens. Some usual ones for other
/// things, such as `.dat`, are left out.
pub const EXTENSIONS: &[&str] = &[
    "mkv", "webm", "mka", "mp4", "m4v", "mov", "m4a", "f4v", "ts", "m2ts", "mts", "mpg", "mpeg",
    "vob", "vro", "m2v", "m1v", "avi", "divx", "flv", "wmv", "wma", "asf", "rm", "rmvb", "ogv",
    "ogg", "ogm", "dv", "gxf", "lxf", "mxf", "wtv", "dvr-ms", "pva", "ty", "tmf", "tivo", "nut",
    "y4m", "ivf", "obu", "bik", "smk", "fli", "flc", "pmf", "usm", "nsv", "viv",
];

/// One of the tracks in a file.
#[derive(Debug, Clone)]
pub struct Stream {
    /// Its place in [`Source::streams`].
    pub index: usize,
    pub kind: StreamKind,
    pub codec: Codec,
    /// The codec for people to read.
    pub codec_name: String,
    /// What the decoder needs before the first packet.
    pub config: Option<Vec<u8>>,
    pub language: Option<String>,
    pub title: Option<String>,
    pub is_default: bool,
    /// Whether these are subtitles for the parts in another language only.
    pub is_forced: bool,
    pub video: Option<VideoFormat>,
    pub audio: Option<AudioFormat>,
    /// Which captions can be inside of the pictures. Nothing tells whether
    /// there are any.
    pub captions: Option<subtitle_tracer::Format>,
    /// Whether NAL units come after start codes, and not after their length.
    pub has_start_codes: bool,
    /// Why the container reader cannot give the packets of this stream.
    pub blocked: Option<String>,
}

impl Stream {
    /// Language and title, or else its number.
    pub fn name(&self) -> String {
        let mut parts = Vec::new();
        parts.extend(self.language.clone());
        parts.extend(self.title.clone());
        if parts.is_empty() {
            parts.push(format!("Track {}", self.index + 1));
        }
        parts.join(", ")
    }

    /// Language, title, codec and channels.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        parts.extend(self.language.clone());
        parts.extend(self.title.clone());
        parts.push(self.codec_name.clone());
        parts.extend(self.audio.as_ref().map(|audio| match audio.channels {
            1 => "mono".into(),
            2 => "stereo".into(),
            channels => format!("{channels} channels"),
        }));
        if self.is_forced {
            parts.push("forced".into());
        }
        parts.join(", ")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    Video,
    Audio,
    Subtitle,
    Other,
}

/// What a decoder is needed for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
    /// The configuration is the OBUs, as they are in packets.
    Av2,
    Vp8,
    Vp9,
    /// One of the many formats of `video-tracer`.
    Older(video_tracer::Codec),
    /// Uncompressed pictures, which need no tracer.
    Raw(RawFormat),
    Aac,
    Opus,
    Flac,
    Mp3,
    Mp1,
    Mp2,
    /// AC-3 and E-AC-3.
    Ac3,
    Dts,
    TrueHd,
    Alac,
    Vorbis,
    WavPack,
    /// All kinds of WMA. The configuration is a `WAVEFORMATEX`.
    Wma,
    /// The configuration is a `WAVEFORMATEX`, or there is none for that of Apple.
    Adpcm,
    ALaw,
    MuLaw,
    Ass,
    /// Any other subtitles that `subtitle-tracer` reads.
    Subtitle(subtitle_tracer::Format),
    Pcm(PcmFormat),
    /// There is no tracer for it.
    Other,
}

impl Codec {
    /// The tracer for this codec, if there is one and it needs one.
    pub fn tracer(self) -> Option<&'static str> {
        Some(match self {
            Codec::H264 => "r264-tracer",
            Codec::Hevc => "r265-tracer",
            Codec::Av1 => "av1-tracer",
            Codec::Av2 => "av2-tracer",
            Codec::Vp8 | Codec::Vp9 => "vpx-tracer",
            Codec::Older(_) => "video-tracer",
            Codec::Aac => "aac-tracer",
            Codec::Opus => "opus-tracer",
            Codec::Flac => "flac-tracer",
            Codec::Mp1
            | Codec::Mp2
            | Codec::Mp3
            | Codec::Ac3
            | Codec::Dts
            | Codec::TrueHd
            | Codec::Alac
            | Codec::Vorbis
            | Codec::WavPack
            | Codec::Wma
            | Codec::Adpcm
            | Codec::ALaw
            | Codec::MuLaw
            | Codec::Pcm(_) => "audio-tracer",
            Codec::Ass => "ass-tracer",
            Codec::Subtitle(_) => "subtitle-tracer",
            Codec::Raw(_) | Codec::Other => return None,
        })
    }
}

/// How uncompressed sound is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcmFormat {
    pub bits: u32,
    pub is_float: bool,
    pub is_signed: bool,
    pub is_big_endian: bool,
}

/// What the container says about the pictures.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoFormat {
    pub width: u32,
    pub height: u32,
    /// Width of a pixel divided by its height.
    pub pixel_aspect: f32,
    /// How far to turn the pictures clockwise, in degrees.
    pub rotation: u32,
    /// How long a picture is shown, in nanoseconds, if all take the same time.
    pub frame_duration: Option<i64>,
    pub color: Color,
    pub coding: Coding,
}

/// What some older formats do not say themselves, so that the decoder needs it
/// from the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coding {
    /// The size before anything is cropped.
    pub width: u32,
    pub height: u32,
    /// The four characters for the format.
    pub fourcc: Option<[u8; 4]>,
    pub bits_per_pixel: Option<u16>,
    /// Whether the times are in the order of the packets, and not those at which
    /// the pictures are shown.
    pub has_decoding_times: bool,
}

impl VideoFormat {
    /// Width and height as shown, with square pixels.
    pub fn shown_size(&self) -> (u32, u32) {
        let width = (self.width as f32 * self.pixel_aspect).round() as u32;
        if self.rotation / 90 % 2 == 1 {
            (self.height, width)
        } else {
            (width, self.height)
        }
    }
}

/// What the container says about the sound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u32,
}

/// How to turn samples into colors, as code points of ITU-T H.273. 2 stands
/// for unspecified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
    pub full_range: Option<bool>,
}

impl Color {
    pub const UNKNOWN: Color = Color {
        primaries: 2,
        transfer: 2,
        matrix: 2,
        full_range: None,
    };

    /// Takes what is unspecified here from somewhere else.
    pub fn or(self, other: Color) -> Color {
        let pick = |own, other| if own == 2 { other } else { own };
        Color {
            primaries: pick(self.primaries, other.primaries),
            transfer: pick(self.transfer, other.transfer),
            matrix: pick(self.matrix, other.matrix),
            full_range: self.full_range.or(other.full_range),
        }
    }

    /// Fills in what is still unspecified in the way most players do.
    pub fn guess(self, width: usize, height: usize) -> Color {
        let usual = if width >= 1280 || height > 576 { 1 } else { 6 };
        self.or(Color {
            primaries: usual,
            transfer: usual,
            matrix: usual,
            full_range: Some(false),
        })
    }
}

/// A piece of a stream for the decoder. Times are in nanoseconds.
#[derive(Debug, Clone)]
pub struct Packet {
    /// Index of the stream.
    pub stream: usize,
    /// When what is in it starts. Without a time it follows the previous one.
    pub time: Option<i64>,
    pub duration: Option<i64>,
    /// Whether decoding can start here.
    pub is_key: bool,
    /// The time during which to present it. Empty if it only has to be decoded.
    pub shown: Range<i64>,
    /// How much of the start of the sound is not meant to be heard.
    pub trim_start: i64,
    /// How much of the end of the sound is not meant to be heard.
    pub trim_end: i64,
    /// More data that the container keeps apart, which WebVTT uses.
    pub addition: Option<Vec<u8>>,
    pub data: Vec<u8>,
}

/// The whole time, for [`Packet::shown`].
pub const ALWAYS: Range<i64> = 0..i64::MAX;

/// Why a decoder gave nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trouble {
    pub kind: TroubleKind,
    pub what: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TroubleKind {
    NoTracer,
    Unsupported,
    Damaged,
    /// Something earlier is missing. That is normal right after a jump.
    Missing,
    Crashed,
}

impl Trouble {
    pub fn new(kind: TroubleKind, what: impl ToString) -> Trouble {
        Trouble {
            kind,
            what: what.to_string(),
        }
    }

    /// For a picture that the decoder calls incomplete.
    pub fn damaged_picture() -> Trouble {
        Trouble::new(TroubleKind::Damaged, "a picture came out damaged")
    }
}

/// Runs a decoder and turns a panic into an error, so that the player lives on.
fn guard<T>(run: impl FnOnce() -> Result<T, Trouble>) -> Result<T, Trouble> {
    catch_unwind(AssertUnwindSafe(run)).unwrap_or_else(|panic| Err(crash(&*panic)))
}

fn crash(panic: &(dyn Any + Send)) -> Trouble {
    let text = panic.downcast_ref::<&str>().copied();
    let text = text.or_else(|| panic.downcast_ref::<String>().map(String::as_str));
    Trouble::new(
        TroubleKind::Crashed,
        text.unwrap_or("panic without a message"),
    )
}

/// Why a stream cannot be decoded, if that is known before trying.
pub fn obstacle(stream: &Stream) -> Option<Trouble> {
    let no_tracer = |what: &str| Some(Trouble::new(TroubleKind::NoTracer, what));
    if let Some(why) = &stream.blocked {
        return Some(Trouble::new(TroubleKind::Unsupported, why));
    }
    match (stream.kind, stream.codec) {
        (StreamKind::Video | StreamKind::Audio, Codec::Other | Codec::Ass) => {
            no_tracer("the player has no tracer for this codec yet")
        }
        (StreamKind::Subtitle, codec) if !matches!(codec, Codec::Ass | Codec::Subtitle(_)) => {
            no_tracer("there is no tracer for these subtitles")
        }
        _ => None,
    }
}
