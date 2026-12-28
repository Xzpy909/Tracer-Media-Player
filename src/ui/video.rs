//! Draws pictures with the graphics card.

use std::ops::Range;

use wgpu::util::DeviceExt;

use crate::media::{Color, Picture, Samples, VideoFormat};

/// The picture that is shown, and how to draw it.
pub struct VideoRenderer {
    convert: wgpu::RenderPipeline,
    scale: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    planes: Vec<wgpu::Texture>,
    rgb: Option<wgpu::TextureView>,
    size: (u32, u32),
}

/// The format of the picture after its conversion.
const RGB: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct ConvertSettings {
    rows: [[f32; 4]; 3],
    chroma: [f32; 4],
    transfer: u32,
    has_color: u32,
    unused: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ScaleSettings {
    from: [f32; 2],
    to: [f32; 2],
    rotation: [f32; 4],
}

impl VideoRenderer {
    pub fn new(device: &wgpu::Device, output: wgpu::TextureFormat) -> VideoRenderer {
        let pipeline = |name, code: &str, format| {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(name),
                source: wgpu::ShaderSource::Wgsl(code.into()),
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(name),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vertex"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fragment"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState::from(format))],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        VideoRenderer {
            convert: pipeline("convert", include_str!("convert.wgsl"), RGB),
            scale: pipeline("scale", include_str!("scale.wgsl"), output),
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            planes: Vec::new(),
            rgb: None,
            size: (0, 0),
        }
    }

    /// Forgets the picture.
    pub fn clear(&mut self) {
        self.rgb = None;
        self.planes.clear();
    }

    pub fn has_picture(&self) -> bool {
        self.rgb.is_some()
    }

    /// Takes the next picture. `color` is what the container says.
    pub fn set_picture(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        picture: &Picture,
        color: Color,
    ) {
        let largest = device.limits().max_texture_dimension_2d;
        let (width, height) = (picture.width as u32, picture.height as u32);
        if width == 0 || height == 0 || width.max(height) > largest || picture.planes.is_empty() {
            return self.clear();
        }
        self.upload(device, queue, picture);
        if self.rgb.is_none() || self.size != (width, height) {
            let usage =
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
            let texture = create_texture(device, width, height, RGB, usage);
            self.rgb = Some(texture.create_view(&Default::default()));
            self.size = (width, height);
        }
        let Some(rgb) = &self.rgb else { return };
        let settings = convert_settings(picture, color);
        let settings = uniform(device, bytemuck::bytes_of(&settings));
        let views: Vec<_> = self
            .planes
            .iter()
            .map(|p| p.create_view(&Default::default()))
            .collect();
        let view = |index: usize| {
            // Without color, any texture will do.
            wgpu::BindingResource::TextureView(views.get(index).unwrap_or(&views[0]))
        };
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.convert.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: settings.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: view(0),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: view(1),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: view(2),
                },
            ],
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: rgb,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations::default(),
            })],
            ..Default::default()
        });
        pass.set_pipeline(&self.convert);
        pass.set_bind_group(0, &group, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
        queue.submit([encoder.finish()]);
    }

    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, picture: &Picture) {
        self.planes.truncate(picture.planes.len());
        for (index, plane) in picture.planes.iter().enumerate() {
            let (width, height) = (plane.width as u32, plane.height as u32);
            let (format, bytes, size): (_, &[u8], _) = match &plane.samples {
                Samples::Bytes(samples) => (wgpu::TextureFormat::R8Uint, samples, 1),
                Samples::Words(samples) => (
                    wgpu::TextureFormat::R16Uint,
                    bytemuck::cast_slice(samples),
                    2,
                ),
            };
            let fits = |texture: &wgpu::Texture| {
                (texture.width(), texture.height(), texture.format()) == (width, height, format)
            };
            if !self.planes.get(index).is_some_and(fits) {
                let usage = wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING;
                let texture = create_texture(device, width, height, format, usage);
                self.planes.truncate(index);
                self.planes.push(texture);
            }
            let layout = wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * size),
                rows_per_image: None,
            };
            let texture = &self.planes[index];
            queue.write_texture(texture.as_image_copy(), bytes, layout, texture.size());
        }
    }

    /// Draws the picture as large as possible in the middle of the window,
    /// which has a `size` in pixels. Only what is in `columns` is drawn.
    pub fn draw(
        &self,
        device: &wgpu::Device,
        pass: &mut wgpu::RenderPass<'_>,
        size: (u32, u32),
        format: Option<&VideoFormat>,
        columns: Range<u32>,
    ) {
        let Some(rgb) = &self.rgb else { return };
        if columns.is_empty() {
            return;
        }
        let from = (self.size.0 as f32, self.size.1 as f32);
        let quarters = format.map_or(0, |format| format.rotation / 90 % 4);
        let aspect = format.map_or(1.0, |format| format.pixel_aspect);
        let shape = shape_of(from, aspect, quarters);
        let to = fit(shape, (size.0 as f32, size.1 as f32));
        let settings = ScaleSettings {
            from: from.into(),
            to: [to[2], to[3]],
            // Columns of the matrix that turns places back.
            rotation: match quarters {
                0 => [1.0, 0.0, 0.0, 1.0],
                1 => [0.0, -1.0, 1.0, 0.0],
                2 => [-1.0, 0.0, 0.0, -1.0],
                _ => [0.0, 1.0, -1.0, 0.0],
            },
        };
        let settings = uniform(device, bytemuck::bytes_of(&settings));
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.scale.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: settings.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(rgb),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        pass.set_viewport(to[0], to[1], to[2], to[3], 0.0, 1.0);
        pass.set_scissor_rect(columns.start, 0, columns.end - columns.start, size.1);
        pass.set_pipeline(&self.scale);
        pass.set_bind_group(0, &group, &[]);
        pass.draw(0..3, 0..1);
        pass.set_scissor_rect(0, 0, size.0, size.1);
        pass.set_viewport(0.0, 0.0, size.0 as f32, size.1 as f32, 0.0, 1.0);
    }
}

fn create_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

fn uniform(device: &wgpu::Device, contents: &[u8]) -> wgpu::Buffer {
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: None,
        contents,
        usage: wgpu::BufferUsages::UNIFORM,
    })
}

/// The shape in which to show a picture, with square pixels.
pub fn shape_of(size: (f32, f32), pixel_aspect: f32, quarters: u32) -> (f32, f32) {
    let (width, height) = (size.0 * pixel_aspect, size.1);
    if quarters % 2 == 1 {
        (height, width)
    } else {
        (width, height)
    }
}

/// Position and size of a shape in the middle of a window, in whole pixels.
pub fn fit(shape: (f32, f32), window: (f32, f32)) -> [f32; 4] {
    let factor = (window.0 / shape.0).min(window.1 / shape.1);
    let width = (shape.0 * factor).round().clamp(1.0, window.0.max(1.0));
    let height = (shape.1 * factor).round().clamp(1.0, window.1.max(1.0));
    [
        ((window.0 - width) / 2.0).floor(),
        ((window.1 - height) / 2.0).floor(),
        width,
        height,
    ]
}

fn convert_settings(picture: &Picture, container: Color) -> ConvertSettings {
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
    let direction = |shift: u8, is_at_edge: bool| {
        let count = f32::from(1u8 << shift);
        let offset = if is_at_edge { 0.0 } else { (1.0 - count) / 2.0 };
        (1.0 / count, offset)
    };
    let (x_factor, x_offset) = direction(picture.chroma_shift.0, picture.is_chroma_at_edge.0);
    let (y_place, y_shift) = direction(picture.chroma_shift.1, picture.is_chroma_at_edge.1);
    ConvertSettings {
        rows,
        chroma: [x_factor, y_place, x_offset, y_shift],
        transfer: match (color.transfer, color.primaries) {
            (16, _) => 1,
            (18, _) => 2,
            (_, 9) => 3,
            _ => 0,
        },
        has_color: has_color.into(),
        unused: [0; 2],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::Plane;

    fn picture(depth: u8, matrix: u8, full_range: bool) -> Picture {
        let plane = || Plane {
            width: 2,
            height: 2,
            samples: Samples::Bytes(vec![0; 4]),
        };
        Picture {
            tag: None,
            width: 2,
            height: 2,
            chroma_shift: (0, 0),
            depth: (depth, depth),
            planes: vec![plane(), plane(), plane()],
            color: Color {
                primaries: 1,
                transfer: 1,
                matrix,
                full_range: Some(full_range),
            },
            is_chroma_at_edge: (true, false),
            is_damaged: false,
        }
    }

    fn rgb(picture: &Picture, sample: [f32; 3]) -> [f32; 3] {
        let rows = convert_settings(picture, Color::UNKNOWN).rows;
        rows.map(|r| r[0] * sample[0] + r[1] * sample[1] + r[2] * sample[2] + r[3])
    }

    fn assert_close(a: [f32; 3], b: [f32; 3]) {
        let close = a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.006);
        assert!(close, "{a:?} is not {b:?}");
    }

    #[test]
    fn converts_colors() {
        // Values from ITU-T H.273 for pure red.
        assert_close(
            rgb(&picture(8, 1, false), [63.0, 102.0, 240.0]),
            [1.0, 0.0, 0.0],
        );
        assert_close(
            rgb(&picture(10, 1, false), [252.0, 408.0, 960.0]),
            [1.0, 0.0, 0.0],
        );
        assert_close(
            rgb(&picture(8, 6, true), [76.0, 85.0, 255.0]),
            [1.0, 0.0, 0.0],
        );
        for matrix in [1, 6, 8, 9] {
            assert_close(
                rgb(&picture(8, matrix, false), [235.0, 128.0, 128.0]),
                [1.0; 3],
            );
            assert_close(
                rgb(&picture(12, matrix, false), [256.0, 2048.0, 2048.0]),
                [0.0; 3],
            );
        }
        assert_close(
            rgb(&picture(8, 0, true), [0.0, 0.0, 255.0]),
            [1.0, 0.0, 0.0],
        );
    }

    #[test]
    fn fits_the_window() {
        assert_eq!(
            fit((1920.0, 1080.0), (1280.0, 720.0)),
            [0.0, 0.0, 1280.0, 720.0]
        );
        assert_eq!(
            fit((100.0, 100.0), (300.0, 200.0)),
            [50.0, 0.0, 200.0, 200.0]
        );
        assert_eq!(shape_of((1440.0, 1080.0), 4.0 / 3.0, 1), (1080.0, 1920.0));
    }
}
