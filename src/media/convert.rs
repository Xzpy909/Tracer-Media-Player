//! From the samples of a picture to colors for the screen.

use super::{Color, Picture, Plane, Samples, VideoFormat};

/// How brightness is coded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Light {
    Usual,
    Pq,
    Hlg,
    /// As usual, with the colors of BT.2020.
    UsualBt2020,
}

/// How to turn samples into RGB.
#[derive(Debug, Clone, PartialEq)]
pub struct ToRgb {
    /// Each row gives a color from Y, Cb, Cr and 1.
    pub rows: [[f32; 4]; 3],
    pub light: Light,
    pub has_color: bool,
}

impl ToRgb {
    /// `container` is what the container says about the colors.
    pub fn new(picture: &Picture, container: Color) -> ToRgb {
        let color = picture
            .color
            .or(container)
            .guess(picture.width, picture.height);
        let is_full = color.full_range == Some(true);
        // Turns sample values into 0 to 1 for luma, and -0.5 to 0.5 for color.
        let luma = |black: f32, steps: f32| {
            let unit = f32::from(1u16 << (picture.depth.0 - 8));
            let most = (1u32 << picture.depth.0) as f32 - 1.0;
            if is_full {
                (1.0 / most, 0.0)
            } else {
                (1.0 / (steps * unit), -black / steps)
            }
        };
        let (y_factor, y_offset) = luma(16.0, 219.0);
        let unit = f32::from(1u16 << (picture.depth.1 - 8));
        let c_factor = if is_full {
            1.0 / ((1u32 << picture.depth.1) as f32 - 1.0)
        } else {
            1.0 / (224.0 * unit)
        };
        let c_offset = -128.0 * unit * c_factor;

        let has_color = picture.planes.len() >= 3;
        let weights = match color.matrix {
            1 => (0.2126, 0.0722),
            4 => (0.30, 0.11),
            7 => (0.212, 0.087),
            9 | 10 => (0.2627, 0.0593),
            _ => (0.299, 0.114),
        };
        let rows = match color.matrix {
            // The planes are green, blue and red.
            0 if has_color => {
                let row = |plane: usize| {
                    let mut row = [0.0, 0.0, 0.0, y_offset];
                    row[plane] = y_factor;
                    row
                };
                [row(2), row(0), row(1)]
            }
            matrix => {
                let row = |cb: f32, cr: f32| {
                    let (cb, cr) = if has_color { (cb, cr) } else { (0.0, 0.0) };
                    [
                        y_factor,
                        cb * c_factor,
                        cr * c_factor,
                        y_offset + (cb + cr) * c_offset,
                    ]
                };
                if matrix == 8 {
                    // YCgCo.
                    [row(-1.0, 1.0), row(1.0, 0.0), row(-1.0, -1.0)]
                } else {
                    let (red, blue): (f32, f32) = weights;
                    let green = 1.0 - red - blue;
                    [
                        row(0.0, 2.0 * (1.0 - red)),
                        row(
                            -2.0 * (1.0 - blue) * blue / green,
                            -2.0 * (1.0 - red) * red / green,
                        ),
                        row(2.0 * (1.0 - blue), 0.0),
                    ]
                }
            }
        };
        ToRgb {
            rows,
            light: match (color.transfer, color.primaries) {
                (16, _) => Light::Pq,
                (18, _) => Light::Hlg,
                (_, 9) => Light::UsualBt2020,
                _ => Light::Usual,
            },
            has_color,
        }
    }

    /// The color for Y, Cb and Cr, for an ordinary screen. This does the same
    /// as `src/ui/convert.wgsl`.
    fn convert(&self, sample: [f32; 3]) -> [u8; 3] {
        let [y, cb, cr] = sample;
        let rgb = self
            .rows
            .map(|row| row[0] * y + row[1] * cb + row[2] * cr + row[3]);
        let light = match self.light {
            Light::Usual => return rgb.map(to_byte),
            Light::Pq => tone_down(rgb.map(from_pq)),
            Light::Hlg => tone_down(from_hlg(rgb.map(|part| part.max(0.0)))),
            Light::UsualBt2020 => rgb.map(|part| part.max(0.0).powf(2.4)),
        };
        let [r, g, b] = light;
        [
            1.6605 * r - 0.5876 * g - 0.0728 * b,
            -0.1246 * r + 1.1329 * g - 0.0083 * b,
            -0.0182 * r - 0.1006 * g + 1.1187 * b,
        ]
        .map(|part| to_byte(part.clamp(0.0, 1.0).powf(1.0 / 2.4)))
    }
}

fn to_byte(part: f32) -> u8 {
    (part * 255.0).round() as u8
}

fn from_pq(coded: f32) -> f32 {
    let power = coded.clamp(0.0, 1.0).powf(1.0 / 78.84375);
    let light = (power - 0.8359375).max(0.0) / (18.851_563 - 18.6875 * power);
    light.powf(1.0 / 0.159_301_76) * (10000.0 / 203.0)
}

fn from_hlg(coded: [f32; 3]) -> [f32; 3] {
    let scene = coded.map(|part| {
        if part > 0.5 {
            (((part - 0.559_910_7) / 0.178_832_77).exp() + 0.284_668_92) / 12.0
        } else {
            part * part / 3.0
        }
    });
    let brightness = scene[0] * 0.2627 + scene[1] * 0.678 + scene[2] * 0.0593;
    scene.map(|part| part * brightness.max(1e-6).powf(0.2) * (1000.0 / 203.0))
}

fn tone_down(light: [f32; 3]) -> [f32; 3] {
    const KNEE: f32 = 0.6;
    const PEAK: f32 = 1000.0 / 203.0;
    let brightest = light.into_iter().fold(0.0, f32::max);
    if brightest <= KNEE {
        return light;
    }
    let above = (brightest.min(PEAK) - KNEE) / (1.0 - KNEE);
    let most = (PEAK - KNEE) / (1.0 - KNEE);
    let squeezed = above * (1.0 + above / (most * most)) / (1.0 + above);
    light.map(|part| part * ((KNEE + squeezed * (1.0 - KNEE)) / brightest))
}

/// A small version of a picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmallPicture {
    pub width: usize,
    pub height: usize,
    /// Three bytes for each pixel, without gaps.
    pub rgb: Vec<u8>,
}

/// Makes a picture small enough for a box, turned the way it is shown and with
/// square pixels. It never gets larger.
pub fn shrink(picture: &Picture, format: &VideoFormat, most: (usize, usize)) -> SmallPicture {
    let quarters = format.rotation / 90 % 4;
    let is_on_side = quarters % 2 == 1;
    let wide = (picture.width as f32 * format.pixel_aspect).max(1.0);
    let high = picture.height as f32;
    let (across, down) = if is_on_side { (most.1, most.0) } else { most };
    let factor = (across as f32 / wide).min(down as f32 / high).min(1.0);
    let width = ((wide * factor).round() as usize).max(1);
    let height = ((high * factor).round() as usize).max(1);

    let to_rgb = ToRgb::new(picture, format.color);
    let used = if to_rgb.has_color { 3 } else { 1 };
    let planes: Vec<Vec<f32>> = picture
        .planes
        .iter()
        .take(used)
        .map(|plane| average(plane, width, height))
        .collect();
    let sample = |plane: usize, at: usize| planes.get(plane).map_or(0.0, |plane| plane[at]);
    let color_at = |x: usize, y: usize| {
        let at = y * width + x;
        to_rgb.convert([sample(0, at), sample(1, at), sample(2, at)])
    };
    let (turned_width, turned_height) = if is_on_side {
        (height, width)
    } else {
        (width, height)
    };
    let mut rgb = Vec::with_capacity(width * height * 3);
    for y in 0..turned_height {
        for x in 0..turned_width {
            // Clockwise, so this looks for the place it comes from.
            rgb.extend(match quarters {
                0 => color_at(x, y),
                1 => color_at(y, height - 1 - x),
                2 => color_at(width - 1 - x, height - 1 - y),
                _ => color_at(width - 1 - y, x),
            });
        }
    }
    SmallPicture {
        width: turned_width,
        height: turned_height,
        rgb,
    }
}

/// Scales a plane. Each new sample is the average of those in its place.
fn average(plane: &Plane, width: usize, height: usize) -> Vec<f32> {
    match &plane.samples {
        Samples::Bytes(samples) => average_of(samples, plane, width, height),
        Samples::Words(samples) => average_of(samples, plane, width, height),
    }
}

fn average_of<T: Copy + Into<u32>>(
    samples: &[T],
    plane: &Plane,
    width: usize,
    height: usize,
) -> Vec<f32> {
    // At least one sample, also if there are fewer than wanted.
    let part = |index: usize, count: usize, of: usize| {
        let start = index * of / count;
        start..((index + 1) * of / count).max(start + 1)
    };
    let columns: Vec<_> = (0..width).map(|x| part(x, width, plane.width)).collect();
    let mut result = Vec::with_capacity(width * height);
    let mut sums = vec![0u32; width];
    for y in 0..height {
        let rows = part(y, height, plane.height);
        sums.fill(0);
        for row in rows.clone() {
            let row = &samples[row * plane.width..][..plane.width];
            for (sum, columns) in sums.iter_mut().zip(&columns) {
                let samples = row[columns.clone()].iter();
                *sum += samples.map(|&sample| sample.into()).sum::<u32>();
            }
        }
        let sums = sums.iter().zip(&columns);
        result.extend(sums.map(|(&sum, columns)| sum as f32 / (rows.len() * columns.len()) as f32));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::Coding;

    fn format(rotation: u32, pixel_aspect: f32) -> VideoFormat {
        VideoFormat {
            width: 8,
            height: 4,
            pixel_aspect,
            rotation,
            frame_duration: None,
            color: Color::UNKNOWN,
            coding: Coding {
                width: 8,
                height: 4,
                fourcc: None,
                bits_per_pixel: None,
                has_decoding_times: false,
            },
        }
    }

    /// Black, with white in the first quarter.
    fn picture() -> Picture {
        let luma = (0..32).map(|at| if at % 8 < 4 && at < 16 { 235 } else { 16 });
        let color = || Plane {
            width: 4,
            height: 2,
            samples: Samples::Words(vec![128; 8]),
        };
        Picture {
            tag: None,
            width: 8,
            height: 4,
            chroma_shift: (1, 1),
            depth: (8, 8),
            planes: vec![
                Plane {
                    width: 8,
                    height: 4,
                    samples: Samples::Bytes(luma.collect()),
                },
                color(),
                color(),
            ],
            color: Color::UNKNOWN,
            is_chroma_at_edge: (true, false),
            is_damaged: false,
        }
    }

    #[test]
    fn shrinks_and_turns() {
        let white = |rotation| {
            let small = shrink(&picture(), &format(rotation, 1.0), (2, 2));
            let white = small.rgb.chunks(3).position(|pixel| pixel == [255; 3]);
            let black = small.rgb.chunks(3).filter(|pixel| *pixel == [0; 3]);
            (small.width, small.height, white.is_some(), black.count())
        };
        // Only half of the first row of the result is white.
        assert_eq!(white(0), (2, 1, false, 1));
        let place = |rotation| {
            let small = shrink(&picture(), &format(rotation, 1.0), (4, 4));
            let white = small.rgb.chunks(3).position(|pixel| pixel == [255; 3]);
            (small.width, small.height, white)
        };
        assert_eq!(place(0), (4, 2, Some(0)));
        assert_eq!(place(90), (2, 4, Some(1)));
        assert_eq!(place(180), (4, 2, Some(6)));
        assert_eq!(place(270), (2, 4, Some(4)));
    }

    #[test]
    fn keeps_the_shape() {
        let size = |aspect, most| {
            let small = shrink(&picture(), &format(0, aspect), most);
            assert_eq!(small.rgb.len(), small.width * small.height * 3);
            (small.width, small.height)
        };
        assert_eq!(size(1.0, (100, 100)), (8, 4));
        assert_eq!(size(2.0, (8, 100)), (8, 2));
        assert_eq!(size(1.0, (100, 2)), (4, 2));
    }

    #[test]
    fn keeps_white_and_black_of_hdr() {
        for light in [Light::Pq, Light::Hlg, Light::UsualBt2020] {
            let to_rgb = ToRgb {
                rows: [[1.0, 0.0, 0.0, 0.0]; 3],
                light,
                has_color: false,
            };
            assert_eq!(to_rgb.convert([0.0; 3]), [0; 3], "{light:?}");
            let [r, g, b] = to_rgb.convert([1.0, 0.0, 0.0]);
            assert!(r.min(g).min(b) >= 254, "{light:?} gives {r}, {g}, {b}");
        }
    }
}
