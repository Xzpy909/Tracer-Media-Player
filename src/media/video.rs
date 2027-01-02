//! One adapter for each video tracer.
//!
//! All of them get packets as they are in the container, and give pictures in
//! the order in which they are shown. Each packet has a tag, which comes back
//! with its picture and tells its time.

use std::collections::VecDeque;
use std::thread::available_parallelism;

use super::av2::Av2;
use super::raw::Raw;
use super::{Codec, Color, Stream, Trouble, TroubleKind, guard, obstacle};

/// A decoded picture.
#[derive(Debug, Clone, PartialEq)]
pub struct Picture {
    /// The tag of the packet it was in. Without one, it follows the picture before,
    /// because AV2 packets can have several of them.
    pub tag: Option<i64>,
    pub width: usize,
    pub height: usize,
    /// How much smaller the color planes are in each direction, as powers of
    /// two.
    pub chroma_shift: (u8, u8),
    /// Bits per sample, for luma and for color.
    pub depth: (u8, u8),
    /// Y, Cb and Cr, or only Y.
    pub planes: Vec<Plane>,
    pub color: Color,
    /// Where the color samples lie in relation to those of luma, for each
    /// direction. Otherwise they lie in the middle of the luma samples.
    pub is_chroma_at_edge: (bool, bool),
    /// Whether parts of it are missing.
    pub is_damaged: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plane {
    pub width: usize,
    pub height: usize,
    /// All rows, without gaps between them.
    pub samples: Samples,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Samples {
    Bytes(Vec<u8>),
    Words(Vec<u16>),
}

impl Plane {
    pub(super) fn words<'a>(
        width: usize,
        height: usize,
        rows: impl Iterator<Item = &'a [u16]>,
    ) -> Plane {
        let mut samples = Vec::with_capacity(width * height);
        rows.take(height)
            .for_each(|row| samples.extend_from_slice(row));
        Plane {
            width,
            height,
            samples: Samples::Words(samples),
        }
    }

    fn bytes<'a>(width: usize, height: usize, rows: impl Iterator<Item = &'a [u8]>) -> Plane {
        let mut samples = Vec::with_capacity(width * height);
        rows.take(height)
            .for_each(|row| samples.extend_from_slice(row));
        Plane {
            width,
            height,
            samples: Samples::Bytes(samples),
        }
    }
}

/// What the tracers have in common.
pub(super) trait Adapter: Send {
    /// Tells when the picture of the next packet is shown, if it is known.
    fn set_time(&mut self, _time: Option<i64>) {}
    fn decode(&mut self, data: &[u8], tag: i64) -> Result<(), Trouble>;
    /// Gives a picture as soon as one can be had without waiting.
    fn next(&mut self) -> Result<Option<Picture>, Trouble>;
    /// Declares the end, so that `next` gives everything that is left.
    fn flush(&mut self);
    /// Forgets everything, to go on with a packet where decoding can start.
    fn reset(&mut self);
}

/// Decodes a video stream with its tracer.
pub struct VideoDecoder {
    adapter: Box<dyn Adapter>,
    stream: Stream,
    threads: usize,
}

impl VideoDecoder {
    /// Fails if there is no tracer for the stream, or if it does not accept the
    /// configuration.
    pub fn new(stream: &Stream) -> Result<VideoDecoder, Trouble> {
        VideoDecoder::with_threads(stream, usual_threads())
    }

    /// The same, but all work is done on the thread that asks for it.
    pub fn without_threads(stream: &Stream) -> Result<VideoDecoder, Trouble> {
        VideoDecoder::with_threads(stream, 0)
    }

    fn with_threads(stream: &Stream, threads: usize) -> Result<VideoDecoder, Trouble> {
        if let Some(trouble) = obstacle(stream) {
            return Err(trouble);
        }
        let adapter = guard(|| new_adapter(stream, threads))?;
        Ok(VideoDecoder {
            adapter,
            stream: stream.clone(),
            threads,
        })
    }

    /// Takes a packet. Pictures come out of [`next_picture`](Self::next_picture), often later.
    /// Some decoders need the `time` of the packet to tell which picture is its own.
    pub fn decode(&mut self, data: &[u8], tag: i64, time: Option<i64>) -> Result<(), Trouble> {
        let result = guard(|| {
            self.adapter.set_time(time);
            self.adapter.decode(data, tag)
        });
        self.renew_after_crash(&result);
        result
    }

    /// The next picture in the order in which they are shown, if one is ready.
    pub fn next_picture(&mut self) -> Result<Option<Picture>, Trouble> {
        let result = guard(|| self.adapter.next());
        self.renew_after_crash(&result);
        result
    }

    /// Declares the end, so that [`next_picture`](Self::next_picture) gives all that is left.
    pub fn flush(&mut self) {
        let result = guard(|| {
            self.adapter.flush();
            Ok(())
        });
        self.renew_after_crash(&result);
    }

    /// Prepares for a packet from somewhere else in the file.
    pub fn reset(&mut self) {
        let result = guard(|| {
            self.adapter.reset();
            Ok(())
        });
        self.renew_after_crash(&result);
    }

    /// Nobody knows in what state a panic left the decoder.
    fn renew_after_crash<T>(&mut self, result: &Result<T, Trouble>) {
        if result
            .as_ref()
            .is_err_and(|trouble| trouble.kind == TroubleKind::Crashed)
            && let Ok(adapter) = guard(|| new_adapter(&self.stream, self.threads))
        {
            self.adapter = adapter;
        }
    }
}

/// With 0 threads, the decoder starts none of its own.
fn new_adapter(stream: &Stream, threads: usize) -> Result<Box<dyn Adapter>, Trouble> {
    let config = stream.config.as_deref();
    Ok(match stream.codec {
        Codec::H264 => Box::new(H264::new(config, stream.has_start_codes, threads)?),
        Codec::Hevc => Box::new(Hevc::new(config, stream.has_start_codes, threads)?),
        Codec::Av1 => Box::new(Av1::new(config, threads)),
        Codec::Av2 => Box::new(Av2::new(config)),
        Codec::Vp8 => Box::new(Vp8::new()),
        Codec::Vp9 => Box::new(Vp9::new(threads)),
        Codec::Older(codec) => Box::new(Older::new(codec, stream, threads)?),
        Codec::Raw(format) => Box::new(Raw::new(format, stream)?),
        _ => return Err(Trouble::new(TroubleKind::NoTracer, "this is not video")),
    })
}

/// Threads for a decoder. One core stays free for the rest of the player.
fn usual_threads() -> usize {
    available_parallelism()
        .map_or(4, usize::from)
        .saturating_sub(1)
        .clamp(1, 16)
}

fn missing_config() -> Trouble {
    Trouble::new(
        TroubleKind::Damaged,
        "the container has no decoder configuration",
    )
}

struct H264 {
    decoder: r264_tracer::Decoder,
    has_start_codes: bool,
}

impl H264 {
    fn new(config: Option<&[u8]>, has_start_codes: bool, threads: usize) -> Result<H264, Trouble> {
        let mut decoder = r264_tracer::Decoder::with_threads(threads);
        if has_start_codes {
            // The packets can have all that is needed.
            for unit in r264_tracer::nal::annex_b_units(config.unwrap_or_default()) {
                decoder.decode_nal(unit).map_err(trouble_264)?;
            }
        } else {
            let config = config.ok_or_else(missing_config)?;
            decoder.configure(config).map_err(trouble_264)?;
        }
        Ok(H264 {
            decoder,
            has_start_codes,
        })
    }
}

fn trouble_264(error: r264_tracer::Error) -> Trouble {
    let kind = match error {
        r264_tracer::Error::Unsupported(_) => TroubleKind::Unsupported,
        r264_tracer::Error::MissingParameterSet => TroubleKind::Missing,
        _ => TroubleKind::Damaged,
    };
    Trouble::new(kind, error)
}

impl Adapter for H264 {
    fn decode(&mut self, data: &[u8], tag: i64) -> Result<(), Trouble> {
        // This is the way to tell that a picture is complete.
        let with_lengths = self.has_start_codes.then(|| {
            let units = r264_tracer::nal::annex_b_units(data);
            let with_length = |unit: &[u8]| [&(unit.len() as u32).to_be_bytes(), unit].concat();
            units.flat_map(with_length).collect::<Vec<u8>>()
        });
        self.decoder
            .decode_sample(with_lengths.as_deref().unwrap_or(data), Some(tag))
            .map_err(trouble_264)
    }

    fn next(&mut self) -> Result<Option<Picture>, Trouble> {
        let Some(frame) = self.decoder.next_frame() else {
            return Ok(None);
        };
        // Video without color comes out as 4:2:0 with grey color planes.
        let chroma_shift = match frame.chroma_format() {
            r264_tracer::ChromaFormat::Yuv422 => (1, 0),
            r264_tracer::ChromaFormat::Yuv444 => (0, 0),
            _ => (1, 1),
        };
        let codes = frame.colour_description();
        let color = Color {
            primaries: codes.map_or(2, |codes| codes.colour_primaries),
            transfer: codes.map_or(2, |codes| codes.transfer_characteristics),
            matrix: codes.map_or(2, |codes| codes.matrix_coefficients),
            // Without a description, the container may know better.
            full_range: (frame.is_full_range() || codes.is_some()).then_some(frame.is_full_range()),
        };
        let plane = |index| {
            let (width, height) = frame.plane_size(index);
            if let Some(rows) = frame.rows_16(index) {
                return Plane::words(width, height, rows);
            }
            Plane::bytes(width, height, frame.rows(index).into_iter().flatten())
        };
        Ok(Some(Picture {
            tag: frame.timestamp(),
            width: frame.width(),
            height: frame.height(),
            chroma_shift,
            depth: (frame.bit_depth(0), frame.bit_depth(1)),
            planes: (0..3).map(plane).collect(),
            color,
            is_chroma_at_edge: (true, false),
            is_damaged: frame.is_damaged(),
        }))
    }

    fn flush(&mut self) {
        self.decoder.flush();
    }

    fn reset(&mut self) {
        self.decoder.reset();
    }
}

struct Hevc {
    decoder: r265_tracer::Decoder,
    /// Size of the length before each NAL unit, or `None` with start codes.
    length_size: Option<usize>,
}

impl Hevc {
    fn new(config: Option<&[u8]>, has_start_codes: bool, threads: usize) -> Result<Hevc, Trouble> {
        let short = || {
            Trouble::new(
                TroubleKind::Damaged,
                "the decoder configuration is too short",
            )
        };
        let (length_size, sets) = if has_start_codes {
            let sets = r265_tracer::split_annex_b(config.unwrap_or_default());
            (None, sets)
        } else {
            let config = config.ok_or_else(missing_config)?;
            let (length_size, sets) = parse_hvcc(config).ok_or_else(short)?;
            (Some(length_size), sets)
        };
        let mut options = r265_tracer::Options::default();
        options.threads = threads.clamp(1, 8);
        let mut decoder = r265_tracer::Decoder::new(options);
        for set in sets {
            decoder.push_nal(set).map_err(trouble_265)?;
        }
        Ok(Hevc {
            decoder,
            length_size,
        })
    }
}

/// Reads an `hvcC` box: the size of the lengths, and the NAL units in it.
fn parse_hvcc(config: &[u8]) -> Option<(usize, Vec<&[u8]>)> {
    let length_size = usize::from(config.get(21)? & 3) + 1;
    let arrays = *config.get(22)?;
    let mut rest = config.get(23..)?;
    let mut take = |count: usize| {
        let (taken, after) = rest.split_at_checked(count)?;
        rest = after;
        Some(taken)
    };
    let mut units = Vec::new();
    for _ in 0..arrays {
        let head = take(3)?;
        for _ in 0..u16::from_be_bytes([head[1], head[2]]) {
            let length = take(2)?;
            units.push(take(u16::from_be_bytes([length[0], length[1]]).into())?);
        }
    }
    Some((length_size, units))
}

/// Splits a packet into NAL units, each of which comes after its length.
pub(super) fn units(data: &[u8], length_size: usize) -> impl Iterator<Item = &[u8]> {
    let mut rest = data;
    std::iter::from_fn(move || {
        let (length, after) = rest.split_at_checked(length_size)?;
        let length = length
            .iter()
            .fold(0, |sum, &byte| sum << 8 | usize::from(byte));
        // Damaged data may end early.
        let (unit, after) = after.split_at(length.min(after.len()));
        rest = after;
        Some(unit)
    })
    .filter(|unit| !unit.is_empty())
}

fn trouble_265(error: r265_tracer::Error) -> Trouble {
    let kind = match error {
        r265_tracer::Error::Unsupported(_) | r265_tracer::Error::TooLarge => {
            TroubleKind::Unsupported
        }
        _ => TroubleKind::Damaged,
    };
    Trouble::new(kind, error)
}

impl Adapter for Hevc {
    fn decode(&mut self, data: &[u8], tag: i64) -> Result<(), Trouble> {
        self.decoder.set_timestamp(Some(tag));
        let mut result = Ok(());
        let mut push = |unit: &[u8]| {
            let pushed = self.decoder.push_nal(unit).map_err(trouble_265);
            result = std::mem::replace(&mut result, Ok(())).and(pushed);
        };
        match self.length_size {
            Some(size) => units(data, size).for_each(&mut push),
            None => r265_tracer::split_annex_b(data)
                .into_iter()
                .for_each(&mut push),
        }
        self.decoder.end_picture();
        result
    }

    fn next(&mut self) -> Result<Option<Picture>, Trouble> {
        let Some(frame) = self.decoder.next_frame() else {
            return Ok(None);
        };
        let (x, y) = frame.chroma.subsampling();
        let chroma_shift = (u8::from(x == 2), u8::from(y == 2));
        let color = frame.color.map_or(Color::UNKNOWN, |color| Color {
            primaries: color.primaries as u8,
            transfer: color.transfer as u8,
            matrix: color.matrix as u8,
            full_range: Some(color.full_range),
        });
        let plane = |plane: r265_tracer::Plane| Plane {
            width: plane.width,
            height: plane.height,
            samples: Samples::Words(plane.data),
        };
        Ok(Some(Picture {
            tag: frame.timestamp,
            width: frame.width,
            height: frame.height,
            chroma_shift,
            depth: (frame.bit_depth_luma as u8, frame.bit_depth_chroma as u8),
            // The types of `chroma_sample_loc_type` in H.265, figure E.1.
            is_chroma_at_edge: (
                matches!(frame.chroma_location, 0 | 2 | 4),
                matches!(frame.chroma_location, 2 | 3),
            ),
            planes: frame.planes.into_iter().map(plane).collect(),
            color,
            is_damaged: frame.damaged,
        }))
    }

    fn flush(&mut self) {
        self.decoder.flush();
    }

    fn reset(&mut self) {
        self.decoder.reset();
    }
}

/// Frames of decoders that work on them in the background. Looking at the
/// samples waits for that, so the newest ones stay here for a while.
struct Waiting<F> {
    frames: VecDeque<(i64, F)>,
    /// How many to keep.
    keep: usize,
    is_flushing: bool,
}

impl<F> Waiting<F> {
    fn new(keep: usize) -> Waiting<F> {
        Waiting {
            frames: VecDeque::new(),
            keep,
            is_flushing: false,
        }
    }

    fn push(&mut self, tag: i64, frames: Vec<F>) {
        self.is_flushing = false;
        self.frames
            .extend(frames.into_iter().map(|frame| (tag, frame)));
    }

    fn pop(&mut self) -> Option<(i64, F)> {
        let is_ready = self.is_flushing || self.frames.len() > self.keep;
        if is_ready {
            self.frames.pop_front()
        } else {
            None
        }
    }

    fn clear(&mut self) {
        self.frames.clear();
        self.is_flushing = false;
    }
}

struct Av1 {
    decoder: av1_tracer::Decoder,
    waiting: Waiting<av1_tracer::Frame>,
    /// The sequence header in the `av1C` box. The stream may leave it out.
    header: Vec<u8>,
    threads: usize,
}

impl Av1 {
    fn new(config: Option<&[u8]>, threads: usize) -> Av1 {
        let header = config
            .and_then(|config| config.get(4..))
            .unwrap_or_default()
            .to_vec();
        let mut av1 = Av1 {
            decoder: av1_tracer::Decoder::new(),
            waiting: Waiting::new(threads),
            header,
            threads,
        };
        av1.reset();
        av1
    }
}

fn trouble_av1(error: av1_tracer::DecodeError) -> Trouble {
    let kind = match error {
        av1_tracer::DecodeError::Unsupported(_) => TroubleKind::Unsupported,
        av1_tracer::DecodeError::MissingReference => TroubleKind::Missing,
        _ => TroubleKind::Damaged,
    };
    Trouble::new(kind, error)
}

impl Adapter for Av1 {
    fn decode(&mut self, data: &[u8], tag: i64) -> Result<(), Trouble> {
        let frames = self.decoder.decode(data).map_err(trouble_av1)?;
        self.waiting.push(tag, frames);
        Ok(())
    }

    fn next(&mut self) -> Result<Option<Picture>, Trouble> {
        let Some((tag, frame)) = self.waiting.pop() else {
            return Ok(None);
        };
        let (chroma_shift, is_monochrome) = match frame.layout() {
            av1_tracer::ChromaLayout::Monochrome => ((0, 0), true),
            av1_tracer::ChromaLayout::Yuv420 => ((1, 1), false),
            av1_tracer::ChromaLayout::Yuv422 => ((1, 0), false),
            av1_tracer::ChromaLayout::Yuv444 => ((0, 0), false),
        };
        let color = frame.color();
        let planes = frame.planes().take(if is_monochrome { 1 } else { 3 });
        let planes = planes.map(|plane| match plane.rows_of_bytes() {
            Some(rows) => Plane::bytes(plane.width(), plane.height(), rows),
            None => Plane::words(plane.width(), plane.height(), plane.rows()),
        });
        Ok(Some(Picture {
            tag: Some(tag),
            width: frame.width(),
            height: frame.height(),
            chroma_shift,
            depth: (frame.bit_depth(), frame.bit_depth()),
            planes: planes.collect(),
            color: Color {
                primaries: color.primaries,
                transfer: color.transfer,
                matrix: color.matrix,
                full_range: Some(color.full_range),
            },
            is_chroma_at_edge: (
                true,
                color.chroma_position == av1_tracer::ChromaPosition::Colocated,
            ),
            is_damaged: false,
        }))
    }

    fn flush(&mut self) {
        self.waiting.is_flushing = true;
    }

    fn reset(&mut self) {
        self.waiting.clear();
        // The tracer has no way to forget only the frames.
        self.decoder = av1_tracer::Decoder::new();
        self.decoder.set_threads(self.threads.max(1));
        if !self.header.is_empty() {
            // If it is wrong, the packets have their own.
            let _ = self.decoder.decode(&self.header);
        }
    }
}

fn trouble_vpx(error: vpx_tracer::DecodeError) -> Trouble {
    let kind = match error {
        vpx_tracer::DecodeError::Unsupported(_) => TroubleKind::Unsupported,
        vpx_tracer::DecodeError::MissingReference => TroubleKind::Missing,
        _ => TroubleKind::Damaged,
    };
    Trouble::new(kind, error)
}

fn picture_vpx(tag: i64, frame: &vpx_tracer::Frame) -> Picture {
    let chroma_shift = match frame.layout() {
        vpx_tracer::ChromaLayout::Yuv420 => (1, 1),
        vpx_tracer::ChromaLayout::Yuv422 => (1, 0),
        vpx_tracer::ChromaLayout::Yuv440 => (0, 1),
        _ => (0, 0),
    };
    let (primaries, transfer, matrix) = match frame.color_space() {
        vpx_tracer::ColorSpace::Bt601 | vpx_tracer::ColorSpace::Smpte170 => (6, 6, 6),
        vpx_tracer::ColorSpace::Bt709 => (1, 1, 1),
        vpx_tracer::ColorSpace::Smpte240 => (7, 7, 7),
        // The transfer function is only in the container.
        vpx_tracer::ColorSpace::Bt2020 => (9, 2, 9),
        vpx_tracer::ColorSpace::Srgb => (1, 13, 0),
        _ => (2, 2, 2),
    };
    let planes = frame.planes();
    let planes = planes.map(|plane| Plane::words(plane.width(), plane.height(), plane.rows()));
    Picture {
        tag: Some(tag),
        width: frame.width(),
        height: frame.height(),
        chroma_shift,
        depth: (frame.bit_depth(), frame.bit_depth()),
        planes: planes.collect(),
        color: Color {
            primaries,
            transfer,
            matrix,
            full_range: Some(frame.full_range()),
        },
        is_chroma_at_edge: (true, false),
        is_damaged: false,
    }
}

struct Vp8 {
    decoder: vpx_tracer::vp8::Decoder,
    waiting: Waiting<vpx_tracer::Frame>,
}

impl Vp8 {
    fn new() -> Vp8 {
        Vp8 {
            decoder: vpx_tracer::vp8::Decoder::new(),
            waiting: Waiting::new(0),
        }
    }
}

impl Adapter for Vp8 {
    fn decode(&mut self, data: &[u8], tag: i64) -> Result<(), Trouble> {
        self.waiting
            .push(tag, self.decoder.decode(data).map_err(trouble_vpx)?);
        Ok(())
    }

    fn next(&mut self) -> Result<Option<Picture>, Trouble> {
        Ok(self.waiting.pop().map(|(tag, frame)| {
            // The bit in a VP8 stream says BT.601 whatever the video holds.
            let color = Color {
                full_range: Some(frame.full_range()),
                ..Color::UNKNOWN
            };
            Picture {
                color,
                ..picture_vpx(tag, &frame)
            }
        }))
    }

    fn flush(&mut self) {
        self.waiting.is_flushing = true;
    }

    fn reset(&mut self) {
        *self = Vp8::new();
    }
}

struct Vp9 {
    decoder: vpx_tracer::vp9::Decoder,
    waiting: Waiting<vpx_tracer::Frame>,
    threads: usize,
}

impl Vp9 {
    fn new(threads: usize) -> Vp9 {
        let mut decoder = vpx_tracer::vp9::Decoder::new();
        decoder.set_threads(threads.max(1));
        Vp9 {
            decoder,
            waiting: Waiting::new(threads),
            threads,
        }
    }
}

impl Adapter for Vp9 {
    fn decode(&mut self, data: &[u8], tag: i64) -> Result<(), Trouble> {
        self.waiting
            .push(tag, self.decoder.decode(data).map_err(trouble_vpx)?);
        Ok(())
    }

    fn next(&mut self) -> Result<Option<Picture>, Trouble> {
        Ok(self
            .waiting
            .pop()
            .map(|(tag, frame)| picture_vpx(tag, &frame)))
    }

    fn flush(&mut self) {
        self.waiting.is_flushing = true;
    }

    fn reset(&mut self) {
        *self = Vp9::new(self.threads);
    }
}

struct Older {
    decoder: video_tracer::Decoder,
}

impl Older {
    fn new(codec: video_tracer::Codec, stream: &Stream, threads: usize) -> Result<Older, Trouble> {
        let mut decoder = video_tracer::Decoder::with_threads(codec, threads.max(1));
        if let Some(video) = &stream.video {
            let coding = &video.coding;
            // The configuration may only make sense with these.
            decoder.set_size(coding.width as usize, coding.height as usize);
            if let Some(fourcc) = coding.fourcc {
                decoder.set_fourcc(fourcc);
            }
            if let Some(bits) = coding.bits_per_pixel {
                decoder.set_bits_per_pixel(bits);
            }
            decoder.set_decoding_times(coding.has_decoding_times);
        }
        if let Some(config) = &stream.config {
            // Some files have nothing but zeros there. The packets can have it too, and
            // if not, decoding them fails.
            match decoder.configure(config).map_err(trouble_older) {
                Err(trouble) if trouble.kind == TroubleKind::Unsupported => return Err(trouble),
                _ => {}
            }
        }
        Ok(Older { decoder })
    }
}

fn trouble_older(error: video_tracer::Error) -> Trouble {
    let kind = match error {
        video_tracer::Error::Unsupported(_) => TroubleKind::Unsupported,
        video_tracer::Error::Missing(_) => TroubleKind::Missing,
        _ => TroubleKind::Damaged,
    };
    Trouble::new(kind, error)
}

/// Whether the color samples lie at the left edge of those of luma, and not in
/// the middle. The tracer does not tell, so this is what the standards say.
fn is_chroma_at_left(codec: video_tracer::Codec) -> bool {
    use video_tracer::Codec;
    !matches!(
        codec,
        Codec::MotionJpeg
            | Codec::H263
            | Codec::SorensonSpark
            | Codec::Theora
            | Codec::Vp3
            | Codec::Vp6
            | Codec::Vp6Flash
            | Codec::Vp6FlashAlpha
    )
}

impl Adapter for Older {
    fn decode(&mut self, data: &[u8], tag: i64) -> Result<(), Trouble> {
        self.decoder.decode(data, Some(tag)).map_err(trouble_older)
    }

    fn next(&mut self) -> Result<Option<Picture>, Trouble> {
        let Some(frame) = self.decoder.next_frame() else {
            return Ok(None);
        };
        let (chroma_shift, is_grey) = match frame.chroma_format() {
            video_tracer::ChromaFormat::Yuv420 => ((1, 1), false),
            video_tracer::ChromaFormat::Yuv422 => ((1, 0), false),
            video_tracer::ChromaFormat::Yuv444 => ((0, 0), false),
            video_tracer::ChromaFormat::Yuv440 => ((0, 1), false),
            video_tracer::ChromaFormat::Yuv411 => ((2, 0), false),
            video_tracer::ChromaFormat::Yuv410 => ((2, 2), false),
            video_tracer::ChromaFormat::Gray => ((0, 0), true),
            other => {
                let what = format!("the player does not know pictures with {other:?}");
                return Err(Trouble::new(TroubleKind::Unsupported, what));
            }
        };
        let plane = |index| {
            let (width, height) = frame.plane_size(index);
            if let Some(rows) = frame.rows_16(index) {
                return Plane::words(width, height, rows);
            }
            let mut samples = Vec::with_capacity(width * height);
            frame
                .rows(index)
                .into_iter()
                .flatten()
                .for_each(|row| samples.extend_from_slice(row));
            Plane {
                width,
                height,
                samples: Samples::Bytes(samples),
            }
        };
        let color = frame.color();
        Ok(Some(Picture {
            tag: frame.timestamp(),
            width: frame.width(),
            height: frame.height(),
            chroma_shift,
            depth: (frame.bit_depth(0), frame.bit_depth(0)),
            // Another plane can tell how opaque the picture is, but there is
            // nothing behind it.
            planes: (0..if is_grey { 1 } else { 3 }).map(plane).collect(),
            color: Color {
                primaries: color.primaries,
                transfer: color.transfer,
                matrix: color.matrix,
                full_range: color.full_range,
            },
            is_chroma_at_edge: (is_chroma_at_left(self.decoder.codec()), false),
            is_damaged: frame.is_damaged(),
        }))
    }

    fn flush(&mut self) {
        self.decoder.flush();
    }

    fn reset(&mut self) {
        self.decoder.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::StreamKind;

    #[test]
    fn splits_packets() {
        let data = [0, 2, 7, 8, 0, 0, 0, 9, 5];
        let found: Vec<&[u8]> = units(&data, 2).collect();
        assert_eq!(found, [&[7, 8][..], &[5]]);
    }

    #[test]
    fn goes_on_with_a_damaged_configuration() {
        let mut stream = Stream {
            index: 0,
            kind: StreamKind::Video,
            codec: Codec::Older(video_tracer::Codec::Mpeg4),
            codec_name: String::new(),
            config: Some([&[0, 0, 1, 0, 0, 0, 1, 0x20][..], &[0; 10]].concat()),
            language: None,
            title: None,
            is_default: true,
            is_forced: false,
            captions: None,
            video: None,
            audio: None,
            has_start_codes: false,
            blocked: None,
        };
        assert!(VideoDecoder::new(&stream).is_ok());
        // This one is for something that nobody can decode here.
        if let Some(config) = &mut stream.config {
            config[8..12].copy_from_slice(&[0x07, 0, 0, 0]);
        }
        let trouble = VideoDecoder::new(&stream).err().unwrap();
        assert_eq!(trouble.kind, TroubleKind::Unsupported);
    }

    #[test]
    fn reads_the_configuration_of_hevc() {
        let mut config = vec![0; 21];
        config.extend([3, 1, 0x20, 0, 2, 0, 1, 42, 0, 2, 43, 44]);
        let (length_size, units) = parse_hvcc(&config).unwrap();
        assert_eq!(length_size, 4);
        assert_eq!(units, [&[42][..], &[43, 44]]);
        assert!(parse_hvcc(&config[..config.len() - 1]).is_none());
    }
}
