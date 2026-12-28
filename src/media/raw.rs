//! Uncompressed video.
//!
//! There is nothing to decode, so this needs no tracer. It only finds out how the
//! file stores the samples, and sorts them into planes.

use std::collections::VecDeque;

use super::older::Header;
use super::video::Adapter;
use super::{
    Color, Picture, Plane, SampleFormat, Samples, Stream, Trouble, TroubleKind, VideoFormat,
};

/// The codec for people to read.
pub(super) const UNCOMPRESSED: &str = "uncompressed video";

/// Why pictures cannot be shown that are stored in some other way.
pub(super) fn unknown_pixels(fourcc: Option<[u8; 4]>) -> String {
    match fourcc {
        Some(fourcc) => {
            let name = fourcc.escape_ascii();
            format!("the player does not know how the pixels of {name} are stored")
        }
        None => "the file does not tell how the pixels are stored".into(),
    }
}

/// How uncompressed pictures are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawFormat {
    layout: Layout,
    /// Whether the last row comes first.
    is_bottom_up: bool,
    /// As in [`Picture::is_chroma_at_edge`].
    is_chroma_at_edge: (bool, bool),
}

/// Pictures come out as Y, Cb and Cr, or as green, blue and red. Where there are
/// three of something here, it is in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// Each kind of samples on its own.
    Planar {
        /// How many planes there are. One of them can be for transparency.
        stored: u8,
        order: [u8; 3],
        shift: (u8, u8),
        sample: Sample,
        is_rgb: bool,
    },
    /// Luma on its own, and then pairs of color samples.
    Pairs {
        /// Which one of a pair is Cb, and which one is Cr.
        order: [u8; 2],
        shift: (u8, u8),
        sample: Sample,
    },
    /// All samples of a pixel together, or of two that share their color.
    Packed {
        /// Where the first sample is, and how far it is to the next one.
        parts: [(u8, u8); 3],
        shift: u8,
        sample: Sample,
        is_rgb: bool,
    },
    /// Each pixel is a number of `bytes` bytes, which are cut into bits.
    Bits {
        bytes: u8,
        is_big_endian: bool,
        /// How many bits are below, and how many bits there are.
        parts: [(u8, u8); 3],
        is_rgb: bool,
    },
    /// 4:2:2 with 10 bits, where 16 bytes have 6 pixels.
    V210,
    /// Numbers of colors with so many bits. The stream has the colors.
    Palette(u8),
    /// RGB in a MOV file, where only the size of a picture tells how many bits a
    /// pixel has.
    MovRgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sample {
    /// Bits that count. With more than 8, a sample takes two bytes.
    bits: u8,
    is_big_endian: bool,
    /// Bits below those that count.
    unused: u8,
}

impl Sample {
    const BYTE: Sample = Sample::low(8, false);

    const fn low(bits: u8, is_big_endian: bool) -> Sample {
        Sample {
            bits,
            is_big_endian,
            unused: 0,
        }
    }

    /// The bits that count are the upper ones of 16.
    const fn high(bits: u8) -> Sample {
        Sample {
            bits,
            is_big_endian: false,
            unused: 16 - bits,
        }
    }

    fn bytes(self) -> usize {
        if self.bits > 8 { 2 } else { 1 }
    }
}

impl Layout {
    const fn yuv(shift: (u8, u8)) -> Layout {
        Layout::planar(3, shift, Sample::BYTE)
    }

    const fn planar(stored: u8, shift: (u8, u8), sample: Sample) -> Layout {
        Layout::Planar {
            stored,
            order: [0, 1, 2],
            shift,
            sample,
            is_rgb: false,
        }
    }

    /// The same with Cr before Cb.
    fn swapped(self) -> Layout {
        match self {
            Layout::Planar {
                stored,
                shift,
                sample,
                is_rgb,
                ..
            } => Layout::Planar {
                stored,
                order: [0, 2, 1],
                shift,
                sample,
                is_rgb,
            },
            other => other,
        }
    }

    /// Two pixels in four samples.
    const fn halved(luma: u8, cb: u8, cr: u8, sample: Sample) -> Layout {
        Layout::Packed {
            parts: [(luma, 2), (cb, 4), (cr, 4)],
            shift: 1,
            sample,
            is_rgb: false,
        }
    }

    const fn packed(places: [u8; 3], step: u8, sample: Sample, is_rgb: bool) -> Layout {
        let [first, second, third] = places;
        Layout::Packed {
            parts: [(first, step), (second, step), (third, step)],
            shift: 0,
            sample,
            is_rgb,
        }
    }

    /// Red, green and blue at the places of these letters.
    fn rgb(letters: &[u8], sample: Sample) -> Option<Layout> {
        let place = |letter: u8| Some(letters.iter().position(|&one| one == letter)? as u8);
        let places = [place(b'G')?, place(b'B')?, place(b'R')?];
        Some(Layout::packed(places, letters.len() as u8, sample, true))
    }

    /// Red, green and blue in the bits of a number, from the top.
    fn rgb_bits(bytes: u8, is_big_endian: bool, sizes: [u8; 3], is_bgr: bool) -> Layout {
        let [first, second, third] = sizes;
        let (top, middle, low) = ((second + third, first), (third, second), (0, third));
        Layout::Bits {
            bytes,
            is_big_endian,
            parts: if is_bgr {
                [middle, top, low]
            } else {
                [middle, low, top]
            },
            is_rgb: true,
        }
    }

    /// Red, green and blue where these bits are set.
    fn from_masks(bytes: u8, masks: [u32; 3]) -> Option<Layout> {
        let part = |mask: u32| {
            let (below, bits) = (mask.trailing_zeros(), mask.count_ones());
            let is_whole = bits > 0 && u64::from(mask >> below) == (1 << bits) - 1;
            (is_whole && bits <= 16).then_some((below as u8, bits as u8))
        };
        let [red, green, blue] = masks.map(part);
        let parts = [green?, blue?, red?];
        if bytes == 4
            && parts
                .iter()
                .all(|&(below, bits)| (below % 8, bits) == (0, 8))
        {
            let places = parts.map(|(below, _)| below / 8);
            return Some(Layout::packed(places, 4, Sample::BYTE, true));
        }
        Some(Layout::Bits {
            bytes,
            is_big_endian: false,
            parts,
            is_rgb: true,
        })
    }

    /// The formats that files name with four characters.
    fn from_fourcc(fourcc: [u8; 4]) -> Option<Layout> {
        const WORD: Sample = Sample::low(16, false);
        const BIG_WORD: Sample = Sample::low(16, true);
        let from_words = |is_big_endian, parts, is_rgb| Layout::Bits {
            bytes: 4,
            is_big_endian,
            parts,
            is_rgb,
        };
        Some(match &fourcc {
            b"I420" | b"IYUV" | b"i420" | b"yv12" => Layout::yuv((1, 1)),
            b"YV12" => Layout::yuv((1, 1)).swapped(),
            b"422P" | b"I422" | b"Y42B" => Layout::yuv((1, 0)),
            b"YV16" => Layout::yuv((1, 0)).swapped(),
            b"444P" | b"I444" => Layout::yuv((0, 0)),
            b"YV24" => Layout::yuv((0, 0)).swapped(),
            b"440P" | b"I440" => Layout::yuv((0, 1)),
            b"411P" | b"I411" | b"Y41B" => Layout::yuv((2, 0)),
            b"410P" | b"I410" | b"YUV9" => Layout::yuv((2, 2)),
            b"YVU9" => Layout::yuv((2, 2)).swapped(),
            b"Y800" | b"Y8  " | b"GREY" => Layout::planar(1, (0, 0), Sample::BYTE),
            b"b16g" => Layout::planar(1, (0, 0), BIG_WORD),
            b"NV12" | b"NV21" => Layout::Pairs {
                order: if fourcc[3] == b'2' { [0, 1] } else { [1, 0] },
                shift: (1, 1),
                sample: Sample::BYTE,
            },
            b"NV16" | b"NV24" => Layout::Pairs {
                order: [0, 1],
                shift: (u8::from(fourcc[2] == b'1'), 0),
                sample: Sample::BYTE,
            },
            [
                b'P',
                kind @ (b'0' | b'2' | b'4'),
                b'1',
                bits @ (b'0' | b'2' | b'6'),
            ] => Layout::Pairs {
                order: [0, 1],
                shift: match kind {
                    b'0' => (1, 1),
                    b'2' => (1, 0),
                    _ => (0, 0),
                },
                sample: Sample::high(10 + bits - b'0'),
            },
            b"YUY2" | b"YUYV" | b"yuyv" | b"yuvs" | b"YUNV" | b"V422" => {
                Layout::halved(0, 1, 3, Sample::BYTE)
            }
            b"YVYU" => Layout::halved(0, 3, 1, Sample::BYTE),
            b"UYVY" | b"uyvy" | b"2vuy" | b"2Vuy" | b"HDYC" | b"UYNV" | b"Y422" => {
                Layout::halved(1, 0, 2, Sample::BYTE)
            }
            b"VYUY" => Layout::halved(1, 2, 0, Sample::BYTE),
            [b'Y', b'2', b'1', bits @ (b'0' | b'2' | b'6')] => {
                Layout::halved(0, 1, 3, Sample::high(10 + bits - b'0'))
            }
            b"v216" => Layout::halved(1, 0, 2, WORD),
            b"v210" => Layout::V210,
            b"v308" => Layout::packed([1, 2, 0], 3, Sample::BYTE, false),
            b"v408" => Layout::packed([1, 0, 2], 4, Sample::BYTE, false),
            b"AYUV" => Layout::packed([2, 1, 0], 4, Sample::BYTE, false),
            b"v410" => from_words(false, [(12, 10), (2, 10), (22, 10)], false),
            b"Y410" => from_words(false, [(10, 10), (0, 10), (20, 10)], false),
            b"r210" => from_words(true, [(10, 10), (0, 10), (20, 10)], true),
            b"R10k" => from_words(true, [(12, 10), (2, 10), (22, 10)], true),
            b"raw " => Layout::MovRgb,
            b"24BG" => Layout::rgb(b"BGR", Sample::BYTE)?,
            b"RGB3" | b"RGB2" => Layout::rgb(b"RGB", Sample::BYTE)?,
            b"b48r" => Layout::rgb(b"RGB", BIG_WORD)?,
            b"b64a" => Layout::rgb(b"ARGB", BIG_WORD)?,
            b"L555" | b"B555" => Layout::rgb_bits(2, fourcc[0] == b'B', [5, 5, 5], false),
            b"L565" | b"B565" => Layout::rgb_bits(2, fourcc[0] == b'B', [5, 6, 5], false),
            [b'R' | b'B', b'G', b'B' | b'R', b'A'] | [b'A', b'R' | b'B', b'G', b'B' | b'R'] => {
                Layout::rgb(&fourcc, Sample::BYTE)?
            }
            // One byte of each pixel is not used.
            [b'R' | b'B', b'G', b'B' | b'R', 0] | [0, b'R' | b'B', b'G', b'B' | b'R'] => {
                Layout::rgb(&fourcc, Sample::BYTE)?
            }
            _ => {
                let mut reversed = fourcc;
                reversed.reverse();
                return Layout::from_nut(fourcc, false)
                    .or_else(|| Layout::from_nut(reversed, true));
            }
        })
    }

    /// The names with numbers in them that NUT has, and FFmpeg elsewhere too. For
    /// samples that start with their most significant byte, they are reversed.
    fn from_nut(fourcc: [u8; 4], is_big_endian: bool) -> Option<Layout> {
        let word = Sample::low(16, is_big_endian);
        Some(match fourcc {
            [b'Y', b'1', 0, bits @ 8..=16] => {
                Layout::planar(1, (0, 0), Sample::low(bits, is_big_endian))
            }
            [
                b'Y',
                planes @ (b'3' | b'4'),
                shift @ (0 | 1 | 10 | 11),
                bits @ 8..=16,
            ] => {
                let sample = Sample::low(bits, is_big_endian);
                Layout::planar(planes - b'0', (shift / 10, shift % 10), sample)
            }
            [b'G', planes @ (b'3' | b'4'), 0, bits @ 8..=16] => Layout::Planar {
                stored: planes - b'0',
                order: [0, 1, 2],
                shift: (0, 0),
                sample: Sample::low(bits, is_big_endian),
                is_rgb: true,
            },
            [first @ (b'R' | b'B'), b'G', b'R' | b'B', bits] => {
                let is_bgr = first == b'B';
                match bits {
                    8 if is_bgr => Layout::rgb_bits(1, false, [2, 3, 3], true),
                    8 => Layout::rgb_bits(1, false, [3, 3, 2], false),
                    12 => Layout::rgb_bits(2, is_big_endian, [4, 4, 4], is_bgr),
                    15 => Layout::rgb_bits(2, is_big_endian, [5, 5, 5], is_bgr),
                    16 => Layout::rgb_bits(2, is_big_endian, [5, 6, 5], is_bgr),
                    24 if !is_big_endian => Layout::rgb(&fourcc[..3], Sample::BYTE)?,
                    48 if is_big_endian => {
                        // Here only the number is at the other end.
                        let [first, second, third, _] = fourcc;
                        Layout::rgb(&[third, second, first], word)?
                    }
                    48 => Layout::rgb(&fourcc[..3], word)?,
                    _ => return None,
                }
            }
            [b'A', b'B', b'R', 64] if is_big_endian => Layout::rgb(b"RGBA", word)?,
            [b'A', b'R', b'B', 64] if is_big_endian => Layout::rgb(b"BGRA", word)?,
            [b'R', b'B', b'A', 64] => Layout::rgb(b"RGBA", word)?,
            [b'B', b'R', b'A', 64] => Layout::rgb(b"BGRA", word)?,
            _ => return None,
        })
    }
}

impl RawFormat {
    fn new(layout: Layout) -> RawFormat {
        RawFormat {
            layout,
            is_bottom_up: false,
            is_chroma_at_edge: (true, false),
        }
    }

    pub(super) fn from_fourcc(fourcc: [u8; 4]) -> Option<RawFormat> {
        Layout::from_fourcc(fourcc).map(RawFormat::new)
    }

    /// The format in a `BITMAPINFOHEADER`, which AVI files have.
    pub(super) fn from_bitmap(header: &Header) -> Option<RawFormat> {
        const FULL: [u32; 3] = [0xff_0000, 0xff00, 0xff];
        let bits = header.bits_per_pixel?;
        let layout = match (&header.fourcc, bits) {
            ([0, 0, 0, 0] | b"DIB " | b"RGB ", _) => match bits {
                1 | 4 | 8 => Layout::Palette(bits as u8),
                16 => Layout::rgb_bits(2, false, [5, 5, 5], false),
                24 => Layout::rgb(b"BGR", Sample::BYTE)?,
                32 => Layout::from_masks(4, FULL)?,
                _ => return None,
            },
            ([3, 0, 0, 0], 16 | 32) => {
                let masks = header.config.as_deref()?.as_chunks::<4>().0;
                let masks: [u8; 12] = masks.get(..3)?.concat().try_into().ok()?;
                let mask = |at: usize| {
                    let bytes = [masks[at], masks[at + 1], masks[at + 2], masks[at + 3]];
                    u32::from_le_bytes(bytes)
                };
                Layout::from_masks((bits / 8) as u8, [mask(0), mask(4), mask(8)])?
            }
            // For all others, the first row is always at the top.
            (&fourcc, _) => return RawFormat::from_fourcc(fourcc),
        };
        Some(RawFormat {
            is_bottom_up: header.is_bottom_up,
            ..RawFormat::new(layout)
        })
    }

    /// The format of RGB in an MXF file, which has a letter for each part of a pixel
    /// and the number of its bits.
    pub(super) fn from_mxf(parts: &[u8]) -> Option<RawFormat> {
        let (pairs, _) = parts.as_chunks::<2>();
        let used = pairs.iter().take_while(|pair| pair[0] != 0);
        let letters: Option<Vec<u8>> = used
            .map(|&[letter, bits]| (bits == 8).then_some(letter))
            .collect();
        let layout = Layout::rgb(&letters?, Sample::BYTE)?;
        Some(RawFormat::new(layout))
    }

    /// Adds what the first line of a Y4M file says, and gives the range of the
    /// samples if it is there.
    pub(super) fn add_y4m(&mut self, line: &[u8]) -> Option<bool> {
        let line = String::from_utf8_lossy(line);
        let mut full_range = None;
        for word in line.split_ascii_whitespace() {
            match word {
                "C420" | "C420jpeg" => self.is_chroma_at_edge = (false, false),
                "C420paldv" => self.is_chroma_at_edge = (true, true),
                "XCOLORRANGE=FULL" => full_range = Some(true),
                "XCOLORRANGE=LIMITED" => full_range = Some(false),
                _ => {}
            }
        }
        full_range
    }

    /// How the samples of the pictures come out, if that is known before the first
    /// one.
    pub(super) fn samples(&self) -> Option<SampleFormat> {
        let (bits, chroma_shift) = match self.layout {
            Layout::Planar {
                stored,
                shift,
                sample,
                ..
            } => (sample.bits, (stored >= 3).then_some(shift)),
            Layout::Pairs { shift, sample, .. } => (sample.bits, Some(shift)),
            Layout::Packed { shift, sample, .. } => (sample.bits, Some((shift, 0))),
            Layout::Bits { parts, .. } => (depth_of(&parts), Some((0, 0))),
            Layout::V210 => (10, Some((1, 0))),
            Layout::Palette(_) => (8, Some((0, 0))),
            Layout::MovRgb => return None,
        };
        Some(SampleFormat {
            depth: (bits, bits),
            chroma_shift,
        })
    }
}

/// The depth that fits the largest part of a pixel.
fn depth_of(parts: &[(u8, u8); 3]) -> u8 {
    parts.iter().fold(8, |most, &(_, bits)| most.max(bits))
}

/// The samples of a picture, sorted into planes.
struct Sorted {
    planes: Vec<Plane>,
    bits: u8,
    chroma_shift: (u8, u8),
    is_rgb: bool,
}

/// Sorts the samples of packets.
pub(super) struct Raw {
    format: RawFormat,
    width: usize,
    height: usize,
    /// Green, blue and red.
    palette: Vec<[u8; 3]>,
    ready: VecDeque<Picture>,
}

impl Raw {
    pub fn new(format: RawFormat, stream: &Stream) -> Result<Raw, Trouble> {
        let size =
            |video: &VideoFormat| (video.coding.width as usize, video.coding.height as usize);
        let (width, height) = stream.video.as_ref().map_or((0, 0), size);
        if width == 0 || height == 0 {
            let what = "the file does not tell the size of the pictures";
            return Err(Trouble::new(TroubleKind::Damaged, what));
        }
        let mut palette = Vec::new();
        if let Layout::Palette(bits) = format.layout {
            let (colors, _) = stream.config.as_deref().unwrap_or_default().as_chunks();
            palette = colors.iter().map(|&[b, g, r, _]| [g, b, r]).collect();
            if palette.is_empty() {
                let most = (1u32 << bits) - 1;
                palette = (0..=most).map(|n| [(n * 255 / most) as u8; 3]).collect();
            }
            palette.resize(1 << bits, [0; 3]);
        }
        Ok(Raw {
            format,
            width,
            height,
            palette,
            ready: VecDeque::new(),
        })
    }

    /// The rows of pictures that are stored in one piece.
    fn rows<'a>(&self, data: &'a [u8], least: usize) -> Result<Rows<'a>, Trouble> {
        // Rows can be longer than needed, to end at a round number.
        const MOST_PADDING: usize = 64;
        let whole = data.len() / self.height;
        let is_padded = data.len().is_multiple_of(self.height)
            && (least..least + MOST_PADDING).contains(&whole);
        let stride = if is_padded { whole } else { least };
        self.part(data, 0, stride, least, self.height)
    }

    /// `height` rows from some place on.
    fn part<'a>(
        &self,
        data: &'a [u8],
        start: usize,
        stride: usize,
        length: usize,
        height: usize,
    ) -> Result<Rows<'a>, Trouble> {
        let part = data.get(start..start + stride * height);
        Ok(Rows {
            data: part.ok_or_else(cut_off)?,
            stride,
            length,
            is_bottom_up: self.format.is_bottom_up,
        })
    }

    /// Where each plane starts and how far its rows are apart, for planes with these
    /// numbers of bytes in a row, and of rows.
    fn places(&self, data: &[u8], planes: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let sum = |strides: &[usize]| -> usize {
            let rows = planes.iter().map(|&(_, height)| height);
            strides.iter().zip(rows).map(|(a, b)| a * b).sum()
        };
        let tight: Vec<usize> = planes.iter().map(|&(length, _)| length).collect();
        let mut strides = tight.clone();
        if sum(&tight) < data.len() {
            // Some programs let each row start at a round number.
            let rounded = [2, 4, 8, 16, 32, 64].into_iter().flat_map(|step: usize| {
                let each = tight.iter().map(|length| length.next_multiple_of(step));
                let luma = tight[0].next_multiple_of(step);
                let with_luma = tight.iter().map(|&length| {
                    let factor = (tight[0] as f64 / length as f64).round().max(1.0);
                    (luma as f64 / factor).ceil() as usize
                });
                [each.collect::<Vec<_>>(), with_luma.collect()]
            });
            let fits = |strides: &Vec<usize>| {
                let is_long = strides.iter().zip(&tight).all(|(a, b)| a >= b);
                is_long && sum(strides) == data.len()
            };
            strides = rounded.into_iter().find(fits).unwrap_or(tight);
        }
        let mut start = 0;
        let places = strides.iter().zip(planes).map(|(&stride, &(_, height))| {
            let place = (start, stride);
            start += stride * height;
            place
        });
        places.collect()
    }

    fn convert(&self, data: &[u8]) -> Result<Sorted, Trouble> {
        let (width, height) = (self.width, self.height);
        let halved =
            |shift: (u8, u8)| (width.div_ceil(1 << shift.0), height.div_ceil(1 << shift.1));
        let (planes, bits, chroma_shift, is_rgb) = match self.format.layout {
            Layout::Planar {
                stored,
                order,
                shift,
                sample,
                is_rgb,
            } => {
                let size = |index: u8| match index {
                    1 | 2 => halved(shift),
                    _ => (width, height),
                };
                let sizes: Vec<_> = (0..stored)
                    .map(size)
                    .map(|(width, height)| (width * sample.bytes(), height))
                    .collect();
                let places = self.places(data, &sizes);
                let used = if stored < 3 { 1 } else { 3 };
                let planes = order[..used].iter().map(|&index| {
                    let (start, stride) = places[usize::from(index)];
                    let (length, height) = sizes[usize::from(index)];
                    let rows = self.part(data, start, stride, length, height)?;
                    Ok(rows.gather(size(index).0, (0, 1), sample))
                });
                (
                    planes.collect::<Result<_, _>>()?,
                    sample.bits,
                    shift,
                    is_rgb,
                )
            }
            Layout::Pairs {
                order,
                shift,
                sample,
            } => {
                let (chroma_width, chroma_height) = halved(shift);
                let sizes = [
                    (width * sample.bytes(), height),
                    (2 * chroma_width * sample.bytes(), chroma_height),
                ];
                let places = self.places(data, &sizes);
                let luma = self.part(data, places[0].0, places[0].1, sizes[0].0, height)?;
                let color = (places[1].0, places[1].1, sizes[1].0);
                let color = self.part(data, color.0, color.1, color.2, chroma_height)?;
                let mut planes = vec![luma.gather(width, (0, 1), sample)];
                planes.extend(order.map(|place| color.gather(chroma_width, (place, 2), sample)));
                (planes, sample.bits, shift, false)
            }
            Layout::Packed {
                parts,
                shift,
                sample,
                is_rgb,
            } => {
                let (chroma_width, _) = halved((shift, 0));
                let length = chroma_width * usize::from(parts[1].1) * sample.bytes();
                let rows = self.rows(data, length)?;
                let widths = [width, chroma_width, chroma_width];
                let planes = parts.into_iter().zip(widths);
                let planes = planes.map(|(part, width)| rows.gather(width, part, sample));
                (planes.collect(), sample.bits, (shift, 0), is_rgb)
            }
            Layout::Bits {
                bytes,
                is_big_endian,
                parts,
                is_rgb,
            } => {
                let rows = self.rows(data, width * usize::from(bytes))?;
                let depth = depth_of(&parts);
                let planes = parts.map(|part| rows.cut(width, bytes, is_big_endian, part, depth));
                (planes.into(), depth, (0, 0), is_rgb)
            }
            Layout::V210 => {
                let rows = self.rows(data, width.div_ceil(48) * 128)?;
                (rows.v210(width), 10, (1, 0), false)
            }
            Layout::Palette(bits) => {
                let rows = self.rows(data, (width * usize::from(bits)).div_ceil(8))?;
                let planes = [0, 1, 2].map(|part| {
                    let colors: Vec<u8> = self.palette.iter().map(|color| color[part]).collect();
                    rows.look_up(width, bits, &colors)
                });
                (planes.into(), 8, (0, 0), true)
            }
            Layout::MovRgb => {
                let layout = match data.len() / height / width {
                    2 => Layout::rgb_bits(2, true, [5, 5, 5], false),
                    3 => Layout::packed([1, 2, 0], 3, Sample::BYTE, true),
                    4 => Layout::packed([2, 3, 1], 4, Sample::BYTE, true),
                    0 => return Err(cut_off()),
                    _ => {
                        let what = "a MOV file with gray pixels or a palette";
                        return Err(Trouble::new(TroubleKind::Unsupported, what));
                    }
                };
                let format = RawFormat {
                    layout,
                    ..self.format
                };
                let raw = Raw {
                    format,
                    palette: Vec::new(),
                    ready: VecDeque::new(),
                    ..*self
                };
                return raw.convert(data);
            }
        };
        Ok(Sorted {
            planes,
            bits,
            chroma_shift,
            is_rgb,
        })
    }
}

fn cut_off() -> Trouble {
    Trouble::new(TroubleKind::Damaged, "a picture is cut off")
}

/// The rows of a plane, as they are in the file.
struct Rows<'a> {
    data: &'a [u8],
    stride: usize,
    /// How many bytes of each row count.
    length: usize,
    is_bottom_up: bool,
}

impl<'a> Rows<'a> {
    fn iter(&self) -> impl Iterator<Item = &'a [u8]> {
        let (data, stride, length) = (self.data, self.stride, self.length);
        let height = data.len() / stride;
        let is_bottom_up = self.is_bottom_up;
        (0..height).map(move |row| {
            let row = if is_bottom_up { height - 1 - row } else { row };
            &data[row * stride..][..length]
        })
    }

    fn plane<T>(&self, width: usize, samples: Vec<T>, wrap: fn(Vec<T>) -> Samples) -> Plane {
        Plane {
            width,
            height: self.data.len() / self.stride,
            samples: wrap(samples),
        }
    }

    /// Takes the sample at `part.0`, and then one after each `part.1` samples.
    fn gather(&self, width: usize, part: (u8, u8), sample: Sample) -> Plane {
        let (start, step) = (usize::from(part.0), usize::from(part.1));
        let size = width * (self.data.len() / self.stride);
        if sample.bytes() == 1 {
            let mut samples = Vec::with_capacity(size);
            for row in self.iter() {
                match step {
                    1 => samples.extend_from_slice(&row[..width]),
                    // With a fixed step, the compiler makes this much faster.
                    2 => samples.extend(each::<2>(row, start).take(width)),
                    3 => samples.extend(each::<3>(row, start).take(width)),
                    4 => samples.extend(each::<4>(row, start).take(width)),
                    _ => samples.extend(row.iter().skip(start).step_by(step).take(width)),
                }
            }
            return self.plane(width, samples, Samples::Bytes);
        }
        let mut samples = Vec::with_capacity(size);
        for row in self.iter() {
            let (pairs, _) = row.as_chunks::<2>();
            let pairs = pairs[start.min(pairs.len())..].iter().step_by(step);
            let pairs = pairs.take(width);
            if sample.is_big_endian {
                samples.extend(pairs.map(|&pair| u16::from_be_bytes(pair) >> sample.unused));
            } else if step == 1 && sample.unused == 0 {
                let (pairs, _) = row[..2 * width].as_chunks::<2>();
                samples.extend(pairs.iter().map(|&pair| u16::from_le_bytes(pair)));
            } else {
                samples.extend(pairs.map(|&pair| u16::from_le_bytes(pair) >> sample.unused));
            }
        }
        self.plane(width, samples, Samples::Words)
    }

    /// Cuts bits out of each pixel, and stretches them to the depth.
    fn cut(
        &self,
        width: usize,
        bytes: u8,
        is_big_endian: bool,
        (below, bits): (u8, u8),
        depth: u8,
    ) -> Plane {
        let (most, new_most) = ((1u32 << bits) - 1, (1u32 << depth) - 1);
        let stretched: Vec<u16> = (0..=most)
            .map(|value| ((value * new_most + most / 2) / most) as u16)
            .collect();
        let size = width * (self.data.len() / self.stride);
        let mut samples: Vec<u16> = Vec::with_capacity(size);
        for row in self.iter() {
            let pixels = row.chunks_exact(bytes.into()).take(width);
            samples.extend(pixels.map(|pixel| {
                let add = |sum: u32, &byte: &u8| sum << 8 | u32::from(byte);
                let pixel = if is_big_endian {
                    pixel.iter().fold(0, add)
                } else {
                    pixel.iter().rev().fold(0, add)
                };
                stretched[(pixel >> below & most) as usize]
            }));
        }
        if depth > 8 {
            return self.plane(width, samples, Samples::Words);
        }
        let samples = samples.into_iter().map(|sample| sample as u8).collect();
        self.plane(width, samples, Samples::Bytes)
    }

    fn v210(&self, width: usize) -> Vec<Plane> {
        let chroma_width = width.div_ceil(2);
        let height = self.data.len() / self.stride;
        let mut planes =
            [width, chroma_width, chroma_width].map(|w| Vec::with_capacity(w * height));
        for (row, index) in self.iter().zip(1..) {
            for block in row.as_chunks::<16>().0 {
                let part = |word: usize, below: u32| {
                    let word = 4 * word;
                    let bytes = [
                        block[word],
                        block[word + 1],
                        block[word + 2],
                        block[word + 3],
                    ];
                    (u32::from_le_bytes(bytes) >> below & 0x3ff) as u16
                };
                planes[0].extend([
                    part(0, 10),
                    part(1, 0),
                    part(1, 20),
                    part(2, 10),
                    part(3, 0),
                    part(3, 20),
                ]);
                planes[1].extend([part(0, 0), part(1, 10), part(2, 20)]);
                planes[2].extend([part(0, 20), part(2, 0), part(3, 10)]);
            }
            // The last blocks can have more than the row needs.
            planes[0].truncate(width * index);
            planes[1].truncate(chroma_width * index);
            planes[2].truncate(chroma_width * index);
        }
        let widths = [width, chroma_width, chroma_width];
        let planes = planes.into_iter().zip(widths);
        planes
            .map(|(samples, width)| self.plane(width, samples, Samples::Words))
            .collect()
    }

    /// Turns numbers of `bits` bits into what they stand for.
    fn look_up(&self, width: usize, bits: u8, colors: &[u8]) -> Plane {
        let count = usize::from(8 / bits);
        let mut samples = Vec::with_capacity(width * (self.data.len() / self.stride));
        for row in self.iter() {
            samples.extend((0..width).map(|x| {
                let below = (count - 1 - x % count) * usize::from(bits);
                let number = usize::from(row[x / count]) >> below & (colors.len() - 1);
                colors[number]
            }));
        }
        self.plane(width, samples, Samples::Bytes)
    }
}

fn each<const STEP: usize>(row: &[u8], start: usize) -> impl Iterator<Item = u8> {
    row.as_chunks::<STEP>()
        .0
        .iter()
        .map(move |group| group[start % STEP])
}

impl Adapter for Raw {
    fn decode(&mut self, data: &[u8], tag: i64) -> Result<(), Trouble> {
        let Sorted {
            planes,
            bits,
            chroma_shift,
            is_rgb,
        } = self.convert(data)?;
        self.ready.push_back(Picture {
            tag: Some(tag),
            width: self.width,
            height: self.height,
            chroma_shift,
            depth: (bits, bits),
            planes,
            color: if is_rgb {
                Color {
                    matrix: 0,
                    full_range: Some(true),
                    ..Color::UNKNOWN
                }
            } else {
                Color::UNKNOWN
            },
            is_chroma_at_edge: self.format.is_chroma_at_edge,
            is_damaged: false,
        });
        Ok(())
    }

    fn next(&mut self) -> Result<Option<Picture>, Trouble> {
        Ok(self.ready.pop_front())
    }

    fn flush(&mut self) {}

    fn reset(&mut self) {
        self.ready.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sorts a picture and gives its planes.
    fn planes(format: RawFormat, size: (usize, usize), data: &[u8]) -> Vec<Vec<u16>> {
        let raw = Raw {
            format,
            width: size.0,
            height: size.1,
            palette: vec![[1, 2, 3], [4, 5, 6]],
            ready: VecDeque::new(),
        };
        let sorted = raw.convert(data).unwrap();
        let samples = sorted.planes.into_iter().map(|plane| match plane.samples {
            Samples::Bytes(samples) => samples.into_iter().map(u16::from).collect(),
            Samples::Words(samples) => samples,
        });
        samples.collect()
    }

    fn named(fourcc: &[u8; 4], size: (usize, usize), data: &[u8]) -> Vec<Vec<u16>> {
        planes(RawFormat::from_fourcc(*fourcc).unwrap(), size, data)
    }

    fn bitmap(fourcc: [u8; 4], bits: u16, config: Option<Vec<u8>>) -> RawFormat {
        let header = Header {
            fourcc,
            size: None,
            is_bottom_up: true,
            bits_per_pixel: Some(bits),
            config,
            has_decoding_times: true,
        };
        RawFormat::from_bitmap(&header).unwrap()
    }

    #[test]
    fn sorts_samples() {
        // An odd width and height, for which the color planes are rounded up.
        let data: Vec<u8> = (0..17).collect();
        let sorted = named(b"YV12", (3, 3), &data);
        assert_eq!(sorted[1..], [[13, 14, 15, 16], [9, 10, 11, 12]]);
        let sorted = named(b"NV21", (3, 3), &data);
        assert_eq!(sorted[1..], [[10, 12, 14, 16], [9, 11, 13, 15]]);
        assert_eq!(
            named(b"UYVY", (3, 1), &data[..8]),
            [&[1, 3, 5][..], &[0, 4], &[2, 6]]
        );
        assert_eq!(named(b"BGRA", (1, 1), &data[..4]), [[1], [0], [2]]);
        assert_eq!(named(b"Y1\0\x0a", (1, 1), &[1, 2]), [[0x201]]);
        assert_eq!(named(b"\x0a\x001Y", (1, 1), &[1, 2]), [[0x102]]);
        assert_eq!(
            named(b"P010", (1, 1), &[0x40, 0, 0x80, 0, 0, 1]),
            [[1], [2], [4]]
        );
    }

    #[test]
    fn cuts_bits() {
        let pixel = (1023u32 << 20 | 512 << 10 | 1).to_be_bytes();
        assert_eq!(named(b"r210", (1, 1), &pixel), [[512], [1], [1023]]);
        // Six pixels, of which five are used.
        let words = [
            1 | 2 << 10 | 3 << 20,
            4 | 5 << 10 | 6 << 20,
            7 | 8 << 10 | 9 << 20,
            10,
        ];
        let mut data: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        data.resize(128, 0);
        assert_eq!(
            named(b"v210", (5, 1), &data),
            [&[2, 4, 6, 8, 10][..], &[1, 5, 9], &[3, 7, 0]]
        );
    }

    #[test]
    fn reads_bitmaps() {
        // The last row comes first, and each has a length that can be divided by 4.
        let data = [1, 2, 3, 0, 4, 5, 6, 0];
        let format = bitmap([0; 4], 24, None);
        assert_eq!(planes(format, (1, 2), &data), [[5, 2], [4, 1], [6, 3]]);
        let format = bitmap([0; 4], 1, None);
        assert_eq!(planes(format, (3, 1), &[0x40, 0, 0, 0])[0], [1, 4, 1]);
        let masks = [0xf800u32, 0x07e0, 0x001f].map(u32::to_le_bytes).concat();
        let format = bitmap([3, 0, 0, 0], 16, Some(masks));
        assert_eq!(planes(format, (1, 1), &[0xe0, 0xff]), [[255], [0], [255]]);
        // The first row is at the top for everything but RGB.
        assert!(!bitmap(*b"UYVY", 16, None).is_bottom_up);
    }

    #[test]
    fn finds_where_rows_start() {
        let format = RawFormat::from_fourcc(*b"I420").unwrap();
        let raw = Raw {
            format,
            width: 6,
            height: 2,
            palette: Vec::new(),
            ready: VecDeque::new(),
        };
        let planes = [(6, 2), (3, 1), (3, 1)];
        let places = |length| raw.places(&vec![0; length], &planes);
        assert_eq!(places(18), [(0, 6), (12, 3), (15, 3)]);
        assert_eq!(places(24), [(0, 8), (16, 4), (20, 4)]);
        // Something else comes after the picture.
        assert_eq!(places(19), [(0, 6), (12, 3), (15, 3)]);
        assert_eq!(raw.convert(&[0; 17]).err(), Some(cut_off()));
    }

    #[test]
    fn reads_the_first_line_of_y4m() {
        let mut format = RawFormat::from_fourcc(*b"I420").unwrap();
        let range = format.add_y4m(b"YUV4MPEG2 W4 H4 C420jpeg XCOLORRANGE=FULL");
        assert_eq!(
            (range, format.is_chroma_at_edge),
            (Some(true), (false, false))
        );
        let mut format = RawFormat::from_fourcc(*b"Y3\x0b\x0a").unwrap();
        assert_eq!(format.add_y4m(b"YUV4MPEG2 W4 H4 C420p10"), None);
        assert_eq!(format.is_chroma_at_edge, (true, false));
        assert_eq!(
            format.samples().unwrap(),
            SampleFormat {
                depth: (10, 10),
                chroma_shift: Some((1, 1)),
            }
        );
    }

    #[test]
    fn knows_what_it_does_not_know() {
        for name in [*b"rle ", *b"Y2\0\x08", *b"SNOW", [0; 4]] {
            assert_eq!(RawFormat::from_fourcc(name), None, "{name:?}");
        }
        assert_eq!(RawFormat::from_mxf(b"R\x0aG\x0aB\x0a"), None);
        assert!(RawFormat::from_mxf(b"A\x08B\x08G\x08R\x08\0\0").is_some());
        assert_eq!(
            unknown_pixels(Some(*b"Y2\0\x08")),
            "the player does not know how the pixels of Y2\\x00\\x08 are stored"
        );
    }
}
