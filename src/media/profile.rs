//! Reads from the decoder configuration which variant of a codec it is.

use super::av2::chroma_shift;
use super::{Codec, Stream};

/// Profile and level for people to read, such as `High, level 4.1`.
pub fn profile(stream: &Stream) -> Option<String> {
    let config = stream.config.as_deref()?;
    match stream.codec {
        Codec::H264 => h264(config),
        Codec::Hevc => hevc(config),
        Codec::Av1 => av1(config),
        Codec::Av2 => av2(config),
        Codec::Aac => aac(config),
        _ => None,
    }
}

/// How the samples of a picture are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleFormat {
    /// Bits for each sample, of luma and of color.
    pub depth: (u8, u8),
    /// How much smaller the color planes are in each direction, as powers of
    /// two, or `None` without color.
    pub chroma_shift: Option<(u8, u8)>,
}

/// What the file says about the samples. Not every codec writes that down.
pub fn sample_format(stream: &Stream) -> Option<SampleFormat> {
    if let Codec::Raw(format) = stream.codec {
        return format.samples();
    }
    let config = stream.config.as_deref()?;
    match stream.codec {
        Codec::Hevc => hevc_samples(config),
        Codec::Av1 => av1_samples(config),
        Codec::Av2 => av2_samples(config),
        _ => None,
    }
}

fn hevc_samples(config: &[u8]) -> Option<SampleFormat> {
    let chroma_shift = match config.get(16)? & 3 {
        0 => None,
        1 => Some((1, 1)),
        2 => Some((1, 0)),
        _ => Some((0, 0)),
    };
    let depth = |index: usize| Some(8 + (config.get(index)? & 7));
    Some(SampleFormat {
        depth: (depth(17)?, depth(18)?),
        chroma_shift,
    })
}

fn av1_samples(config: &[u8]) -> Option<SampleFormat> {
    let flags = *config.get(2)?;
    let depth = match (flags & 0x40 != 0, flags & 0x20 != 0) {
        (false, _) => 8,
        (true, false) => 10,
        (true, true) => 12,
    };
    let shift = (flags >> 3 & 1, flags >> 2 & 1);
    Some(SampleFormat {
        depth: (depth, depth),
        chroma_shift: (flags & 0x10 == 0).then_some(shift),
    })
}

fn av2_samples(config: &[u8]) -> Option<SampleFormat> {
    let info = av2_tracer::read_info(config).ok()?;
    Some(SampleFormat {
        depth: (info.bit_depth, info.bit_depth),
        chroma_shift: chroma_shift(info.layout),
    })
}

/// `avcC`, with the names of H.264, annex A.
fn h264(config: &[u8]) -> Option<String> {
    let &[_, profile, constraints, level, ..] = config else {
        return None;
    };
    let is_intra = constraints & 0x10 != 0;
    let name = match profile {
        66 if constraints & 0x40 != 0 => "Constrained Baseline",
        66 => "Baseline",
        77 => "Main",
        88 => "Extended",
        100 => "High",
        110 if is_intra => "High 10 Intra",
        110 => "High 10",
        122 if is_intra => "High 4:2:2 Intra",
        122 => "High 4:2:2",
        244 if is_intra => "High 4:4:4 Intra",
        244 => "High 4:4:4 Predictive",
        44 => "CAVLC 4:4:4 Intra",
        other => return Some(format!("profile {other}")),
    };
    Some(format!("{name}, level {}.{}", level / 10, level % 10))
}

/// `hvcC`, with the names of H.265, annex A.
fn hevc(config: &[u8]) -> Option<String> {
    let (profile, level) = (config.get(1)? & 31, *config.get(12)?);
    let name = match profile {
        1 => "Main".into(),
        2 => "Main 10".into(),
        3 => "Main Still Picture".into(),
        4 => "range extensions".into(),
        5 => "High Throughput".into(),
        9 => "screen content coding".into(),
        other => format!("profile {other}"),
    };
    let tier = if config[1] & 32 != 0 {
        ", High tier"
    } else {
        ""
    };
    Some(format!(
        "{name}{tier}, level {}.{}",
        level / 30,
        level % 30 / 3
    ))
}

/// `av1C`, with the names of the AV1 specification, annex A.
fn av1(config: &[u8]) -> Option<String> {
    let codes = *config.get(1)?;
    let level = codes & 31;
    let name = ["Main", "High", "Professional"].get(usize::from(codes >> 5))?;
    Some(format!("{name}, level {}.{}", 2 + level / 4, level % 4))
}

/// The sequence header, with the names of the AV2 specification, annex A.
fn av2(config: &[u8]) -> Option<String> {
    let info = av2_tracer::read_info(config).ok()?;
    let name = match info.profile {
        0 => "Main 4:2:0 10 IP0".into(),
        1 => "Main 4:2:0 10 IP1".into(),
        2 => "Main 4:2:0 10 IP2".into(),
        3 => "Main 4:2:2 10 IP1".into(),
        4 => "Main 4:4:4 10 IP1".into(),
        other => format!("profile {other}"),
    };
    let tier = if info.high_tier { ", High tier" } else { "" };
    // The first levels only have two steps each.
    let (level, step) = match info.level {
        level @ 0..6 => (2 + level / 2, level % 2),
        level @ 6..22 => (5 + (level - 6) / 4, (level - 6) % 4),
        _ => return Some(format!("{name}{tier}, no level")),
    };
    Some(format!("{name}{tier}, level {level}.{step}"))
}

/// `AudioSpecificConfig` of MPEG-4, section 1.6.
fn aac(config: &[u8]) -> Option<String> {
    let first = u16::from_be_bytes([*config.first()?, *config.get(1)?]);
    let kind = match first >> 11 {
        31 => 32 + (first >> 5 & 63),
        kind => kind,
    };
    Some(match kind {
        1 => "Main".into(),
        2 => "LC".into(),
        5 => "HE-AAC".into(),
        29 => "HE-AAC v2".into(),
        23 => "LD".into(),
        39 => "ELD".into(),
        42 => "USAC".into(),
        other => format!("object type {other}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_profiles() {
        let h264 = |bytes: &[u8]| h264(bytes).unwrap();
        assert_eq!(
            h264(&[1, 244, 0, 41, 0]),
            "High 4:4:4 Predictive, level 4.1"
        );
        assert_eq!(
            h264(&[1, 66, 0xc0, 30, 0]),
            "Constrained Baseline, level 3.0"
        );
        let mut config = [0; 13];
        (config[1], config[12]) = (2, 153);
        assert_eq!(hevc(&config).unwrap(), "Main 10, level 5.1");
        assert_eq!(av1(&[0x81, 0x08]).unwrap(), "Main, level 4.0");
        assert_eq!(aac(&[0x12, 0x10]).unwrap(), "LC");
        assert_eq!(super::h264(&[1]), None);
    }

    #[test]
    fn reads_how_samples_are_stored() {
        let mut config = [0; 19];
        (config[16], config[17], config[18]) = (0xfd, 0xfa, 0xfa);
        let ten_bits = SampleFormat {
            depth: (10, 10),
            chroma_shift: Some((1, 1)),
        };
        assert_eq!(hevc_samples(&config), Some(ten_bits));
        assert_eq!(hevc_samples(&config[..17]), None);
        assert_eq!(av1_samples(&[0x81, 0x08, 0x4c]), Some(ten_bits));
        let grey = SampleFormat {
            depth: (8, 8),
            chroma_shift: None,
        };
        assert_eq!(av1_samples(&[0x81, 0x08, 0x1c]), Some(grey));
    }
}
