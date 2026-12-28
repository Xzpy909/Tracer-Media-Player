//! How containers describe the formats of `video-tracer`.

use mp4_tracer::{Codec as Mp4Codec, FourCc, SampleDescription};
use video_tracer::Codec;

/// The codec for people to read. The four characters can tell more.
pub(super) fn older_name(codec: Codec, fourcc: Option<[u8; 4]>) -> &'static str {
    let fourcc = fourcc.unwrap_or_default().map(|c| c.to_ascii_uppercase());
    match codec {
        Codec::Mpeg2 => "MPEG-2 video",
        Codec::Mpeg4 => "MPEG-4 Part 2",
        Codec::MsMpeg4V1 => "Microsoft MPEG-4 v1",
        Codec::MsMpeg4V2 => "Microsoft MPEG-4 v2",
        Codec::MsMpeg4V3 => "Microsoft MPEG-4 v3",
        Codec::Wmv1 => "WMV1",
        Codec::Wmv2 => "WMV2",
        Codec::H263 => "H.263",
        Codec::SorensonSpark => "Sorenson Spark",
        Codec::ProRes => "ProRes",
        Codec::Vc1 if fourcc == *b"WMV3" => "WMV3",
        Codec::Vc1 => "VC-1",
        Codec::MotionJpeg => "Motion JPEG",
        Codec::Dnxhd if fourcc == *b"AVDH" => "DNxHR",
        Codec::Dnxhd => "DNxHD",
        Codec::Dv => "DV",
        Codec::Ffv1 => "FFV1",
        Codec::HuffYuv => "HuffYUV",
        Codec::UtVideo => "Ut Video",
        Codec::Cinepak => "Cinepak",
        Codec::Theora => "Theora",
        Codec::Vp3 => "VP3",
        Codec::Vp6 | Codec::Vp6Flash | Codec::Vp6FlashAlpha => "VP6",
        _ => "older video",
    }
}

/// What MKV and AVI have for a format besides its name, or in place of it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Header {
    pub fourcc: [u8; 4],
    pub size: Option<(u32, u32)>,
    /// Whether the last row of uncompressed pictures comes first.
    pub is_bottom_up: bool,
    pub bits_per_pixel: Option<u16>,
    pub config: Option<Vec<u8>>,
    /// Whether the times are in the order of the packets.
    pub has_decoding_times: bool,
}

impl Header {
    /// Reads the `CodecPrivate` of a track.
    pub fn in_matroska(id: &str, private: &[u8]) -> Option<Header> {
        match id {
            "V_MS/VFW/FOURCC" => Header::in_bitmap(private),
            // The description from a MOV file, some of them without its size.
            "V_QUICKTIME" => {
                let (first, rest) = private.split_first_chunk::<4>()?;
                let has_size = u32::from_be_bytes(*first) as usize == private.len();
                Some(Header {
                    fourcc: if has_size {
                        *rest.first_chunk()?
                    } else {
                        *first
                    },
                    size: None,
                    is_bottom_up: false,
                    bits_per_pixel: None,
                    config: None,
                    has_decoding_times: false,
                })
            }
            _ => None,
        }
    }

    /// Reads a `BITMAPINFOHEADER`, as AVI files have it.
    pub fn in_bitmap(data: &[u8]) -> Option<Header> {
        const SIZE: usize = 40;
        let number = |at: usize| Some(u32::from_le_bytes(*data.get(at..)?.first_chunk()?));
        let size = number(0)? as usize;
        // The configuration can count as a part of it. There may be a byte more
        // to make the length even.
        let end = if (SIZE + 1..data.len()).contains(&size) {
            size
        } else {
            data.len()
        };
        let config = data.get(SIZE..end)?;
        Some(Header {
            fourcc: *data[16..].first_chunk()?,
            // The height is negative if the first row is at the top.
            size: Some((number(4)?, (number(8)? as i32).unsigned_abs()))
                .filter(|&(width, height)| width > 0 && height > 0),
            is_bottom_up: number(8)? as i32 > 0,
            bits_per_pixel: Some(u16::from_le_bytes([data[14], data[15]])),
            config: Some(config.to_vec()).filter(|config| !config.is_empty()),
            has_decoding_times: true,
        })
    }
}

/// The format of a video in an MP4 or MOV file.
pub(super) fn codec_in_mp4(description: &SampleDescription) -> Option<Codec> {
    let format = description.format().0;
    match description.codec() {
        // Several formats share the name `mp4v`.
        Mp4Codec::Mpeg4Video => Some(Codec::Mpeg4),
        Mp4Codec::Mpeg1Video | Mp4Codec::Mpeg2Video => Some(Codec::Mpeg2),
        Mp4Codec::Jpeg if format == *b"mp4v" => Some(Codec::MotionJpeg),
        Mp4Codec::Jpeg | Mp4Codec::ProRes | Mp4Codec::H263 | Mp4Codec::Other => {
            Codec::from_fourcc(format)
        }
        _ => None,
    }
}

/// What the decoder needs before the first packet, which MOV files have in
/// several places.
pub(super) fn config_in_mp4(description: &SampleDescription) -> Option<Vec<u8>> {
    let extension =
        |name: &[u8; 4], start: usize| description.extension(FourCc(*name))?.get(start..);
    let config = description
        .config()
        .or_else(|| extension(b"glbl", 0))
        // Profile and level of VC-1 come first.
        .or_else(|| extension(b"dvc1", 7))
        // This is a `BITMAPINFOHEADER`.
        .or_else(|| extension(b"strf", 40));
    config.map(<[u8]>::to_vec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_avi_files_have() {
        let mut data = vec![0; 40];
        data[0] = 43;
        data[4..8].copy_from_slice(&320u32.to_le_bytes());
        data[8..12].copy_from_slice(&(-240i32).to_le_bytes());
        data[14] = 24;
        data[16..20].copy_from_slice(b"HFYU");
        data.extend([1, 2, 3, 0]);
        let read = |data: &[u8]| Header::in_matroska("V_MS/VFW/FOURCC", data);
        let mut header = Header {
            fourcc: *b"HFYU",
            size: Some((320, 240)),
            is_bottom_up: false,
            bits_per_pixel: Some(24),
            config: Some(vec![1, 2, 3]),
            has_decoding_times: true,
        };
        assert_eq!(read(&data).unwrap(), header);
        // Others count only the fixed part.
        data[0] = 40;
        header.config = Some(vec![1, 2, 3, 0]);
        assert_eq!(read(&data).unwrap(), header);
        header.config = None;
        assert_eq!(read(&data[..40]).unwrap(), header);
        assert_eq!(read(&data[..39]), None);
    }

    #[test]
    fn reads_what_mov_files_have() {
        let fourcc = |data: &[u8]| Some(Header::in_matroska("V_QUICKTIME", data)?.fourcc);
        assert_eq!(fourcc(b"\0\0\0\x0acvid\0\0"), Some(*b"cvid"));
        assert_eq!(fourcc(b"cvid\0\0"), Some(*b"cvid"));
        assert_eq!(fourcc(b"cv"), None);
    }
}
