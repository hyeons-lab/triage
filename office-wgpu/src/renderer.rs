#![forbid(unsafe_code)]

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

use crate::camera::OrbitCamera;
use crate::mesh::{OfficeMeshData, Vertex, build_office_mesh};
use crate::scene::{OfficeWorld, SkyPhase};

pub const MAX_OFFSCREEN_EDGE: u32 = 1280;
const MSAA_SAMPLE_COUNT: u32 = 4;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct Uniforms {
    view_proj: [[f32; 4]; 4],
    camera_pos: [f32; 4],
    ambient_color: [f32; 4],
    key_dir_and_intensity: [f32; 4],
    lounge_light_pos: [f32; 4],
    time_and_flags: [f32; 4],
}

pub(crate) struct PassTargets<'a> {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) color_view: &'a wgpu::TextureView,
    pub(crate) resolve_view: Option<&'a wgpu::TextureView>,
    pub(crate) depth_view: &'a wgpu::TextureView,
}

pub(crate) struct SceneDrawResources {
    pipeline: wgpu::RenderPipeline,
    uniform_buffer: wgpu::Buffer,
    uniform_bind_group: wgpu::BindGroup,
    vertex_buffer: wgpu::Buffer,
    vertex_capacity: usize,
    index_buffer: wgpu::Buffer,
    index_capacity: usize,
    mesh_scratch: OfficeMeshData,
}

impl SceneDrawResources {
    pub(crate) fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        sample_count: u32,
    ) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("office_wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/office.wgsl").into()),
        });

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("office_uniforms"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("office_uniform_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("office_uniform_bg"),
            layout: &bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("office_pipeline_layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("office_pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Vertex>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            offset: 0,
                            shader_location: 0,
                            format: wgpu::VertexFormat::Float32x3,
                        },
                        wgpu::VertexAttribute {
                            offset: 12,
                            shader_location: 1,
                            format: wgpu::VertexFormat::Float32x3,
                        },
                        wgpu::VertexAttribute {
                            offset: 24,
                            shader_location: 2,
                            format: wgpu::VertexFormat::Float32x4,
                        },
                        wgpu::VertexAttribute {
                            offset: 40,
                            shader_location: 3,
                            format: wgpu::VertexFormat::Float32,
                        },
                    ],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: Some(wgpu::Face::Back),
                polygon_mode: wgpu::PolygonMode::Fill,
                unclipped_depth: false,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: sample_count,
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            multiview_mask: None,
            cache: None,
        });

        let initial_v_cap = 16_384;
        let initial_i_cap = 32_768;
        let vertex_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("office_vb"),
            contents: &vec![0u8; initial_v_cap * std::mem::size_of::<Vertex>()],
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        });
        let index_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("office_ib"),
            contents: &vec![0u8; initial_i_cap * std::mem::size_of::<u32>()],
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
        });

        Self {
            pipeline,
            uniform_buffer,
            uniform_bind_group,
            vertex_buffer,
            vertex_capacity: initial_v_cap,
            index_buffer,
            index_capacity: initial_i_cap,
            mesh_scratch: OfficeMeshData::default(),
        }
    }

    pub(crate) fn encode_pass(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        world: &OfficeWorld,
        camera: &OrbitCamera,
        targets: &PassTargets<'_>,
    ) {
        build_office_mesh(world, &mut self.mesh_scratch);
        let vert_count = self.mesh_scratch.vertices.len();
        let idx_count = self.mesh_scratch.indices.len();

        if vert_count > self.vertex_capacity {
            let next_cap = vert_count.next_power_of_two();
            self.vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("office_vb_resized"),
                size: (next_cap * std::mem::size_of::<Vertex>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.vertex_capacity = next_cap;
        }
        if idx_count > self.index_capacity {
            let next_cap = idx_count.next_power_of_two();
            self.index_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("office_ib_resized"),
                size: (next_cap * std::mem::size_of::<u32>()) as u64,
                usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.index_capacity = next_cap;
        }

        if vert_count > 0 {
            queue.write_buffer(
                &self.vertex_buffer,
                0,
                bytemuck::cast_slice(&self.mesh_scratch.vertices),
            );
        }
        if idx_count > 0 {
            queue.write_buffer(
                &self.index_buffer,
                0,
                bytemuck::cast_slice(&self.mesh_scratch.indices),
            );
        }

        let aspect = targets.width as f32 / targets.height.max(1) as f32;
        let vp = camera.view_proj(aspect);
        let eye = camera.eye_position();
        let (ambient_rgb, key_dir, key_intensity, sun_tint, clear_rgb) = match world.sky_phase {
            SkyPhase::Dawn => (
                [0.64, 0.50, 0.56, 0.56],
                [-0.35, 0.82, 0.55],
                0.85,
                [0.98, 0.78, 0.74],
                (0.13, 0.12, 0.15),
            ),
            SkyPhase::Day => (
                [0.70, 0.76, 0.82, 0.62],
                [-0.30, 0.88, 0.52],
                1.05,
                [1.0, 0.95, 0.86],
                (0.13, 0.14, 0.15),
            ),
            SkyPhase::Sunset => (
                [0.82, 0.55, 0.44, 0.54],
                [-0.42, 0.72, 0.58],
                0.95,
                [1.0, 0.68, 0.46],
                (0.15, 0.11, 0.12),
            ),
            SkyPhase::Night => (
                [0.32, 0.40, 0.56, 0.46],
                [-0.25, 0.85, 0.50],
                0.42,
                [0.58, 0.70, 0.94],
                (0.07, 0.09, 0.12),
            ),
        };
        let light_scale = if world.lights_on { 1.0 } else { 0.42 };
        let ambient_scaled = [
            ambient_rgb[0],
            ambient_rgb[1],
            ambient_rgb[2],
            ambient_rgb[3] * if world.lights_on { 1.0 } else { 0.65 },
        ];
        let lounge_intensity = if !world.lights_on {
            if world.waiting_approvals > 0 {
                0.55
            } else {
                0.12
            }
        } else if world.waiting_approvals > 0 {
            1.95
        } else {
            0.85
        };
        let uniforms = Uniforms {
            view_proj: vp.to_cols_array_2d(),
            camera_pos: [eye.x, eye.y, eye.z, 1.0],
            ambient_color: ambient_scaled,
            key_dir_and_intensity: [
                key_dir[0],
                key_dir[1],
                key_dir[2],
                key_intensity * light_scale,
            ],
            lounge_light_pos: [-4.4, 2.5, 2.0, lounge_intensity],
            time_and_flags: [world.elapsed, sun_tint[0], sun_tint[1], sun_tint[2]],
        };
        queue.write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(&uniforms));

        let color_store = if targets.resolve_view.is_some() {
            wgpu::StoreOp::Discard
        } else {
            wgpu::StoreOp::Store
        };

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("office_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: targets.color_view,
                depth_slice: None,
                resolve_target: targets.resolve_view,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: clear_rgb.0,
                        g: clear_rgb.1,
                        b: clear_rgb.2,
                        a: 1.0,
                    }),
                    store: color_store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: targets.depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.uniform_bind_group, &[]);
        if idx_count > 0 {
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            pass.set_index_buffer(self.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..idx_count as u32, 0, 0..1);
        }
    }
}

struct RenderTargets {
    width: u32,
    height: u32,
    padded_bytes_per_row: u32,
    _msaa_texture: wgpu::Texture,
    msaa_view: wgpu::TextureView,
    resolve_texture: wgpu::Texture,
    resolve_view: wgpu::TextureView,
    _depth_texture: wgpu::Texture,
    depth_view: wgpu::TextureView,
    staging_buffer: wgpu::Buffer,
}

pub struct OffscreenWgpuRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    draw: SceneDrawResources,
    targets: RenderTargets,
}

impl OffscreenWgpuRenderer {
    pub fn new(width: u32, height: u32) -> Result<Self, String> {
        let (safe_w, safe_h) = clamp_dimensions(width, height);
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .map_err(|e| format!("failed to acquire wgpu adapter: {e}"))?;

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("triage_office_wgpu_device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_defaults(),
            default_queue: wgpu::QueueDescriptor::default(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        }))
        .map_err(|e| format!("failed to create wgpu device: {e}"))?;

        let draw = SceneDrawResources::new(
            &device,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            MSAA_SAMPLE_COUNT,
        );
        let targets = create_targets(&device, safe_w, safe_h);

        Ok(Self {
            device,
            queue,
            draw,
            targets,
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.targets.width, self.targets.height)
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let (safe_w, safe_h) = clamp_dimensions(width, height);
        if safe_w == self.targets.width && safe_h == self.targets.height {
            return;
        }
        self.targets = create_targets(&self.device, safe_w, safe_h);
    }

    pub fn render_frame(
        &mut self,
        world: &OfficeWorld,
        camera: &OrbitCamera,
        out_bgra: &mut Vec<u8>,
    ) -> Result<(), String> {
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("office_encoder"),
            });

        self.draw.encode_pass(
            &self.device,
            &self.queue,
            &mut encoder,
            world,
            camera,
            &PassTargets {
                width: self.targets.width,
                height: self.targets.height,
                color_view: &self.targets.msaa_view,
                resolve_view: Some(&self.targets.resolve_view),
                depth_view: &self.targets.depth_view,
            },
        );

        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.targets.resolve_texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.targets.staging_buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.targets.padded_bytes_per_row),
                    rows_per_image: Some(self.targets.height),
                },
            },
            wgpu::Extent3d {
                width: self.targets.width,
                height: self.targets.height,
                depth_or_array_layers: 1,
            },
        );

        self.queue.submit(std::iter::once(encoder.finish()));

        let slice = self.targets.staging_buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
        rx.recv()
            .map_err(|e| format!("staging map recv error: {e}"))?
            .map_err(|e| format!("staging map error: {e}"))?;

        let unpadded = (self.targets.width * 4) as usize;
        let padded = self.targets.padded_bytes_per_row as usize;
        let height = self.targets.height as usize;
        out_bgra.resize(unpadded * height, 0);
        {
            let view = slice
                .get_mapped_range()
                .map_err(|e| format!("mapped range error: {e}"))?;
            for row in 0..height {
                let src_start = row * padded;
                let dst_start = row * unpadded;
                out_bgra[dst_start..dst_start + unpadded]
                    .copy_from_slice(&view[src_start..src_start + unpadded]);
            }
        }
        self.targets.staging_buffer.unmap();
        Ok(())
    }
}

pub(crate) fn clamp_dimensions(width: u32, height: u32) -> (u32, u32) {
    let mut w = width.max(64);
    let mut h = height.max(64);
    let max_edge = w.max(h);
    if max_edge > MAX_OFFSCREEN_EDGE {
        let scale = MAX_OFFSCREEN_EDGE as f32 / max_edge as f32;
        w = ((w as f32) * scale).round().max(64.0) as u32;
        h = ((h as f32) * scale).round().max(64.0) as u32;
    }
    (w, h)
}

#[allow(dead_code)]
pub(crate) fn select_surface_format(
    formats: &[wgpu::TextureFormat],
) -> Option<wgpu::TextureFormat> {
    formats
        .iter()
        .copied()
        .find(|f| f.has_srgb_suffix())
        .or_else(|| formats.first().copied())
}

fn create_targets(device: &wgpu::Device, width: u32, height: u32) -> RenderTargets {
    let extent = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };

    let msaa_texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("office_msaa_color"),
        size: extent,
        mip_level_count: 1,
        sample_count: MSAA_SAMPLE_COUNT,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let msaa_view = msaa_texture.create_view(&wgpu::TextureViewDescriptor::default());

    let resolve_texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("office_resolve_color"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let resolve_view = resolve_texture.create_view(&wgpu::TextureViewDescriptor::default());

    let depth_texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("office_depth"),
        size: extent,
        mip_level_count: 1,
        sample_count: MSAA_SAMPLE_COUNT,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let depth_view = depth_texture.create_view(&wgpu::TextureViewDescriptor::default());

    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let unpadded = width * 4;
    let padded_bytes_per_row = unpadded.div_ceil(align) * align;

    let staging_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("office_staging"),
        size: (padded_bytes_per_row * height) as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    RenderTargets {
        width,
        height,
        padded_bytes_per_row,
        _msaa_texture: msaa_texture,
        msaa_view,
        resolve_texture,
        resolve_view,
        _depth_texture: depth_texture,
        depth_view,
        staging_buffer,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{DeskInput, OfficeSceneInput, ToolKind, WorkerMood};

    #[test]
    fn renders_offscreen_bgra_frame_with_256_aligned_odd_width() {
        let mut renderer = match OffscreenWgpuRenderer::new(333, 222) {
            Ok(r) => r,
            Err(err) => {
                // Skip gracefully only if a headless CI node has no GPU adapter at all.
                eprintln!("skipping GPU test without adapter: {err}");
                return;
            }
        };
        let mut world = OfficeWorld::default();
        world.apply_input(OfficeSceneInput {
            sky_phase: SkyPhase::Day,
            waiting_approvals: 1,
            desks: vec![DeskInput {
                session_id: "s1".to_string(),
                label: "triage".to_string(),
                agent_kind: Some("claude".to_string()),
                mood: WorkerMood::WaitingApproval,
                tool_kind: ToolKind::Execute,
                bubble_text: Some("cargo test".to_string()),
                status_line: None,
                context_fill: 0.65,
                monitor_count: 2,
                active_subagents: vec!["sub".to_string()],
                desk_x: 0.5,
                desk_y: 0.5,
                worker_x: 0.25,
                worker_y: 0.65,
                is_selected: true,
            }],
            ..Default::default()
        });
        let cam = OrbitCamera::default();
        let mut pixels = Vec::new();
        renderer.render_frame(&world, &cam, &mut pixels).unwrap();
        assert_eq!(pixels.len(), 333 * 222 * 4);
        assert!(pixels.iter().any(|&b| b > 40));
    }

    #[test]
    fn select_surface_format_prefers_srgb_and_falls_back() {
        assert_eq!(
            select_surface_format(&[
                wgpu::TextureFormat::Rgba8Unorm,
                wgpu::TextureFormat::Rgba8UnormSrgb,
                wgpu::TextureFormat::Bgra8UnormSrgb,
            ]),
            Some(wgpu::TextureFormat::Rgba8UnormSrgb)
        );
        assert_eq!(
            select_surface_format(&[wgpu::TextureFormat::Rgba8Unorm]),
            Some(wgpu::TextureFormat::Rgba8Unorm)
        );
        assert_eq!(select_surface_format(&[]), None);
    }

    #[test]
    fn clamp_dimensions_caps_max_edge_and_enforces_floor() {
        assert_eq!(clamp_dimensions(10, 20), (64, 64));
        let (w, h) = clamp_dimensions(2560, 1280);
        assert_eq!(w, 1280);
        assert_eq!(h, 640);
    }
}
