use std::collections::HashMap;
use std::mem::size_of;

use bytemuck::{Pod, Zeroable};

use crate::layout::Rect;
use crate::render::scene::ImageLayer;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Globals {
    screen: [f32; 2],
    _padding: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ImageVertex {
    pos: [f32; 2],
    uv: [f32; 2],
}

struct CachedTexture {
    revision: u64,
    width: u32,
    height: u32,
    bind_group: wgpu::BindGroup,
    last_used: u64,
}

struct DrawCommand {
    id: u64,
    vertex_offset: u32,
    clip: Rect,
}

const MAX_CACHED_TEXTURES: usize = 16;

/// GPU textured-quad pipeline used by Agent IDE image previews (PNG, BMP, ICO,
/// GIF, TGA, PPM, QOI, JPEG, SVG). Caches uploaded RGBA8 textures by `(id, revision)`
/// so panning and zooming never re-upload pixel data.
pub struct ImageRenderer {
    pipeline: wgpu::RenderPipeline,
    globals_bind_group: wgpu::BindGroup,
    uniform: wgpu::Buffer,
    texture_bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    cache: HashMap<u64, CachedTexture>,
    vertices: Vec<ImageVertex>,
    vertex_buffer: wgpu::Buffer,
    capacity: usize,
    draws: Vec<DrawCommand>,
    frame_counter: u64,
}

impl ImageRenderer {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        screen: [f32; 2],
    ) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("image shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("images.wgsl").into()),
        });

        let globals = Globals {
            screen,
            _padding: [0.0; 2],
        };
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("image globals"),
            size: size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&uniform, 0, bytemuck::bytes_of(&globals));

        let globals_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("image globals layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let globals_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("image globals bind group"),
            layout: &globals_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            }],
        });

        let texture_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("image texture layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("image sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("image pipeline layout"),
            bind_group_layouts: &[Some(&globals_layout), Some(&texture_bind_group_layout)],
            immediate_size: 0,
        });

        let attributes = wgpu::vertex_attr_array![
            0 => Float32x2,
            1 => Float32x2,
        ];
        let vertex_layout = wgpu::VertexBufferLayout {
            array_stride: size_of::<ImageVertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &attributes,
        };

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("image pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(vertex_layout)],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let capacity = 24;
        let vertex_buffer = create_vertex_buffer(device, capacity);

        Self {
            pipeline,
            globals_bind_group,
            uniform,
            texture_bind_group_layout,
            sampler,
            cache: HashMap::new(),
            vertices: Vec::with_capacity(capacity),
            vertex_buffer,
            capacity,
            draws: Vec::new(),
            frame_counter: 0,
        }
    }

    pub fn set_screen(&self, queue: &wgpu::Queue, width: f32, height: f32) {
        let globals = Globals {
            screen: [width, height],
            _padding: [0.0; 2],
        };
        queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&globals));
    }

    pub fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, images: &[ImageLayer]) {
        self.frame_counter = self.frame_counter.wrapping_add(1);
        self.vertices.clear();
        self.draws.clear();

        if images.is_empty() {
            if !self.cache.is_empty() && self.frame_counter.is_multiple_of(120) {
                let cutoff = self.frame_counter.saturating_sub(240);
                self.cache.retain(|_, tex| tex.last_used >= cutoff);
            }
            return;
        }

        for img in images {
            if img.width == 0
                || img.height == 0
                || img.dst.width <= 0.0
                || img.dst.height <= 0.0
                || img.rgba.len() != (img.width as usize) * (img.height as usize) * 4
            {
                continue;
            }

            let needs_upload = match self.cache.get(&img.id) {
                Some(entry) => {
                    entry.revision != img.revision
                        || entry.width != img.width
                        || entry.height != img.height
                }
                None => true,
            };
            if needs_upload {
                let size = wgpu::Extent3d {
                    width: img.width,
                    height: img.height,
                    depth_or_array_layers: 1,
                };
                let texture = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("ide image texture"),
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8UnormSrgb,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &img.rgba,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(img.width * 4),
                        rows_per_image: Some(img.height),
                    },
                    size,
                );
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("ide image bind group"),
                    layout: &self.texture_bind_group_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&self.sampler),
                        },
                    ],
                });
                self.cache.insert(
                    img.id,
                    CachedTexture {
                        revision: img.revision,
                        width: img.width,
                        height: img.height,
                        bind_group,
                        last_used: self.frame_counter,
                    },
                );
            } else if let Some(entry) = self.cache.get_mut(&img.id) {
                entry.last_used = self.frame_counter;
            }

            let vertex_offset = self.vertices.len() as u32;
            let x0 = img.dst.x;
            let y0 = img.dst.y;
            let x1 = img.dst.right();
            let y1 = img.dst.bottom();
            let [u0, v0, u1, v1] = img.uv;
            self.vertices.extend_from_slice(&[
                ImageVertex {
                    pos: [x0, y0],
                    uv: [u0, v0],
                },
                ImageVertex {
                    pos: [x1, y0],
                    uv: [u1, v0],
                },
                ImageVertex {
                    pos: [x0, y1],
                    uv: [u0, v1],
                },
                ImageVertex {
                    pos: [x1, y0],
                    uv: [u1, v0],
                },
                ImageVertex {
                    pos: [x1, y1],
                    uv: [u1, v1],
                },
                ImageVertex {
                    pos: [x0, y1],
                    uv: [u0, v1],
                },
            ]);
            self.draws.push(DrawCommand {
                id: img.id,
                vertex_offset,
                clip: img.clip,
            });
        }

        if self.cache.len() > MAX_CACHED_TEXTURES {
            let mut order: Vec<(u64, u64)> = self
                .cache
                .iter()
                .map(|(&id, tex)| (id, tex.last_used))
                .collect();
            order.sort_by_key(|&(_, last)| last);
            for (id, _) in order
                .into_iter()
                .take(self.cache.len() - MAX_CACHED_TEXTURES)
            {
                self.cache.remove(&id);
            }
        }

        if self.vertices.len() > self.capacity {
            self.capacity = self.vertices.len().next_power_of_two();
            self.vertex_buffer = create_vertex_buffer(device, self.capacity);
        }
        if !self.vertices.is_empty() {
            queue.write_buffer(&self.vertex_buffer, 0, bytemuck::cast_slice(&self.vertices));
        }
    }

    pub fn render(&self, pass: &mut wgpu::RenderPass<'_>, surface_w: u32, surface_h: u32) {
        if self.draws.is_empty() || surface_w == 0 || surface_h == 0 {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.globals_bind_group, &[]);
        pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));

        for draw in &self.draws {
            let Some(tex) = self.cache.get(&draw.id) else {
                continue;
            };
            let cx = draw.clip.x.max(0.0).floor() as u32;
            let cy = draw.clip.y.max(0.0).floor() as u32;
            let cr = draw.clip.right().ceil().max(0.0) as u32;
            let cb = draw.clip.bottom().ceil().max(0.0) as u32;
            let sx = cx.min(surface_w);
            let sy = cy.min(surface_h);
            let sw = cr.min(surface_w).saturating_sub(sx);
            let sh = cb.min(surface_h).saturating_sub(sy);
            if sw == 0 || sh == 0 {
                continue;
            }
            pass.set_scissor_rect(sx, sy, sw, sh);
            pass.set_bind_group(1, &tex.bind_group, &[]);
            pass.draw(draw.vertex_offset..(draw.vertex_offset + 6), 0..1);
        }
        pass.set_scissor_rect(0, 0, surface_w, surface_h);
    }

    pub fn clear_cache(&mut self) {
        self.cache.clear();
    }
}

fn create_vertex_buffer(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("image vertices"),
        size: (capacity * size_of::<ImageVertex>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}
