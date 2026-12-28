//! Reads packets from files, with `mkv-tracer`, `mp4-tracer` and
//! `video-container-tracer`.

use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use mkv_tracer::{MkvFile, TrackKind as MkvKind};
use mp4_tracer::{Codec as Mp4Codec, FourCc, TrackKind as Mp4Kind};
use subtitle_tracer::Format;

use super::av2::{self, Av2File};
use super::older::{Header, codec_in_mp4, config_in_mp4, older_name};
use super::other;
use super::raw::{RawFormat, UNCOMPRESSED, unknown_pixels};
use super::wave::wave_codec;
use super::{
    ALWAYS, AudioFormat, Codec, Coding, Color, Packet, PcmFormat, Stream, StreamKind, VideoFormat,
};

/// Packets to look at for how long an AV2 picture takes.
pub(super) const LOOK: usize = 64;

/// An open file.
pub struct Source {
    reader: Reader,
    streams: Vec<Stream>,
    selected: Vec<usize>,
    duration: Option<i64>,
    title: Option<String>,
}

enum Reader {
    Mkv(Box<MkvFile<Input>>),
    Mp4(Box<mp4_tracer::Reader<Input>>),
    Other(video_container_tracer::Reader<Input>),
    Av2(Av2File),
}

/// A file that stops being readable on demand, because looking for the next
/// packet of a stream that has few of them can take long.
struct Input {
    file: File,
    is_stopped: Arc<AtomicBool>,
}

impl Read for Input {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.is_stopped.load(Ordering::Relaxed) {
            return Err(io::Error::other("stopped"));
        }
        self.file.read(buffer)
    }
}

impl Seek for Input {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.file.seek(to)
    }
}

/// Why nothing could be read.
#[derive(Debug, Clone)]
pub struct SourceError {
    /// The tracer that says so.
    pub tracer: Option<&'static str>,
    pub what: String,
    /// Whether it makes no sense to go on reading.
    pub is_final: bool,
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.what)
    }
}

impl std::error::Error for SourceError {}

impl From<io::Error> for SourceError {
    fn from(error: io::Error) -> SourceError {
        SourceError {
            tracer: None,
            what: error.to_string(),
            is_final: true,
        }
    }
}

impl From<mkv_tracer::Error> for SourceError {
    fn from(error: mkv_tracer::Error) -> SourceError {
        let is_final = matches!(
            error,
            mkv_tracer::Error::Io(_) | mkv_tracer::Error::UnexpectedEnd
        );
        SourceError {
            tracer: Some("mkv-tracer"),
            what: error.to_string(),
            is_final,
        }
    }
}

impl From<mp4_tracer::Error> for SourceError {
    fn from(error: mp4_tracer::Error) -> SourceError {
        let is_final = matches!(error, mp4_tracer::Error::Io(_));
        SourceError {
            tracer: Some("mp4-tracer"),
            what: error.to_string(),
            is_final,
        }
    }
}

impl Source {
    /// Opens a file. The first bytes tell the format, not the name.
    pub fn open(path: &Path) -> Result<Source, SourceError> {
        Source::open_stoppable(path, Arc::default())
    }

    /// Opens a file. While `is_stopped` is true, reading fails. Afterwards it
    /// can go on.
    pub fn open_stoppable(path: &Path, is_stopped: Arc<AtomicBool>) -> Result<Source, SourceError> {
        let mut source = Source::open_as_is(path, is_stopped.clone())?;
        let streams = source.streams.iter();
        let is_open = |stream: &&Stream| {
            let video = stream.video.as_ref();
            let has_duration = video.is_some_and(|video| video.frame_duration.is_some());
            stream.codec == Codec::Av2 && !(has_duration && stream.config.is_some())
        };
        let open: Vec<usize> = streams.filter(is_open).map(|stream| stream.index).collect();
        for index in open {
            let mut again = Source::open_as_is(path, is_stopped.clone())?;
            again.select(&[index]);
            source.streams[index].look_at_av2(&mut again);
        }
        Ok(source)
    }

    fn open_as_is(path: &Path, is_stopped: Arc<AtomicBool>) -> Result<Source, SourceError> {
        let mut file = File::open(path)?;
        let mut start = Vec::new();
        (&file).take(other::START).read_to_end(&mut start)?;
        file.seek(SeekFrom::Start(0))?;
        let is_stopped_too = is_stopped.clone();
        let file = Input { file, is_stopped };
        if mp4_tracer::is_mp4(&start[..start.len().min(8)]) {
            return Source::open_mp4(mp4_tracer::Reader::open(file)?);
        }
        if start.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
            return Ok(Source::open_mkv(MkvFile::open(file)?));
        }
        if video_container_tracer::Format::detect(&start).is_some() {
            let reader = video_container_tracer::Reader::open(file)?;
            let streams = other::streams(&reader, || {
                let file = File::open(path)?;
                let is_stopped = is_stopped_too;
                Ok(video_container_tracer::Reader::open(Input {
                    file,
                    is_stopped,
                })?)
            })?;
            return Ok(Source {
                streams,
                selected: Vec::new(),
                duration: reader.duration().filter(|&duration| duration > 0),
                title: None,
                reader: Reader::Other(reader),
            });
        }
        if Av2File::detect(&start) {
            let (file, stream, duration) = Av2File::open(file)?;
            return Ok(Source {
                streams: vec![stream],
                selected: Vec::new(),
                duration: Some(duration).filter(|&duration| duration > 0),
                title: None,
                reader: Reader::Av2(file),
            });
        }
        let what = match &start[..] {
            [b'f', b'L', b'a', b'C', ..] | [b'I', b'D', b'3', ..] => {
                "Sound files without a container cannot be opened yet"
            }
            _ => "This is not a video file that the tracers know",
        };
        Err(SourceError {
            tracer: None,
            what: what.into(),
            is_final: true,
        })
    }

    fn open_mkv(file: MkvFile<Input>) -> Source {
        let streams = file.tracks().iter().enumerate();
        Source {
            streams: streams
                .map(|(index, track)| mkv_stream(index, track))
                .collect(),
            selected: Vec::new(),
            duration: file.info().duration,
            title: file.info().title.clone(),
            reader: Reader::Mkv(Box::new(file)),
        }
    }

    fn open_mp4(file: mp4_tracer::Reader<Input>) -> Result<Source, SourceError> {
        let streams = file.tracks().iter().enumerate();
        Ok(Source {
            streams: streams
                .map(|(index, track)| mp4_stream(index, track))
                .collect(),
            selected: Vec::new(),
            duration: i64::try_from(file.duration().as_nanos())
                .ok()
                .filter(|&d| d > 0),
            title: None,
            reader: Reader::Mp4(Box::new(file)),
        })
    }

    /// The tracer that reads this file.
    pub fn tracer(&self) -> &'static str {
        match self.reader {
            Reader::Mkv(_) => "mkv-tracer",
            Reader::Mp4(_) => "mp4-tracer",
            Reader::Other(_) => "video-container-tracer",
            Reader::Av2(_) => "av2-tracer",
        }
    }

    /// The kind of file, for people to read.
    pub fn format(&self) -> &'static str {
        match &self.reader {
            Reader::Mkv(_) => "MKV",
            Reader::Mp4(_) => "MP4",
            Reader::Other(reader) => other::format_name(reader.format()),
            Reader::Av2(file) => file.format(),
        }
    }

    pub fn streams(&self) -> &[Stream] {
        &self.streams
    }

    /// How long the file plays, in nanoseconds, if it tells.
    pub fn duration(&self) -> Option<i64> {
        self.duration
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// The fonts that are attached to the file for its subtitles.
    pub fn fonts(&mut self) -> Vec<Vec<u8>> {
        let Reader::Mkv(file) = &mut self.reader else {
            return Vec::new();
        };
        let is_font = |attachment: &&mkv_tracer::Attachment| {
            let name = attachment.name.to_ascii_lowercase();
            let media_type = attachment.media_type.to_ascii_lowercase();
            [".ttf", ".otf", ".ttc", ".otc"]
                .iter()
                .any(|end| name.ends_with(end))
                || media_type.starts_with("font/")
                || media_type.contains("truetype")
                || media_type.contains("opentype")
        };
        let fonts: Vec<_> = file.attachments().iter().filter(is_font).cloned().collect();
        let read = fonts.iter().map(|font| file.read_attachment(font));
        read.filter_map(Result::ok).collect()
    }

    /// Reads only these streams from now on. Go to some time afterwards.
    pub fn select(&mut self, streams: &[usize]) {
        self.selected = streams.to_vec();
        match &mut self.reader {
            Reader::Mkv(file) => {
                let numbers: Vec<u64> = streams.iter().map(|&i| file.tracks()[i].number).collect();
                file.select_tracks(|track| numbers.contains(&track.number));
            }
            Reader::Mp4(file) => file.select(streams),
            Reader::Other(file) => file.select(streams),
            // There is only one.
            Reader::Av2(_) => {}
        }
    }

    /// Goes to the last place at or before a time where decoding can start.
    pub fn seek(&mut self, time: i64) -> Result<(), SourceError> {
        // If the time of a key frame only tells when to decode it, others that
        // are shown before it have later ones, and they need what came before it.
        const B_PICTURES: i64 = 130_000_000;
        let has_decoding_times = |&index: &usize| {
            let video = self.streams[index].video.as_ref();
            video.is_some_and(|video| video.coding.has_decoding_times)
        };
        let is_early = self.selected.iter().any(has_decoding_times);
        let time = (time - if is_early { B_PICTURES } else { 0 }).max(0);
        match &mut self.reader {
            Reader::Mkv(file) => {
                // Pictures are the ones that cannot start anywhere.
                let is_video = |&&i: &&usize| self.streams[i].kind == StreamKind::Video;
                let lead = self
                    .selected
                    .iter()
                    .find(is_video)
                    .or(self.selected.first());
                let Some(&lead) = lead else { return Ok(()) };
                let track = &file.tracks()[lead];
                let is_audio = self.streams[lead].kind == StreamKind::Audio;
                let pre_roll = if is_audio { track.seek_pre_roll } else { 0 };
                let number = track.number;
                file.seek(number, time.saturating_sub(pre_roll).max(0))?;
            }
            Reader::Mp4(file) => file.seek(Duration::from_nanos(time.unsigned_abs())),
            Reader::Other(file) => file.seek(time)?,
            Reader::Av2(file) => file.seek(time),
        }
        Ok(())
    }

    /// The next packet of the selected streams, or `None` at the end.
    pub fn next_packet(&mut self) -> Result<Option<Packet>, SourceError> {
        match &mut self.reader {
            Reader::Mkv(file) => {
                let Some(frame) = file.next_frame()? else {
                    return Ok(None);
                };
                let number = frame.track();
                let stream = file
                    .tracks()
                    .iter()
                    .position(|track| track.number == number);
                let stream = stream.unwrap_or(usize::MAX);
                let video = self.streams.get(stream);
                let video = video.filter(|stream| stream.codec == Codec::Av2);
                // It can be that of several pictures there.
                let picture = video.and_then(|stream| stream.video.as_ref()?.frame_duration);
                Ok(Some(Packet {
                    stream,
                    time: frame.time(),
                    duration: picture.or(frame.duration()),
                    is_key: frame.is_key(),
                    shown: if frame.is_invisible() { 0..0 } else { ALWAYS },
                    trim_start: 0,
                    trim_end: frame.discard_padding().max(0),
                    addition: frame
                        .additions()
                        .iter()
                        .find(|addition| addition.id == 1)
                        .map(|addition| addition.data.clone()),
                    data: frame.into_data(),
                }))
            }
            Reader::Mp4(file) => {
                let Some(packet) = file.next_packet()? else {
                    return Ok(None);
                };
                let track = &file.tracks()[packet.track];
                let shown = packet.shown.map(|shown| {
                    track.nanoseconds(shown.start).max(0)..track.nanoseconds(shown.end)
                });
                Ok(Some(Packet {
                    stream: packet.track,
                    time: Some(track.nanoseconds(packet.sample.time)),
                    duration: Some(track.nanoseconds(packet.sample.duration.into())),
                    is_key: packet.sample.is_key,
                    shown: shown.unwrap_or(0..0),
                    trim_start: 0,
                    trim_end: 0,
                    addition: None,
                    data: packet.data,
                }))
            }
            Reader::Other(file) => Ok(file.next_packet()?.map(other::packet)),
            Reader::Av2(file) => file.next_packet(),
        }
    }
}

impl Stream {
    /// Learns from the first packets of an AV2 stream what the container leaves out.
    /// Without that, it still plays.
    fn look_at_av2(&mut self, source: &mut Source) {
        let mut times = Vec::new();
        while times.len() < LOOK
            && let Ok(Some(packet)) = source.next_packet()
        {
            if self.config.is_none() && times.is_empty() {
                self.config = av2::sequence_headers(&packet.data);
            }
            times.push(packet.time.unwrap_or(0));
        }
        if let Some(video) = &mut self.video
            && video.frame_duration.is_none()
        {
            video.frame_duration = av2::picture_duration(times);
        }
    }
}

/// The name of a subtitle format for people to read.
pub(crate) fn subtitle_name(format: Format) -> &'static str {
    match format {
        Format::Srt => "SRT",
        Format::WebVtt | Format::WebVttWebm | Format::WebVttMp4 => "WebVTT",
        Format::Tx3g => "tx3g",
        Format::MicroDvd => "MicroDVD",
        Format::SubViewer => "SubViewer",
        Format::Mpl2 => "MPL2",
        Format::TmPlayer => "TMPlayer",
        Format::VPlayer => "VPlayer",
        Format::Sami => "SAMI",
        Format::RealText => "RealText",
        Format::JacoSub => "JACOsub",
        Format::Pjs => "PJS",
        Format::MpSub => "MPSub",
        Format::AqTitle => "AQTitle",
        Format::SpruceStl => "Spruce STL",
        Format::EbuStl => "EBU STL",
        Format::Lrc => "LRC",
        Format::Ttml | Format::TtmlSmooth => "TTML",
        Format::TtmlPictures => "TTML pictures",
        Format::DcSubtitle => "DCSubtitle",
        Format::Usf => "USF",
        Format::Pgs => "PGS",
        Format::TextSt => "TextST",
        Format::VobSub => "VobSub",
        Format::DvbSub => "DVB",
        Format::Xsub => "XSUB",
        Format::Svcd => "SVCD",
        Format::Cvd => "CVD",
        Format::Scc => "SCC",
        Format::Mcc => "MCC",
        Format::Cea608Mp4 => "CEA-608",
        Format::Cea708Mp4 => "CEA-708",
        Format::Teletext => "Teletext",
        Format::Arib => "ARIB",
        Format::H264Captions | Format::HevcCaptions | Format::Mpeg2Captions => "captions",
        _ => "subtitles",
    }
}

pub(super) fn known_language(language: &str) -> Option<String> {
    (!language.is_empty() && language != "und").then(|| language.to_owned())
}

fn mkv_stream(index: usize, track: &mkv_tracer::Track) -> Stream {
    let subtitles = Format::from_matroska(&track.codec_id);
    let kind = match track.kind {
        _ if subtitles.is_some() => StreamKind::Subtitle,
        MkvKind::Video => StreamKind::Video,
        MkvKind::Audio => StreamKind::Audio,
        MkvKind::Subtitle => StreamKind::Subtitle,
        _ => StreamKind::Other,
    };
    let audio = track.audio.as_ref();
    let bits = audio.and_then(|audio| audio.bit_depth).unwrap_or(16) as u32;
    let pcm = |is_float, is_big_endian| {
        Codec::Pcm(PcmFormat {
            bits,
            is_float,
            is_signed: bits > 8,
            is_big_endian,
        })
    };
    let private = track.codec_private.as_deref().unwrap_or_default();
    let header = Header::in_matroska(&track.codec_id, private);
    let fourcc = header.as_ref().map(|header| header.fourcc);
    let older = video_tracer::Codec::from_matroska(&track.codec_id)
        .or_else(|| video_tracer::Codec::from_fourcc(fourcc?));
    let unknown = fourcc.map(|fourcc| FourCc(fourcc).to_string());
    let pixels = track.video.as_ref().and_then(|video| video.fourcc);
    let is_raw = track.codec_id == "V_UNCOMPRESSED";
    let raw = match &header {
        _ if is_raw => pixels.and_then(RawFormat::from_fourcc),
        Some(header) if kind == StreamKind::Video => {
            RawFormat::from_bitmap(header).or_else(|| RawFormat::from_fourcc(header.fourcc))
        }
        _ => None,
    };
    let mut config = match &header {
        Some(header) => header.config.clone(),
        None => track.codec_private.clone(),
    };
    let (codec, name) = match track.codec_id.as_str() {
        "V_MPEG4/ISO/AVC" => (Codec::H264, "H.264"),
        "V_MPEGH/ISO/HEVC" => (Codec::Hevc, "HEVC"),
        "V_AV1" => (Codec::Av1, "AV1"),
        "V_AV2" => {
            // Only the packets have the headers.
            config = None;
            (Codec::Av2, "AV2")
        }
        "V_VP8" => (Codec::Vp8, "VP8"),
        "V_VP9" => (Codec::Vp9, "VP9"),
        "V_MPEG1" => (Codec::Older(video_tracer::Codec::Mpeg2), "MPEG-1 video"),
        id if id.starts_with("A_AAC") => (Codec::Aac, "AAC"),
        "A_OPUS" => (Codec::Opus, "Opus"),
        "A_FLAC" => (Codec::Flac, "FLAC"),
        "A_MPEG/L3" => (Codec::Mp3, "MP3"),
        "A_PCM/INT/LIT" => (pcm(false, false), "PCM"),
        "A_PCM/INT/BIG" => (pcm(false, true), "PCM"),
        "A_PCM/FLOAT/IEEE" => (pcm(true, false), "PCM"),
        "A_MPEG/L1" => (Codec::Mp1, "MP1"),
        "A_MPEG/L2" => (Codec::Mp2, "MP2"),
        "A_EAC3" => (Codec::Ac3, "E-AC-3"),
        id if id.starts_with("A_AC3") => (Codec::Ac3, "AC-3"),
        id if id.starts_with("A_DTS") => (Codec::Dts, "DTS"),
        "A_TRUEHD" => (Codec::TrueHd, "TrueHD"),
        "A_MLP" => (Codec::TrueHd, "MLP"),
        "A_VORBIS" => (Codec::Vorbis, "Vorbis"),
        "A_ALAC" => (Codec::Alac, "ALAC"),
        "A_WAVPACK4" => (Codec::WavPack, "WavPack"),
        "A_TTA1" => (Codec::Other, "TTA"),
        "A_MS/ACM" => match config.as_deref().and_then(wave_codec) {
            Some((codec, name, wave_config)) => {
                config = wave_config;
                (codec, name)
            }
            None => (Codec::Other, "A_MS/ACM"),
        },
        "S_TEXT/ASS" | "S_TEXT/SSA" | "S_ASS" | "S_SSA" => (Codec::Ass, "ASS"),
        id => match (subtitles, older) {
            (Some(format), _) => (Codec::Subtitle(format), subtitle_name(format)),
            (_, Some(codec)) => (Codec::Older(codec), older_name(codec, fourcc)),
            _ if is_raw || raw.is_some() => (raw.map_or(Codec::Other, Codec::Raw), UNCOMPRESSED),
            _ => (Codec::Other, unknown.as_deref().unwrap_or(id)),
        },
    };
    Stream {
        index,
        kind,
        codec,
        codec_name: name.to_owned(),
        config,
        language: known_language(&track.language),
        title: track.name.clone(),
        is_default: track.is_default && track.is_enabled,
        is_forced: track.is_forced,
        captions: Format::captions_in_matroska(&track.codec_id),
        video: track
            .video
            .as_ref()
            .map(|video| mkv_video(video, track.default_duration, header.as_ref())),
        audio: audio.map(|audio| AudioFormat {
            sample_rate: audio.sample_rate as u32,
            channels: audio.channels as u32,
        }),
        has_start_codes: false,
        blocked: track
            .unsupported
            .map(|why| format!("mkv-tracer cannot read this track: {why}"))
            .or_else(|| (is_raw && raw.is_none()).then(|| unknown_pixels(pixels))),
    }
}

fn mkv_video(
    video: &mkv_tracer::Video,
    frame_duration: Option<i64>,
    header: Option<&Header>,
) -> VideoFormat {
    let crop = &video.crop;
    let width = video.pixel_width.saturating_sub(crop.left + crop.right);
    let height = video.pixel_height.saturating_sub(crop.top + crop.bottom);
    let shown = video.display_width.zip(video.display_height);
    let shown = shown.filter(|&(w, h)| video.display_unit <= 3 && w > 0 && h > 0);
    let aspect = shown.map_or(1.0, |(w, h)| {
        (w * height) as f32 / (h * width).max(1) as f32
    });
    let code = |value: u64| u8::try_from(value).unwrap_or(2);
    let color = video
        .colour
        .as_ref()
        .map_or(Color::UNKNOWN, |colour| Color {
            primaries: code(colour.primaries),
            transfer: code(colour.transfer),
            matrix: code(colour.matrix),
            full_range: match colour.range {
                1 => Some(false),
                2 => Some(true),
                _ => None,
            },
        });
    // Matroska turns the other way round.
    let roll = video
        .projection
        .as_ref()
        .map_or(0.0, |projection| projection.roll);
    VideoFormat {
        width: width as u32,
        height: height as u32,
        // Rounded display sizes are not meant to stretch the picture.
        pixel_aspect: if (aspect - 1.0).abs() < 0.004 {
            1.0
        } else {
            aspect
        },
        rotation: (-roll).rem_euclid(360.0).round() as u32 % 360,
        frame_duration: frame_duration.filter(|&d| d > 0),
        color,
        coding: Coding {
            width: video.pixel_width as u32,
            height: video.pixel_height as u32,
            fourcc: header.map(|header| header.fourcc),
            bits_per_pixel: header.and_then(|header| header.bits_per_pixel),
            has_decoding_times: header.is_some_and(|header| header.has_decoding_times),
        },
    }
}

fn mp4_stream(index: usize, track: &mp4_tracer::Track) -> Stream {
    let description = track.descriptions().first();
    let subtitles = description.and_then(|description| Format::from_mp4(description.format().0));
    let kind = match track.kind() {
        _ if subtitles.is_some() && !track.is_chapters() => StreamKind::Subtitle,
        Mp4Kind::Video => StreamKind::Video,
        Mp4Kind::Audio => StreamKind::Audio,
        Mp4Kind::Text if !track.is_chapters() => StreamKind::Subtitle,
        _ => StreamKind::Other,
    };
    let audio = description.and_then(|description| description.audio());
    let pcm = audio.and_then(|audio| audio.pcm);
    let format = description.map_or_else(String::new, |d| d.format().to_string());
    let fourcc = description.map(|description| description.format().0);
    let older = description
        .filter(|_| kind == StreamKind::Video)
        .and_then(codec_in_mp4);
    let raw = fourcc.filter(|_| kind == StreamKind::Video);
    let raw = raw.and_then(RawFormat::from_fourcc);
    let (codec, name) = match description.map(|description| description.codec()) {
        // Sound can have the same name.
        _ if let Some(raw) = raw => (Codec::Raw(raw), UNCOMPRESSED),
        Some(Mp4Codec::H264) => (Codec::H264, "H.264"),
        Some(Mp4Codec::Hevc) => (Codec::Hevc, "HEVC"),
        Some(Mp4Codec::Av1) => (Codec::Av1, "AV1"),
        Some(Mp4Codec::Vp8) => (Codec::Vp8, "VP8"),
        Some(Mp4Codec::Vp9) => (Codec::Vp9, "VP9"),
        Some(Mp4Codec::Aac) => (Codec::Aac, "AAC"),
        Some(Mp4Codec::Opus) => (Codec::Opus, "Opus"),
        Some(Mp4Codec::Flac) => (Codec::Flac, "FLAC"),
        Some(Mp4Codec::Mp3) => (Codec::Mp3, "MP3"),
        Some(Mp4Codec::Pcm) => match pcm {
            Some(pcm) => {
                let format = PcmFormat {
                    bits: pcm.bits,
                    is_float: pcm.is_float,
                    is_signed: pcm.is_signed,
                    is_big_endian: pcm.is_big_endian,
                };
                (Codec::Pcm(format), "PCM")
            }
            None => (Codec::Other, "PCM"),
        },
        Some(Mp4Codec::Mpeg1Video) => (Codec::Older(video_tracer::Codec::Mpeg2), "MPEG-1 video"),
        Some(Mp4Codec::Ac3) => (Codec::Ac3, "AC-3"),
        Some(Mp4Codec::Eac3) => (Codec::Ac3, "E-AC-3"),
        Some(Mp4Codec::Dts) => (Codec::Dts, "DTS"),
        Some(Mp4Codec::Alac) => (Codec::Alac, "ALAC"),
        Some(Mp4Codec::Vorbis) => (Codec::Vorbis, "Vorbis"),
        Some(Mp4Codec::ALaw) => (Codec::ALaw, "A-law"),
        Some(Mp4Codec::MuLaw) => (Codec::MuLaw, "µ-law"),
        // `au02` has its headers only in the packets.
        _ if format == "av02" || format == "au02" => (Codec::Av2, "AV2"),
        _ if format == "ima4" => (Codec::Adpcm, "ADPCM"),
        _ if format == "mlpa" => (Codec::TrueHd, "TrueHD"),
        _ => match (subtitles, older) {
            (Some(format), _) => (Codec::Subtitle(format), subtitle_name(format)),
            (_, Some(codec)) => (Codec::Older(codec), older_name(codec, fourcc)),
            _ => (Codec::Other, format.as_str()),
        },
    };
    let colr = description.and_then(|description| description.extension(FourCc(*b"colr")));
    let video = description.and_then(|description| description.video());
    let several = track.descriptions().iter().skip(1).any(|other| {
        Some(other.codec()) != description.map(|d| d.codec())
            || other.config() != description.and_then(|d| d.config())
    });
    Stream {
        index,
        kind,
        codec,
        codec_name: name.to_owned(),
        config: description.and_then(|description| match (subtitles, older) {
            (Some(Format::WebVttMp4), _) => {
                description.extension(FourCc(*b"vttC")).map(<[u8]>::to_vec)
            }
            (_, Some(_)) => config_in_mp4(description),
            _ if codec == Codec::Av2 => description
                .extension(FourCc(*b"av2C"))
                .and_then(av2::config_in_mp4),
            _ => description.config().map(<[u8]>::to_vec),
        }),
        language: track.language().and_then(known_language),
        title: track.name().map(str::to_owned),
        is_default: track.is_enabled(),
        is_forced: false,
        captions: description
            .and_then(|description| Format::captions_in_mp4(description.format().0)),
        video: video.map(|video| VideoFormat {
            width: video.width,
            height: video.height,
            pixel_aspect: video.pixel_aspect.0 as f32 / video.pixel_aspect.1 as f32,
            rotation: track.rotation(),
            frame_duration: None,
            color: colr.map_or(Color::UNKNOWN, parse_colr),
            coding: Coding {
                width: video.width,
                height: video.height,
                fourcc,
                bits_per_pixel: None,
                // Files with B pictures should have other times, but some do not.
                has_decoding_times: older.is_some()
                    && track.samples().is_sorted_by_key(|sample| sample.time),
            },
        }),
        audio: audio.map(|audio| AudioFormat {
            sample_rate: audio.sample_rate,
            channels: audio.channels,
        }),
        has_start_codes: false,
        blocked: several
            .then(|| "the coding changes inside the track, which the player cannot follow".into()),
    }
}

/// Reads a `colr` box, which has an additional byte for the range in MP4 files.
fn parse_colr(colr: &[u8]) -> Color {
    let (b"nclx" | b"nclc", codes) = colr.split_at(colr.len().min(4)) else {
        return Color::UNKNOWN;
    };
    let code = |index: usize| match codes.get(2 * index..2 * index + 2) {
        Some(&[0, low]) => low,
        _ => 2,
    };
    Color {
        primaries: code(0),
        transfer: code(1),
        matrix: code(2),
        full_range: codes.get(6).map(|flags| flags & 0x80 != 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_colors() {
        let color = parse_colr(b"nclx\0\x09\0\x10\0\x09\x80");
        assert_eq!((color.primaries, color.transfer, color.matrix), (9, 16, 9));
        assert_eq!(color.full_range, Some(true));
        assert_eq!(parse_colr(b"nclc\0\x01\0\x01\0\x01").full_range, None);
        assert_eq!(parse_colr(b"pro"), Color::UNKNOWN);
    }
}
