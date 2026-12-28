//! One adapter for each sound tracer.

use audio_tracer::adpcm;
use audio_tracer::pcm::{self, Encoding};

use super::wave::WaveFormat;
use super::{Codec, PcmFormat, Speaker, Stream, Trouble, TroubleKind, guard, obstacle};

/// Decoded sound.
#[derive(Debug, Clone, PartialEq)]
pub struct Sound {
    pub sample_rate: u32,
    /// Where each channel belongs.
    pub speakers: Vec<Speaker>,
    /// One value for each channel in turn, mostly from -1 to 1.
    pub samples: Vec<f32>,
    /// What went wrong in a part of the packet, while the rest is here.
    pub trouble: Option<Trouble>,
}

impl Sound {
    /// Number of samples of each channel.
    pub fn len(&self) -> usize {
        self.samples.len() / self.speakers.len().max(1)
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// For packets that gave nothing yet.
    fn nothing() -> Sound {
        Sound {
            sample_rate: 0,
            speakers: Vec::new(),
            samples: Vec::new(),
            trouble: None,
        }
    }

    /// Puts the frames of a packet together. It only fails if there are none.
    fn join(frames: impl IntoIterator<Item = Result<Sound, Trouble>>) -> Result<Sound, Trouble> {
        let mut whole = Sound::nothing();
        for frame in frames {
            match frame {
                Ok(frame) if whole.is_empty() => {
                    let trouble = whole.trouble.take();
                    whole = Sound { trouble, ..frame };
                }
                Ok(frame)
                    if (frame.sample_rate, &frame.speakers)
                        == (whole.sample_rate, &whole.speakers) =>
                {
                    whole.samples.extend(frame.samples);
                }
                Ok(_) => {
                    let what = "the channels or the sample rate change inside a packet";
                    whole.trouble = Some(Trouble::new(TroubleKind::Unsupported, what));
                }
                Err(trouble) => whole.trouble = whole.trouble.or(Some(trouble)),
            }
        }
        match whole.trouble {
            Some(trouble) if whole.samples.is_empty() => Err(trouble),
            _ => Ok(whole),
        }
    }
}

/// What the tracers have in common.
trait Adapter: Send {
    fn decode(&mut self, data: &[u8]) -> Result<Sound, Trouble>;

    /// Gives what is left at the end.
    fn finish(&mut self) -> Result<Sound, Trouble> {
        Ok(Sound::nothing())
    }
}

/// Decodes a sound stream with its tracer.
pub struct AudioDecoder {
    adapter: Box<dyn Adapter>,
    stream: Stream,
    /// Whether nothing was decoded since the last jump.
    has_jumped: bool,
}

impl AudioDecoder {
    /// Fails if there is no tracer for the stream, or if it does not accept the
    /// configuration.
    pub fn new(stream: &Stream) -> Result<AudioDecoder, Trouble> {
        if let Some(trouble) = obstacle(stream) {
            return Err(trouble);
        }
        let adapter = guard(|| new_adapter(stream))?;
        Ok(AudioDecoder {
            adapter,
            stream: stream.clone(),
            has_jumped: false,
        })
    }

    /// Decodes a packet.
    pub fn decode(&mut self, data: &[u8]) -> Result<Sound, Trouble> {
        let mut result = guard(|| self.adapter.decode(data));
        match &mut result {
            Ok(sound) => self.has_jumped &= sound.is_empty(),
            Err(trouble) if trouble.kind == TroubleKind::Crashed => self.renew(),
            // These can only start at some packets.
            Err(trouble)
                if self.has_jumped
                    && trouble.kind == TroubleKind::Damaged
                    && matches!(self.stream.codec, Codec::TrueHd | Codec::Wma) =>
            {
                trouble.kind = TroubleKind::Missing;
            }
            Err(_) => {}
        }
        result
    }

    /// Gives what is left after the last packet.
    pub fn finish(&mut self) -> Result<Sound, Trouble> {
        guard(|| self.adapter.finish())
    }

    /// Prepares for a packet from somewhere else in the file.
    pub fn reset(&mut self) {
        self.renew();
        self.has_jumped = true;
    }

    fn renew(&mut self) {
        if let Ok(adapter) = guard(|| new_adapter(&self.stream)) {
            self.adapter = adapter;
        }
    }

    /// Whether sound can come out with a later packet than the one it starts in.
    pub fn is_late(&self) -> bool {
        self.stream.codec == Codec::Wma
    }
}

fn missing_config() -> Trouble {
    Trouble::new(
        TroubleKind::Damaged,
        "the container has no decoder configuration",
    )
}

fn new_adapter(stream: &Stream) -> Result<Box<dyn Adapter>, Trouble> {
    use audio_tracer::{ac3, alac, dts, mp1, mp2, mp3, truehd, vorbis, wavpack, wma};
    let config = stream.config.as_deref();
    let needed = || config.ok_or_else(missing_config);
    Ok(match stream.codec {
        Codec::Aac => match config {
            Some(config) => Box::new(Aac::new(config)?),
            None => Box::new(Adts(None)),
        },
        Codec::Opus => Box::new(Opus::new(needed()?)?),
        Codec::Flac => Box::new(Flac::new(needed()?)?),
        Codec::Pcm(format) => Box::new(Pcm::new(stream, pcm_format(format)?)?),
        Codec::MuLaw => Box::new(Pcm::new(stream, law(Encoding::MuLaw))?),
        Codec::ALaw => Box::new(Pcm::new(stream, law(Encoding::ALaw))?),
        Codec::Adpcm => Box::new(Adpcm::new(stream)?),
        Codec::Ac3 => {
            let mut decoder = ac3::Decoder::new();
            Box::new(Simple(move |data: &[u8]| decoder.decode(data)))
        }
        Codec::Dts => {
            let mut decoder = dts::Decoder::new();
            Box::new(Simple(move |data: &[u8]| decoder.decode(data)))
        }
        Codec::TrueHd => {
            let mut decoder = truehd::Decoder::new();
            Box::new(Simple(move |data: &[u8]| decoder.decode(data)))
        }
        Codec::Mp1 => {
            let mut decoder = mp1::Decoder::new();
            Box::new(Simple(move |data: &[u8]| decoder.decode(data)))
        }
        Codec::Mp2 => {
            let mut decoder = mp2::Decoder::new();
            Box::new(Simple(move |data: &[u8]| decoder.decode(data)))
        }
        Codec::Mp3 => {
            let mut decoder = mp3::Decoder::new();
            Box::new(Simple(move |data: &[u8]| decoder.decode(data)))
        }
        Codec::Alac => {
            let mut decoder = alac::Decoder::new(needed()?).map_err(trouble_audio)?;
            Box::new(Simple(move |data: &[u8]| decoder.decode(data)))
        }
        Codec::Vorbis => {
            let decoder = vorbis::Decoder::from_container(needed()?);
            let mut decoder = decoder.map_err(trouble_audio)?;
            Box::new(Simple(move |data: &[u8]| decoder.decode(data)))
        }
        Codec::WavPack => {
            let mut decoder = wavpack::Decoder::new();
            let version = config.and_then(|config| config.first_chunk().copied());
            Box::new(Simple(move |data: &[u8]| {
                match whole_wavpack(data, version) {
                    Some(blocks) => decoder.decode(&blocks),
                    None => decoder.decode(data),
                }
            }))
        }
        Codec::Wma => Box::new(Wma(wma::Decoder::new(needed()?).map_err(trouble_audio)?)),
        _ => return Err(Trouble::new(TroubleKind::NoTracer, "this is not sound")),
    })
}

fn trouble_aac(error: aac_tracer::DecodeError) -> Trouble {
    let kind = match error {
        aac_tracer::DecodeError::Unsupported(_) => TroubleKind::Unsupported,
        _ => TroubleKind::Damaged,
    };
    Trouble::new(kind, error)
}

struct Aac(aac_tracer::Decoder);

impl Aac {
    fn new(config: &[u8]) -> Result<Aac, Trouble> {
        let config = aac_tracer::AudioConfig::new(config).map_err(trouble_aac)?;
        Ok(Aac(aac_tracer::Decoder::new(config)))
    }
}

fn sound_aac(frame: &aac_tracer::Frame) -> Sound {
    let channels = frame.channels();
    let mut samples = Vec::with_capacity(frame.len() * channels.len());
    for index in 0..frame.len() {
        samples.extend(channels.iter().map(|channel| channel[index]));
    }
    let speakers = frame.speakers().iter();
    Sound {
        sample_rate: frame.sample_rate(),
        speakers: speakers.map(|&speaker| speaker.into()).collect(),
        samples,
        trouble: None,
    }
}

impl Adapter for Aac {
    fn decode(&mut self, data: &[u8]) -> Result<Sound, Trouble> {
        let frame = self.0.decode(data).map_err(trouble_aac)?;
        Ok(sound_aac(&frame))
    }
}

/// AAC whose packets start with a header (ADTS), as in transport streams. The
/// first one makes the decoder.
struct Adts(Option<aac_tracer::Decoder>);

impl Adapter for Adts {
    fn decode(&mut self, data: &[u8]) -> Result<Sound, Trouble> {
        let packets = aac_tracer::AdtsReader::new(data);
        let frames = packets.flat_map(|packet| {
            let mut decode = || {
                let packet = packet?;
                let decoder = match &mut self.0 {
                    Some(decoder) => decoder,
                    none => none.insert(aac_tracer::Decoder::new(packet.config()?)),
                };
                decoder.decode_adts(&packet)
            };
            match decode() {
                Ok(frames) => frames.iter().map(|frame| Ok(sound_aac(frame))).collect(),
                Err(error) => vec![Err(trouble_aac(error))],
            }
        });
        Sound::join(frames)
    }
}

fn trouble_opus(error: opus_tracer::Error) -> Trouble {
    Trouble::new(TroubleKind::Damaged, error)
}

/// Opus always decodes to this rate here.
const OPUS_RATE: u32 = 48000;

struct Opus {
    decoder: opus_tracer::MultistreamDecoder,
    speakers: Vec<Speaker>,
    buffer: Vec<f32>,
}

impl Opus {
    fn new(config: &[u8]) -> Result<Opus, Trouble> {
        let head = if config.starts_with(b"OpusHead") {
            opus_tracer::OpusHead::parse(config)
        } else {
            opus_tracer::OpusHead::parse(&opus_head(config).ok_or_else(missing_config)?)
        };
        let head = head.map_err(trouble_opus)?;
        let channels = head.mapping.channels();
        let speakers = match head.mapping_family {
            0 | 1 => Speaker::of_opus(channels),
            _ => vec![Speaker::Unknown; channels],
        };
        let decoder = opus_tracer::MultistreamDecoder::new(OPUS_RATE, head.mapping);
        let mut decoder = decoder.map_err(trouble_opus)?;
        decoder.set_gain(head.output_gain);
        // The longest packet has 120 ms.
        let buffer = vec![0.0; OPUS_RATE as usize * 120 / 1000 * channels];
        Ok(Opus {
            decoder,
            speakers,
            buffer,
        })
    }
}

impl Adapter for Opus {
    fn decode(&mut self, data: &[u8]) -> Result<Sound, Trouble> {
        let length = self.decoder.decode(data, &mut self.buffer);
        let length = length.map_err(trouble_opus)?;
        Ok(Sound {
            sample_rate: OPUS_RATE,
            speakers: self.speakers.clone(),
            samples: self.buffer[..length * self.speakers.len()].to_vec(),
            trouble: None,
        })
    }
}

/// Turns a `dOps` box of an MP4 file into the header of Ogg files. It has the
/// same fields, but with the most significant byte first.
fn opus_head(dops: &[u8]) -> Option<Vec<u8>> {
    let (fixed, table) = dops.split_at_checked(11)?;
    let &[_, channels, s0, s1, r0, r1, r2, r3, g0, g1, family] = fixed else {
        return None;
    };
    let mut head = b"OpusHead".to_vec();
    head.extend([1, channels, s1, s0, r3, r2, r1, r0, g1, g0, family]);
    head.extend(table);
    Some(head)
}

fn trouble_flac(error: flac_tracer::Error) -> Trouble {
    let kind = match error {
        flac_tracer::Error::Unsupported(_) => TroubleKind::Unsupported,
        _ => TroubleKind::Damaged,
    };
    Trouble::new(kind, error)
}

struct Flac {
    decoder: flac_tracer::FrameDecoder,
    speakers: Vec<Speaker>,
}

impl Flac {
    fn new(config: &[u8]) -> Result<Flac, Trouble> {
        // In MP4 files, a version and flags come first.
        let header = config.strip_prefix(&[0; 4]).unwrap_or(config);
        let decoder = flac_tracer::FrameDecoder::from_header(header).map_err(trouble_flac)?;
        let channels = decoder.stream_info().channels;
        let speakers = flac_tracer::Speaker::of_channels(channels, decoder.metadata());
        let speakers = speakers
            .into_iter()
            .map(|speaker| speaker.map_or(Speaker::Unknown, Speaker::from));
        Ok(Flac {
            speakers: speakers.collect(),
            decoder,
        })
    }
}

impl Adapter for Flac {
    fn decode(&mut self, data: &[u8]) -> Result<Sound, Trouble> {
        let frame = self.decoder.decode(data).map_err(trouble_flac)?;
        let mut samples = Vec::new();
        frame.append_interleaved_f32(&mut samples);
        let channels = frame.channels().len();
        Ok(Sound {
            sample_rate: frame.sample_rate(),
            speakers: if channels == self.speakers.len() {
                self.speakers.clone()
            } else {
                Speaker::of_wave(channels)
            },
            samples,
            trouble: None,
        })
    }
}

fn trouble_audio(error: audio_tracer::DecodeError) -> Trouble {
    let kind = match error {
        audio_tracer::DecodeError::Unsupported(_) => TroubleKind::Unsupported,
        _ => TroubleKind::Damaged,
    };
    Trouble::new(kind, error)
}

type Frame = Result<audio_tracer::Frame, audio_tracer::DecodeError>;

fn sound_audio(frame: Frame) -> Result<Sound, Trouble> {
    let frame = frame.map_err(trouble_audio)?;
    let speakers = frame.speakers().iter();
    Ok(Sound {
        sample_rate: frame.sample_rate(),
        speakers: speakers.map(|&speaker| speaker.into()).collect(),
        samples: frame.to_interleaved(),
        trouble: None,
    })
}

/// The decoders of `audio-tracer` that give a frame for each packet.
struct Simple<F>(F);

impl<F: FnMut(&[u8]) -> Frame + Send> Adapter for Simple<F> {
    fn decode(&mut self, data: &[u8]) -> Result<Sound, Trouble> {
        sound_audio((self.0)(data))
    }
}

struct Wma(audio_tracer::wma::Decoder);

impl Adapter for Wma {
    fn decode(&mut self, data: &[u8]) -> Result<Sound, Trouble> {
        Sound::join(self.0.decode(data).into_iter().map(sound_audio))
    }

    fn finish(&mut self) -> Result<Sound, Trouble> {
        Sound::join(self.0.finish().into_iter().map(sound_audio))
    }
}

/// Channels that stay in the order of the file. The tracer sorts those it knows.
fn unknown(channels: usize) -> Vec<audio_tracer::Speaker> {
    vec![audio_tracer::Speaker::Unknown; channels]
}

/// Sound without compression, or with that of telephones.
struct Pcm {
    decoder: pcm::Decoder,
    speakers: Vec<Speaker>,
}

fn law(encoding: Encoding) -> pcm::Format {
    pcm::Format::new(encoding, 1, false)
}

fn pcm_format(format: PcmFormat) -> Result<pcm::Format, Trouble> {
    let encoding = match (format.is_float, format.is_signed) {
        (true, _) => Encoding::Float,
        (false, true) => Encoding::Signed,
        (false, false) => Encoding::Unsigned,
    };
    if !matches!(
        (format.bits, format.is_float),
        (1..=32, false) | (32 | 64, true)
    ) {
        let what = format!("PCM with {} bits", format.bits);
        return Err(Trouble::new(TroubleKind::Unsupported, what));
    }
    let bytes = format.bits.div_ceil(8) as usize;
    Ok(pcm::Format::new(encoding, bytes, format.is_big_endian))
}

impl Pcm {
    fn new(stream: &Stream, format: pcm::Format) -> Result<Pcm, Trouble> {
        let audio = stream.audio.as_ref().ok_or_else(missing_config)?;
        let channels = audio.channels as usize;
        let decoder = pcm::Decoder::new(format, audio.sample_rate, &unknown(channels));
        Ok(Pcm {
            decoder: decoder.map_err(trouble_audio)?,
            speakers: Speaker::of_wave(channels),
        })
    }
}

impl Adapter for Pcm {
    fn decode(&mut self, data: &[u8]) -> Result<Sound, Trouble> {
        Ok(Sound {
            speakers: self.speakers.clone(),
            ..sound_audio(self.decoder.decode(data))?
        })
    }
}

struct Adpcm {
    decoder: adpcm::Decoder,
    speakers: Vec<Speaker>,
}

impl Adpcm {
    fn new(stream: &Stream) -> Result<Adpcm, Trouble> {
        let (format, sample_rate, channels) = match &stream.config {
            Some(config) => {
                let wave = WaveFormat::read(config).ok_or_else(missing_config)?;
                let format = match wave.tag {
                    0x02 => adpcm::Format::microsoft(wave.block, more_factors(wave.extra)),
                    0x69 => adpcm::Format::Xbox,
                    _ => adpcm::Format::ima(wave.block, wave.bits),
                };
                (format, wave.sample_rate, wave.channels)
            }
            None => {
                let audio = stream.audio.as_ref().ok_or_else(missing_config)?;
                let channels = audio.channels as usize;
                (adpcm::Format::Apple, audio.sample_rate, channels)
            }
        };
        let decoder = adpcm::Decoder::new(format, sample_rate, &unknown(channels));
        Ok(Adpcm {
            decoder: decoder.map_err(trouble_audio)?,
            speakers: Speaker::of_wave(channels),
        })
    }
}

/// Pairs of factors after the seven usual ones, from the end of a `WAVEFORMATEX`:
/// the samples in a packet, the number of pairs, and the pairs.
fn more_factors(extra: &[u8]) -> Vec<[i16; 2]> {
    let (numbers, _) = extra.as_chunks::<2>();
    let numbers = numbers.iter().map(|&bytes| i16::from_le_bytes(bytes));
    let numbers: Vec<i16> = numbers.collect();
    let count = numbers.get(1).map_or(0, |&count| count.max(0) as usize);
    let (pairs, _) = numbers.get(2..).unwrap_or_default().as_chunks::<2>();
    pairs.iter().copied().take(count).skip(7).collect()
}

impl Adapter for Adpcm {
    fn decode(&mut self, data: &[u8]) -> Result<Sound, Trouble> {
        // Containers may put several packets together.
        let blocks = data.chunks(self.decoder.block().max(1));
        let sound = Sound::join(blocks.map(|block| sound_audio(self.decoder.decode(block))))?;
        Ok(Sound {
            speakers: self.speakers.clone(),
            ..sound
        })
    }
}

/// Puts back the parts of WavPack headers that Matroska leaves out. Packets that
/// are complete give `None`.
///
/// Matroska has the number of samples first, and then for each block the flags,
/// the checksum, and if there are several, the size.
fn whole_wavpack(data: &[u8], version: Option<[u8; 2]>) -> Option<Vec<u8>> {
    const IS_LAST: u32 = 1 << 12;
    const IS_ONLY: u32 = 3 << 11;
    if data.starts_with(b"wvpk") {
        return None;
    }
    let (samples, mut rest) = data.split_first_chunk::<4>()?;
    let mut blocks = Vec::with_capacity(data.len() + 64);
    let mut is_last = false;
    while !is_last {
        let (flags, after) = rest.split_first_chunk::<4>()?;
        let (checksum, after) = after.split_first_chunk::<4>()?;
        let bits = u32::from_le_bytes(*flags);
        is_last = bits & IS_LAST != 0;
        let block;
        (block, rest) = if bits & IS_ONLY == IS_ONLY {
            (after, &[][..])
        } else {
            let (size, after) = after.split_first_chunk::<4>()?;
            after.split_at_checked(u32::from_le_bytes(*size) as usize)?
        };
        // The size counts from after itself.
        let size = u32::try_from(block.len()).ok()?.checked_add(24)?;
        blocks.extend(b"wvpk");
        blocks.extend(size.to_le_bytes());
        blocks.extend(version.unwrap_or([0x10, 0x04]));
        blocks.extend([0, 0]);
        // The length of the file is unknown, and nobody needs the place in it.
        blocks.extend(u32::MAX.to_le_bytes());
        blocks.extend([0; 4]);
        blocks.extend(samples);
        blocks.extend(flags);
        blocks.extend(checksum);
        blocks.extend(block);
    }
    Some(blocks)
}

#[cfg(test)]
mod tests {
    use super::super::{AudioFormat, StreamKind};
    use super::*;

    /// Decodes a packet without compression.
    fn read(data: &[u8], format: (u32, bool, bool, bool), channels: u32) -> Sound {
        let (bits, is_float, is_signed, is_big_endian) = format;
        let stream = Stream {
            index: 0,
            kind: StreamKind::Audio,
            codec: Codec::Pcm(PcmFormat {
                bits,
                is_float,
                is_signed,
                is_big_endian,
            }),
            codec_name: "PCM".into(),
            config: None,
            language: None,
            title: None,
            is_default: true,
            is_forced: false,
            video: None,
            audio: Some(AudioFormat {
                sample_rate: 48000,
                channels,
            }),
            captions: None,
            has_start_codes: false,
            blocked: None,
        };
        AudioDecoder::new(&stream).unwrap().decode(data).unwrap()
    }

    #[test]
    fn reads_uncompressed_sound() {
        let samples = |data: &[u8], format, channels| read(data, format, channels).samples;
        assert_eq!(
            samples(&[0, 0x40, 0, 0x80], (16, false, true, false), 2),
            [0.5, -1.0]
        );
        assert_eq!(samples(&[0x40, 0, 0], (24, false, true, true), 1), [0.5]);
        assert_eq!(samples(&[128, 0], (8, false, false, false), 1), [0.0, -1.0]);
        assert_eq!(
            samples(&0.25f32.to_le_bytes(), (32, true, true, false), 1),
            [0.25]
        );
        assert_eq!(
            samples(&0.25f64.to_be_bytes(), (64, true, true, true), 1),
            [0.25]
        );
        // A sample that is cut off is left out.
        assert_eq!(samples(&[0; 5], (16, false, true, false), 2), [0.0, 0.0]);
    }

    #[test]
    fn keeps_the_order_of_channels() {
        let sound = read(&[0, 16, 32, 48, 64, 80], (8, false, true, false), 6);
        assert_eq!(sound.samples, [0.0, 0.125, 0.25, 0.375, 0.5, 0.625]);
        assert_eq!(sound.speakers, Speaker::of_wave(6));
    }

    #[test]
    fn converts_the_header_of_opus() {
        let dops = [0, 2, 1, 56, 0, 0, 0xbb, 0x80, 0, 0, 0];
        let head = opus_tracer::OpusHead::parse(&opus_head(&dops).unwrap()).unwrap();
        assert_eq!((head.pre_skip, head.input_sample_rate), (312, 48000));
        assert_eq!(head.mapping.channels(), 2);
    }

    #[test]
    fn completes_wavpack() {
        // A block for all channels has no size.
        let flags = (3u32 << 11).to_le_bytes();
        let data = [&[5, 0, 0, 0], &flags[..], &[1, 2, 3, 4], &[7; 6]].concat();
        let block = whole_wavpack(&data, Some([7, 4])).unwrap();
        assert_eq!(block.len(), 32 + 6);
        assert_eq!(block[4..10], [30, 0, 0, 0, 7, 4]);
        assert_eq!(block[20..24], [5, 0, 0, 0]);
        assert_eq!(block[28..], [&[1, 2, 3, 4][..], &[7; 6]].concat());
        assert_eq!(whole_wavpack(&block, None), None);
        assert_eq!(whole_wavpack(&data[..9], None), None);
    }

    #[test]
    fn puts_frames_together() {
        let frame = |samples: &[f32]| Sound {
            sample_rate: 48000,
            speakers: vec![Speaker::FrontCenter],
            samples: samples.to_vec(),
            trouble: None,
        };
        let trouble = Trouble::new(TroubleKind::Damaged, "moonlight");
        let frames = [Ok(frame(&[1.0])), Err(trouble.clone()), Ok(frame(&[0.5]))];
        let sound = Sound::join(frames).unwrap();
        assert_eq!(sound.samples, [1.0, 0.5]);
        assert_eq!(sound.trouble, Some(trouble.clone()));
        assert_eq!(Sound::join([Err(trouble.clone())]), Err(trouble));
        assert!(Sound::join([]).unwrap().is_empty());
    }
}
