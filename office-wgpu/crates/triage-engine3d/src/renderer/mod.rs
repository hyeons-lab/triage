pub mod gpu_scene;

use bytemuck::{Pod, Zeroable};

use crate::assets::Vertex;
use crate::camera::OrbitCameraController;
use crate::ecs::EngineWorld;
use crate::renderer::gpu_scene::{
    GpuScene, InstanceRaw, MAX_POINT_LIGHTS, PointLightGpu, extract_render_frame,
};

pub const MAX_OFFSCREEN_EDGE: u32 = 1600;

#[cfg(any(target_os = "android", target_arch = "wasm32"))]
const SHADOW_MAP_SIZE: u32 = 1024;
#[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
const SHADOW_MAP_SIZE: u32 = 2048;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct ShadowUniforms {
    light_view_proj: [[f32; 4]; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct SceneUniforms {
    view_proj: [[f32; 4]; 4],
    light_view_proj: [[f32; 4]; 4],
    camera_pos: [f32; 4],
    sun_dir_intensity: [f32; 4],
    sun_color_bias: [f32; 4],
    ambient_sky_intensity: [f32; 4],
    ambient_ground_texel: [f32; 4],
    counts: [u32; 4],
    point_lights: [PointLightGpu; MAX_POINT_LIGHTS],
}

pub struct EnginePassTargets<'a> {
    pub width: u32,
    pub height: u32,
    pub color_view: &'a wgpu::TextureView,
    pub resolve_view: Option<&'a wgpu::TextureView>,
    pub depth_view: &'a wgpu::TextureView,
}

pub struct EngineRenderer {
    shadow_pipeline: wgpu::RenderPipeline,
    shadow_uniform_buffer: wgpu::Buffer,
    shadow_bind_group: wgpu::BindGroup,
    _shadow_texture: wgpu::Texture,
    shadow_view: wgpu::TextureView,

    pbr_pipeline: wgpu::RenderPipeline,
    scene_uniform_buffer: wgpu::Buffer,
    scene_bind_group: wgpu::BindGroup,
    color_is_srgb: bool,

    gpu_scene: GpuScene,
}

impl EngineRenderer {
    pub fn new(
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        color_format: wgpu::TextureFormat,
        sample_count: u32,
    ) -> Self {
        let shadow_format = choose_shadow_depth_format(adapter);
        let shadow_filter = if adapter
            .get_texture_format_features(shadow_format)
            .flags
            .contains(wgpu::TextureFormatFeatureFlags::FILTERABLE)
        {
            wgpu::FilterMode::Linear
        } else {
            wgpu::FilterMode::Nearest
        };

        let shadow_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("engine3d_shadow_map"),
            size: wgpu::Extent3d {
                width: SHADOW_MAP_SIZE,
                height: SHADOW_MAP_SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: shadow_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let shadow_view = shadow_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let shadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("engine3d_shadow_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: shadow_filter,
            min_filter: shadow_filter,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });

        let vertex_layouts = [vertex_layout(), instance_layout()];

        // Pass 1: Directional Shadow Map Pipeline.
        let shadow_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("engine3d_shadow_wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/shadow.wgsl").into()),
        });
        let shadow_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("engine3d_shadow_bgl"),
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
        let shadow_uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("engine3d_shadow_uniform"),
            size: std::mem::size_of::<ShadowUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let shadow_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("engine3d_shadow_bg"),
            layout: &shadow_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: shadow_uniform_buffer.as_entire_binding(),
            }],
        });
        let shadow_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("engine3d_shadow_pipeline_layout"),
            bind_group_layouts: &[Some(&shadow_bgl)],
            immediate_size: 0,
        });
        let shadow_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("engine3d_shadow_pipeline"),
            layout: Some(&shadow_layout),
            vertex: wgpu::VertexState {
                module: &shadow_shader,
                entry_point: Some("vs_shadow"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[
                    Some(vertex_layouts[0].clone()),
                    Some(vertex_layouts[1].clone()),
                ],
            },
            fragment: None,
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
                format: shadow_format,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState {
                    constant: 2,
                    slope_scale: 2.5,
                    clamp: 0.0,
                },
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        // Pass 2: Instanced PBR Pipeline.
        let pbr_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("engine3d_pbr_wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/pbr.wgsl").into()),
        });
        let scene_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("engine3d_scene_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
            ],
        });
        let texture_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("engine3d_tex_bgl"),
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

        let scene_uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("engine3d_scene_uniform"),
            size: std::mem::size_of::<SceneUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let scene_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("engine3d_scene_bg"),
            layout: &scene_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: scene_uniform_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&shadow_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&shadow_sampler),
                },
            ],
        });

        let pbr_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("engine3d_pbr_pipeline_layout"),
            bind_group_layouts: &[Some(&scene_bgl), Some(&texture_bgl)],
            immediate_size: 0,
        });
        let pbr_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("engine3d_pbr_pipeline"),
            layout: Some(&pbr_layout),
            vertex: wgpu::VertexState {
                module: &pbr_shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[
                    Some(vertex_layouts[0].clone()),
                    Some(vertex_layouts[1].clone()),
                ],
            },
            fragment: Some(wgpu::FragmentState {
                module: &pbr_shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: color_format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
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

        let gpu_scene = GpuScene::new(device, queue, texture_bgl);

        Self {
            shadow_pipeline,
            shadow_uniform_buffer,
            shadow_bind_group,
            _shadow_texture: shadow_texture,
            shadow_view,
            pbr_pipeline,
            scene_uniform_buffer,
            scene_bind_group,
            color_is_srgb: color_format.has_srgb_suffix(),
            gpu_scene,
        }
    }

    pub fn encode_passes(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        engine: &EngineWorld,
        camera: &OrbitCameraController,
        targets: &EnginePassTargets<'_>,
    ) {
        self.gpu_scene.sync_assets(device, queue, &engine.assets);
        let frame = extract_render_frame(&engine.world, &engine.assets);
        self.gpu_scene
            .upload_instances(device, queue, &frame.instances);

        let aspect = targets.width as f32 / targets.height.max(1) as f32;
        let vp = camera.view_proj(aspect);
        let eye = camera.eye_position();
        let rig = &engine.lighting;
        let sun_dir = rig.sun.direction.normalize_or_zero();
        let light_vp = rig.sun.light_view_proj(rig.shadow_focus);

        let shadow_uniform = ShadowUniforms {
            light_view_proj: light_vp.to_cols_array_2d(),
        };
        queue.write_buffer(
            &self.shadow_uniform_buffer,
            0,
            bytemuck::bytes_of(&shadow_uniform),
        );

        let mut packed_points = [PointLightGpu {
            pos_range: [0.0; 4],
            color_intensity: [0.0; 4],
        }; MAX_POINT_LIGHTS];
        let pt_count = frame.point_lights.len().min(MAX_POINT_LIGHTS);
        packed_points[..pt_count].copy_from_slice(&frame.point_lights[..pt_count]);

        let scene_uniform = SceneUniforms {
            view_proj: vp.to_cols_array_2d(),
            light_view_proj: light_vp.to_cols_array_2d(),
            camera_pos: [eye.x, eye.y, eye.z, 1.0],
            sun_dir_intensity: [sun_dir.x, sun_dir.y, sun_dir.z, rig.sun.intensity],
            sun_color_bias: [
                rig.sun.color[0],
                rig.sun.color[1],
                rig.sun.color[2],
                if cfg!(any(target_os = "android", target_arch = "wasm32")) {
                    0.0035
                } else {
                    0.0025
                },
            ],
            ambient_sky_intensity: [
                rig.ambient.sky_color[0],
                rig.ambient.sky_color[1],
                rig.ambient.sky_color[2],
                rig.ambient.intensity,
            ],
            ambient_ground_texel: [
                rig.ambient.ground_color[0],
                rig.ambient.ground_color[1],
                rig.ambient.ground_color[2],
                1.0 / SHADOW_MAP_SIZE as f32,
            ],
            counts: [
                pt_count as u32,
                u32::from(rig.sun.cast_shadows),
                u32::from(!self.color_is_srgb),
                0,
            ],
            point_lights: packed_points,
        };
        queue.write_buffer(
            &self.scene_uniform_buffer,
            0,
            bytemuck::bytes_of(&scene_uniform),
        );

        // Pass 1: Directional Shadow Map.
        {
            let mut shadow_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("engine3d_shadow_pass"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadow_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if rig.sun.cast_shadows && !frame.instances.is_empty() {
                shadow_pass.set_pipeline(&self.shadow_pipeline);
                shadow_pass.set_bind_group(0, &self.shadow_bind_group, &[]);
                shadow_pass.set_vertex_buffer(1, self.gpu_scene.instance_buffer().slice(..));
                for batch in &frame.batches {
                    if !batch.cast_shadows || batch.instance_count == 0 {
                        continue;
                    }
                    if let Some(gpu_mesh) = self.gpu_scene.mesh(batch.mesh) {
                        shadow_pass.set_vertex_buffer(0, gpu_mesh.vertex_buffer.slice(..));
                        shadow_pass.set_index_buffer(
                            gpu_mesh.index_buffer.slice(..),
                            wgpu::IndexFormat::Uint32,
                        );
                        shadow_pass.draw_indexed(
                            0..gpu_mesh.index_count,
                            0,
                            batch.first_instance..(batch.first_instance + batch.instance_count),
                        );
                    }
                }
            }
        }

        // Pass 2: Main Instanced PBR Pass.
        let color_store = if targets.resolve_view.is_some() {
            wgpu::StoreOp::Discard
        } else {
            wgpu::StoreOp::Store
        };
        {
            let mut pbr_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("engine3d_pbr_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: targets.color_view,
                    depth_slice: None,
                    resolve_target: targets.resolve_view,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: rig.clear_color[0] as f64,
                            g: rig.clear_color[1] as f64,
                            b: rig.clear_color[2] as f64,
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
            if !frame.instances.is_empty() {
                pbr_pass.set_pipeline(&self.pbr_pipeline);
                pbr_pass.set_bind_group(0, &self.scene_bind_group, &[]);
                pbr_pass.set_vertex_buffer(1, self.gpu_scene.instance_buffer().slice(..));
                for batch in &frame.batches {
                    if batch.instance_count == 0 {
                        continue;
                    }
                    if let Some(gpu_mesh) = self.gpu_scene.mesh(batch.mesh) {
                        let tex_bg = self.gpu_scene.texture_bind_group(batch.texture);
                        pbr_pass.set_bind_group(1, tex_bg, &[]);
                        pbr_pass.set_vertex_buffer(0, gpu_mesh.vertex_buffer.slice(..));
                        pbr_pass.set_index_buffer(
                            gpu_mesh.index_buffer.slice(..),
                            wgpu::IndexFormat::Uint32,
                        );
                        pbr_pass.draw_indexed(
                            0..gpu_mesh.index_count,
                            0,
                            batch.first_instance..(batch.first_instance + batch.instance_count),
                        );
                    }
                }
            }
        }
    }
}

pub fn select_msaa_sample_count(adapter: &wgpu::Adapter, format: wgpu::TextureFormat) -> u32 {
    if adapter
        .get_texture_format_features(format)
        .flags
        .contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_X4)
    {
        4
    } else {
        1
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct OffscreenTargets {
    width: u32,
    height: u32,
    padded_bytes_per_row: u32,
    _msaa_texture: Option<wgpu::Texture>,
    msaa_view: Option<wgpu::TextureView>,
    resolve_texture: wgpu::Texture,
    resolve_view: wgpu::TextureView,
    _depth_texture: wgpu::Texture,
    depth_view: wgpu::TextureView,
    staging_buffer: wgpu::Buffer,
}

#[cfg(not(target_arch = "wasm32"))]
pub struct OffscreenEngineRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    sample_count: u32,
    engine_renderer: EngineRenderer,
    targets: OffscreenTargets,
}

#[cfg(not(target_arch = "wasm32"))]
impl OffscreenEngineRenderer {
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
            label: Some("engine3d_offscreen_device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_defaults(),
            default_queue: wgpu::QueueDescriptor::default(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        }))
        .map_err(|e| format!("failed to create wgpu device: {e}"))?;

        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let sample_count = select_msaa_sample_count(&adapter, format);
        let engine_renderer = EngineRenderer::new(&adapter, &device, &queue, format, sample_count);
        let targets = create_offscreen_targets(&device, safe_w, safe_h, sample_count);

        Ok(Self {
            device,
            queue,
            sample_count,
            engine_renderer,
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
        self.targets = create_offscreen_targets(&self.device, safe_w, safe_h, self.sample_count);
    }

    pub fn render_frame(
        &mut self,
        engine: &EngineWorld,
        camera: &OrbitCameraController,
        out_bgra: &mut Vec<u8>,
    ) -> Result<(), String> {
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("engine3d_offscreen_encoder"),
            });

        self.engine_renderer.encode_passes(
            &self.device,
            &self.queue,
            &mut encoder,
            engine,
            camera,
            &EnginePassTargets {
                width: self.targets.width,
                height: self.targets.height,
                color_view: self
                    .targets
                    .msaa_view
                    .as_ref()
                    .unwrap_or(&self.targets.resolve_view),
                resolve_view: self
                    .targets
                    .msaa_view
                    .as_ref()
                    .map(|_| &self.targets.resolve_view),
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
            let view = match slice.get_mapped_range() {
                Ok(view) => view,
                Err(e) => {
                    self.targets.staging_buffer.unmap();
                    return Err(format!("mapped range error: {e}"));
                }
            };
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

pub fn clamp_dimensions(width: u32, height: u32) -> (u32, u32) {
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

pub fn choose_shadow_depth_format(adapter: &wgpu::Adapter) -> wgpu::TextureFormat {
    let required = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
    for candidate in [
        wgpu::TextureFormat::Depth32Float,
        wgpu::TextureFormat::Depth24Plus,
        wgpu::TextureFormat::Depth16Unorm,
    ] {
        let feats = adapter.get_texture_format_features(candidate);
        if feats.allowed_usages.contains(required) {
            return candidate;
        }
    }
    wgpu::TextureFormat::Depth32Float
}

fn vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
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
                format: wgpu::VertexFormat::Float32x2,
            },
            wgpu::VertexAttribute {
                offset: 32,
                shader_location: 3,
                format: wgpu::VertexFormat::Float32x4,
            },
        ],
    }
}

fn instance_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<InstanceRaw>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &[
            wgpu::VertexAttribute {
                offset: 0,
                shader_location: 4,
                format: wgpu::VertexFormat::Float32x4,
            },
            wgpu::VertexAttribute {
                offset: 16,
                shader_location: 5,
                format: wgpu::VertexFormat::Float32x4,
            },
            wgpu::VertexAttribute {
                offset: 32,
                shader_location: 6,
                format: wgpu::VertexFormat::Float32x4,
            },
            wgpu::VertexAttribute {
                offset: 48,
                shader_location: 7,
                format: wgpu::VertexFormat::Float32x4,
            },
            wgpu::VertexAttribute {
                offset: 64,
                shader_location: 8,
                format: wgpu::VertexFormat::Float32x4,
            },
            wgpu::VertexAttribute {
                offset: 80,
                shader_location: 9,
                format: wgpu::VertexFormat::Float32x4,
            },
            wgpu::VertexAttribute {
                offset: 96,
                shader_location: 10,
                format: wgpu::VertexFormat::Float32x4,
            },
        ],
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn create_offscreen_targets(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    sample_count: u32,
) -> OffscreenTargets {
    let extent = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };

    let (msaa_texture, msaa_view) = if sample_count > 1 {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("engine3d_msaa_color"),
            size: extent,
            mip_level_count: 1,
            sample_count,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        (Some(tex), Some(view))
    } else {
        (None, None)
    };

    let resolve_texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("engine3d_resolve_color"),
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
        label: Some("engine3d_depth"),
        size: extent,
        mip_level_count: 1,
        sample_count,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let depth_view = depth_texture.create_view(&wgpu::TextureViewDescriptor::default());

    let unpadded = width * 4;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let padded_bytes_per_row = unpadded.div_ceil(align) * align;
    let staging_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("engine3d_staging"),
        size: (padded_bytes_per_row as u64) * (height as u64),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    OffscreenTargets {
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
