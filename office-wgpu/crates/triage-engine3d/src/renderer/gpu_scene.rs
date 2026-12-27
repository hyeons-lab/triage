use std::collections::HashMap;

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

use crate::assets::{AssetServer, MeshHandle, MeshRenderer, TextureData, TextureHandle};
use crate::light::PointLight;
use crate::picking::HoverHighlight;
use crate::transform::GlobalTransform;

pub const MAX_POINT_LIGHTS: usize = 8;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct InstanceRaw {
    pub model_cols: [[f32; 4]; 4],
    pub base_color: [f32; 4],
    /// `[metallic, roughness, hover_intensity, 0.0]`
    pub pbr_params: [f32; 4],
    /// `[emissive_r, emissive_g, emissive_b, receive_shadow (0.0 | 1.0)]`
    pub emissive_flags: [f32; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BatchKey {
    pub mesh: MeshHandle,
    pub texture: TextureHandle,
    pub cast_shadows: bool,
}

#[derive(Debug)]
pub struct DrawBatch {
    pub mesh: MeshHandle,
    pub texture: TextureHandle,
    pub cast_shadows: bool,
    pub first_instance: u32,
    pub instance_count: u32,
}

pub(crate) struct GpuMesh {
    pub vertex_buffer: wgpu::Buffer,
    pub index_buffer: wgpu::Buffer,
    pub index_count: u32,
}

pub(crate) struct GpuTexture {
    pub _texture: wgpu::Texture,
    pub _view: wgpu::TextureView,
    pub bind_group: wgpu::BindGroup,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct PointLightGpu {
    pub pos_range: [f32; 4],
    pub color_intensity: [f32; 4],
}

pub struct ExtractedFrame {
    pub batches: Vec<DrawBatch>,
    pub instances: Vec<InstanceRaw>,
    pub point_lights: Vec<PointLightGpu>,
}

pub(crate) struct GpuScene {
    meshes: Vec<GpuMesh>,
    textures: Vec<GpuTexture>,
    fallback_texture: GpuTexture,
    instance_buffer: wgpu::Buffer,
    instance_capacity: usize,
    texture_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

impl GpuScene {
    pub(crate) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        texture_bgl: wgpu::BindGroupLayout,
    ) -> Self {
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("engine3d_base_sampler"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let white = TextureData {
            width: 1,
            height: 1,
            rgba8: vec![255, 255, 255, 255],
        };
        let fallback_texture = upload_texture(device, queue, &texture_bgl, &sampler, &white);

        let initial_instances = 256;
        let instance_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("engine3d_instance_vb"),
            contents: &vec![0u8; initial_instances * std::mem::size_of::<InstanceRaw>()],
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        });

        Self {
            meshes: Vec::new(),
            textures: Vec::new(),
            fallback_texture,
            instance_buffer,
            instance_capacity: initial_instances,
            texture_bgl,
            sampler,
        }
    }

    pub(crate) fn sync_assets(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        assets: &AssetServer,
    ) {
        while self.meshes.len() < assets.mesh_count() {
            let handle = MeshHandle(self.meshes.len());
            if let Some(mesh) = assets.mesh(handle) {
                let vb = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("engine3d_mesh_vb"),
                    contents: bytemuck::cast_slice(&mesh.vertices),
                    usage: wgpu::BufferUsages::VERTEX,
                });
                let ib = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("engine3d_mesh_ib"),
                    contents: bytemuck::cast_slice(&mesh.indices),
                    usage: wgpu::BufferUsages::INDEX,
                });
                self.meshes.push(GpuMesh {
                    vertex_buffer: vb,
                    index_buffer: ib,
                    index_count: mesh.indices.len() as u32,
                });
            } else {
                break;
            }
        }

        while self.textures.len() < assets.texture_count() {
            let handle = TextureHandle(self.textures.len());
            if let Some(tex) = assets.texture(handle) {
                self.textures.push(upload_texture(
                    device,
                    queue,
                    &self.texture_bgl,
                    &self.sampler,
                    tex,
                ));
            } else {
                break;
            }
        }
    }

    pub(crate) fn upload_instances(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        instances: &[InstanceRaw],
    ) {
        if instances.is_empty() {
            return;
        }
        if instances.len() > self.instance_capacity {
            let next_cap = instances.len().next_power_of_two();
            self.instance_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("engine3d_instance_vb_resized"),
                size: (next_cap * std::mem::size_of::<InstanceRaw>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.instance_capacity = next_cap;
        }
        queue.write_buffer(&self.instance_buffer, 0, bytemuck::cast_slice(instances));
    }

    pub(crate) fn mesh(&self, handle: MeshHandle) -> Option<&GpuMesh> {
        self.meshes.get(handle.0)
    }

    pub(crate) fn texture_bind_group(&self, handle: TextureHandle) -> &wgpu::BindGroup {
        if handle.0 == usize::MAX {
            &self.fallback_texture.bind_group
        } else {
            self.textures
                .get(handle.0)
                .map(|t| &t.bind_group)
                .unwrap_or(&self.fallback_texture.bind_group)
        }
    }

    pub(crate) fn instance_buffer(&self) -> &wgpu::Buffer {
        &self.instance_buffer
    }
}

pub fn extract_render_frame(world: &hecs::World, assets: &AssetServer) -> ExtractedFrame {
    let mut grouped: HashMap<BatchKey, Vec<InstanceRaw>> = HashMap::new();

    for (_entity, (global, renderer, hover_opt)) in world
        .query::<(&GlobalTransform, &MeshRenderer, Option<&HoverHighlight>)>()
        .iter()
    {
        if !renderer.visible {
            continue;
        }
        let Some(mesh) = assets.mesh(renderer.mesh) else {
            continue;
        };
        if mesh.indices.is_empty() {
            continue;
        }
        let mat = assets
            .material(renderer.material)
            .cloned()
            .unwrap_or_default();
        let tex_handle = mat.base_color_texture.unwrap_or(TextureHandle(usize::MAX));

        let key = BatchKey {
            mesh: renderer.mesh,
            texture: tex_handle,
            cast_shadows: mat.cast_shadows,
        };

        let tint = renderer.color_tint;
        let base_color = [
            mat.base_color[0] * tint[0],
            mat.base_color[1] * tint[1],
            mat.base_color[2] * tint[2],
            mat.base_color[3] * tint[3],
        ];
        let hover = hover_opt.map(|h| h.intensity).unwrap_or(0.0);
        let es = mat.emissive_strength;

        grouped.entry(key).or_default().push(InstanceRaw {
            model_cols: global.0.to_cols_array_2d(),
            base_color,
            pbr_params: [mat.metallic, mat.roughness, hover, 0.0],
            emissive_flags: [
                mat.emissive[0] * es + renderer.emissive_add[0],
                mat.emissive[1] * es + renderer.emissive_add[1],
                mat.emissive[2] * es + renderer.emissive_add[2],
                if mat.receive_shadows { 1.0 } else { 0.0 },
            ],
        });
    }

    let mut keys: Vec<BatchKey> = grouped.keys().copied().collect();
    keys.sort_by_key(|k| (k.mesh.0, k.texture.0, k.cast_shadows));

    let mut batches = Vec::with_capacity(keys.len());
    let mut instances = Vec::new();
    for key in keys {
        if let Some(list) = grouped.remove(&key) {
            let first = instances.len() as u32;
            let count = list.len() as u32;
            instances.extend(list);
            batches.push(DrawBatch {
                mesh: key.mesh,
                texture: key.texture,
                cast_shadows: key.cast_shadows,
                first_instance: first,
                instance_count: count,
            });
        }
    }

    let mut point_lights = Vec::new();
    for (_entity, (global, pl)) in world.query::<(&GlobalTransform, &PointLight)>().iter() {
        if !pl.enabled || pl.intensity <= 0.0 || pl.range <= 0.0 {
            continue;
        }
        let pos = global.translation();
        point_lights.push(PointLightGpu {
            pos_range: [pos.x, pos.y, pos.z, pl.range],
            color_intensity: [pl.color[0], pl.color[1], pl.color[2], pl.intensity],
        });
        if point_lights.len() >= MAX_POINT_LIGHTS {
            break;
        }
    }

    ExtractedFrame {
        batches,
        instances,
        point_lights,
    }
}

fn upload_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    data: &TextureData,
) -> GpuTexture {
    let raw_w = data.width.max(1);
    let raw_h = data.height.max(1);
    let (w, h, pixels) = match (raw_w as usize)
        .checked_mul(raw_h as usize)
        .and_then(|n| n.checked_mul(4))
    {
        Some(expected) if data.rgba8.len() == expected => (raw_w, raw_h, data.rgba8.clone()),
        Some(expected) => (raw_w, raw_h, vec![255; expected]),
        None => (1, 1, vec![255; 4]),
    };

    let texture = device.create_texture_with_data(
        queue,
        &wgpu::TextureDescriptor {
            label: Some("engine3d_albedo_tex"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        },
        wgpu::util::TextureDataOrder::LayerMajor,
        &pixels,
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("engine3d_tex_bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });

    GpuTexture {
        _texture: texture,
        _view: view,
        bind_group,
    }
}
