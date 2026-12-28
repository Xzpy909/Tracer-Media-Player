//! Reads `WAVEFORMATEX`, in which Windows describes sound. AVI and ASF have it,
//! and so do some Matroska files.

use super::{Codec, PcmFormat};

/// The parts of it that matter here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WaveFormat<'a> {
    /// The number of the codec. If there is an extended one, it is that.
    pub tag: u16,
    pub channels: usize,
    pub sample_rate: u32,
    /// Bytes in a packet.
    pub block: usize,
    pub bits: u32,
    /// What only some codecs have.
    pub extra: &'a [u8],
}

impl WaveFormat<'_> {
    pub fn read(data: &[u8]) -> Option<WaveFormat<'_>> {
        let short = |at: usize| Some(u16::from_le_bytes(*data.get(at..)?.first_chunk()?));
        let long = |at: usize| Some(u32::from_le_bytes(*data.get(at..)?.first_chunk()?));
        let mut tag = short(0)?;
        if tag == 0xfffe {
            tag = short(24)?;
        }
        Some(WaveFormat {
            tag,
            channels: short(2)?.into(),
            sample_rate: long(4)?,
            block: short(12)?.into(),
            bits: short(14).unwrap_or(0).into(),
            extra: data.get(18..).unwrap_or_default(),
        })
    }
}

/// The codec, its name, and what its decoder needs, or `None` if the codec is not
/// known here.
pub(super) fn wave_codec(data: &[u8]) -> Option<(Codec, &'static str, Option<Vec<u8>>)> {
    let wave = WaveFormat::read(data)?;
    let pcm = |is_float| {
        Codec::Pcm(PcmFormat {
            bits: wave.bits,
            is_float,
            is_signed: wave.bits > 8,
            is_big_endian: false,
        })
    };
    let whole = || Some(data.to_vec());
    Some(match wave.tag {
        0x0001 => (pcm(false), "PCM", None),
        0x0003 => (pcm(true), "PCM", None),
        0x0006 => (Codec::ALaw, "A-law", None),
        0x0007 => (Codec::MuLaw, "µ-law", None),
        0x0002 | 0x0011 | 0x0069 => (Codec::Adpcm, "ADPCM", whole()),
        0x0050 => (Codec::Mp2, "MP2", None),
        0x0055 => (Codec::Mp3, "MP3", None),
        0x00ff => {
            let config = Some(wave.extra.to_vec()).filter(|extra| !extra.is_empty());
            (Codec::Aac, "AAC", config)
        }
        0x0160 | 0x0161 => (Codec::Wma, "WMA", whole()),
        0x0162 => (Codec::Wma, "WMA Professional", whole()),
        0x0163 => (Codec::Wma, "WMA Lossless", whole()),
        0x2000 => (Codec::Ac3, "AC-3", None),
        0x2001 => (Codec::Dts, "DTS", None),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_format_of_windows() {
        let mut data = vec![2, 0, 2, 0, 0x44, 0xac, 0, 0, 0, 0, 0, 0, 0, 4, 4, 0, 2, 0];
        data.extend([9, 9]);
        let wave = WaveFormat::read(&data).unwrap();
        assert_eq!((wave.tag, wave.channels, wave.sample_rate), (2, 2, 44100));
        assert_eq!((wave.block, wave.bits, wave.extra), (1024, 4, &[9, 9][..]));
        assert_eq!(wave_codec(&data).unwrap().0, Codec::Adpcm);
        assert_eq!(WaveFormat::read(&data[..9]), None);
        // The extended form names the codec further back.
        data[..2].copy_from_slice(&[0xfe, 0xff]);
        data.resize(24, 0);
        data.extend([7, 0]);
        assert_eq!(wave_codec(&data).unwrap().0, Codec::MuLaw);
    }
}
