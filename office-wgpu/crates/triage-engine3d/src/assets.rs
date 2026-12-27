use std::f32::consts::TAU;

use bytemuck::{Pod, Zeroable};
use glam::Vec3;

use crate::material::PbrMaterial;
use crate::picking::Aabb;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MeshHandle(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MaterialHandle(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextureHandle(pub usize);

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub color: [f32; 4],
}

#[derive(Debug, Clone)]
pub struct MeshData {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub local_aabb: Aabb,
}

impl MeshData {
    pub fn from_geometry(vertices: Vec<Vertex>, indices: Vec<u32>) -> Self {
        let local_aabb = Aabb::from_points(vertices.iter().map(|v| Vec3::from_array(v.position)));
        Self {
            vertices,
            indices,
            local_aabb,
        }
    }

    /// Unit cube centered at origin (`[-0.5, +0.5]^3`).
    pub fn unit_box() -> Self {
        let h = 0.5_f32;
        let faces: [([Vec3; 4], Vec3); 6] = [
            (
                [
                    Vec3::new(-h, h, h),
                    Vec3::new(h, h, h),
                    Vec3::new(h, h, -h),
                    Vec3::new(-h, h, -h),
                ],
                Vec3::Y,
            ),
            (
                [
                    Vec3::new(-h, -h, -h),
                    Vec3::new(h, -h, -h),
                    Vec3::new(h, -h, h),
                    Vec3::new(-h, -h, h),
                ],
                Vec3::NEG_Y,
            ),
            (
                [
                    Vec3::new(-h, -h, h),
                    Vec3::new(h, -h, h),
                    Vec3::new(h, h, h),
                    Vec3::new(-h, h, h),
                ],
                Vec3::Z,
            ),
            (
                [
                    Vec3::new(h, -h, -h),
                    Vec3::new(-h, -h, -h),
                    Vec3::new(-h, h, -h),
                    Vec3::new(h, h, -h),
                ],
                Vec3::NEG_Z,
            ),
            (
                [
                    Vec3::new(h, -h, h),
                    Vec3::new(h, -h, -h),
                    Vec3::new(h, h, -h),
                    Vec3::new(h, h, h),
                ],
                Vec3::X,
            ),
            (
                [
                    Vec3::new(-h, -h, -h),
                    Vec3::new(-h, -h, h),
                    Vec3::new(-h, h, h),
                    Vec3::new(-h, h, -h),
                ],
                Vec3::NEG_X,
            ),
        ];

        let uvs = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
        let mut vertices = Vec::with_capacity(24);
        let mut indices = Vec::with_capacity(36);

        for (corners, normal) in faces {
            let base = vertices.len() as u32;
            let n = normal.to_array();
            for (i, c) in corners.into_iter().enumerate() {
                vertices.push(Vertex {
                    position: c.to_array(),
                    normal: n,
                    uv: uvs[i],
                    color: [1.0; 4],
                });
            }
            indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }

        Self::from_geometry(vertices, indices)
    }

    /// Y-aligned unit cylinder (`radius = 0.5`, `height = 1.0`, centered at origin).
    pub fn unit_cylinder(segments: u32) -> Self {
        let segs = segments.max(6);
        let r = 0.5_f32;
        let hy = 0.5_f32;
        let mut vertices = Vec::new();
        let mut indices = Vec::new();

        for i in 0..segs {
            let a0 = (i as f32 / segs as f32) * TAU;
            let a1 = ((i + 1) as f32 / segs as f32) * TAU;
            let (s0, c0) = a0.sin_cos();
            let (s1, c1) = a1.sin_cos();
            let n0 = [c0, 0.0, s0];
            let n1 = [c1, 0.0, s1];
            let u0 = i as f32 / segs as f32;
            let u1 = (i + 1) as f32 / segs as f32;

            let base = vertices.len() as u32;
            vertices.push(Vertex {
                position: [c0 * r, -hy, s0 * r],
                normal: n0,
                uv: [u0, 1.0],
                color: [1.0; 4],
            });
            vertices.push(Vertex {
                position: [c1 * r, -hy, s1 * r],
                normal: n1,
                uv: [u1, 1.0],
                color: [1.0; 4],
            });
            vertices.push(Vertex {
                position: [c1 * r, hy, s1 * r],
                normal: n1,
                uv: [u1, 0.0],
                color: [1.0; 4],
            });
            vertices.push(Vertex {
                position: [c0 * r, hy, s0 * r],
                normal: n0,
                uv: [u0, 0.0],
                color: [1.0; 4],
            });
            indices.extend_from_slice(&[base, base + 2, base + 1, base, base + 3, base + 2]);
        }

        // Top cap (+Y) and bottom cap (-Y) with CCW outward winding.
        let top_center = vertices.len() as u32;
        vertices.push(Vertex {
            position: [0.0, hy, 0.0],
            normal: [0.0, 1.0, 0.0],
            uv: [0.5, 0.5],
            color: [1.0; 4],
        });
        for i in 0..=segs {
            let a = (i as f32 / segs as f32) * TAU;
            let (s, c) = a.sin_cos();
            vertices.push(Vertex {
                position: [c * r, hy, s * r],
                normal: [0.0, 1.0, 0.0],
                uv: [c * 0.5 + 0.5, s * 0.5 + 0.5],
                color: [1.0; 4],
            });
        }
        for i in 0..segs {
            indices.extend_from_slice(&[top_center, top_center + 2 + i, top_center + 1 + i]);
        }

        let bot_center = vertices.len() as u32;
        vertices.push(Vertex {
            position: [0.0, -hy, 0.0],
            normal: [0.0, -1.0, 0.0],
            uv: [0.5, 0.5],
            color: [1.0; 4],
        });
        for i in 0..=segs {
            let a = (i as f32 / segs as f32) * TAU;
            let (s, c) = a.sin_cos();
            vertices.push(Vertex {
                position: [c * r, -hy, s * r],
                normal: [0.0, -1.0, 0.0],
                uv: [c * 0.5 + 0.5, s * 0.5 + 0.5],
                color: [1.0; 4],
            });
        }
        for i in 0..segs {
            indices.extend_from_slice(&[bot_center, bot_center + 1 + i, bot_center + 2 + i]);
        }

        Self::from_geometry(vertices, indices)
    }

    /// XZ ground plane (`[-0.5, +0.5]` on X and Z, normal `+Y`).
    pub fn unit_plane() -> Self {
        let h = 0.5_f32;
        let n = [0.0, 1.0, 0.0];
        let vertices = vec![
            Vertex {
                position: [-h, 0.0, h],
                normal: n,
                uv: [0.0, 1.0],
                color: [1.0; 4],
            },
            Vertex {
                position: [h, 0.0, h],
                normal: n,
                uv: [1.0, 1.0],
                color: [1.0; 4],
            },
            Vertex {
                position: [h, 0.0, -h],
                normal: n,
                uv: [1.0, 0.0],
                color: [1.0; 4],
            },
            Vertex {
                position: [-h, 0.0, -h],
                normal: n,
                uv: [0.0, 0.0],
                color: [1.0; 4],
            },
        ];
        Self::from_geometry(vertices, vec![0, 1, 2, 0, 2, 3])
    }

    /// UV sphere centered at origin (`radius = 0.5`).
    pub fn uv_sphere(rings: u32, sectors: u32) -> Self {
        let rings = rings.max(4);
        let sectors = sectors.max(8);
        let r = 0.5_f32;
        let mut vertices = Vec::with_capacity(((rings + 1) * (sectors + 1)) as usize);
        let mut indices = Vec::with_capacity((rings * sectors * 6) as usize);

        for ri in 0..=rings {
            let v = ri as f32 / rings as f32;
            let phi = v * std::f32::consts::PI;
            let (sin_p, cos_p) = phi.sin_cos();
            for si in 0..=sectors {
                let u = si as f32 / sectors as f32;
                let theta = u * TAU;
                let (sin_t, cos_t) = theta.sin_cos();
                let nx = sin_p * cos_t;
                let ny = cos_p;
                let nz = sin_p * sin_t;
                vertices.push(Vertex {
                    position: [nx * r, ny * r, nz * r],
                    normal: [nx, ny, nz],
                    uv: [u, v],
                    color: [1.0; 4],
                });
            }
        }

        let stride = sectors + 1;
        for ri in 0..rings {
            for si in 0..sectors {
                let i0 = ri * stride + si;
                let i1 = i0 + 1;
                let i2 = i0 + stride;
                let i3 = i2 + 1;
                indices.extend_from_slice(&[i0, i1, i2, i1, i3, i2]);
            }
        }

        Self::from_geometry(vertices, indices)
    }
}

#[derive(Debug, Clone)]
pub struct TextureData {
    pub width: u32,
    pub height: u32,
    /// Unpremultiplied RGBA8 pixels.
    pub rgba8: Vec<u8>,
}

#[derive(Debug, Default)]
pub struct AssetServer {
    meshes: Vec<MeshData>,
    materials: Vec<PbrMaterial>,
    textures: Vec<TextureData>,
}

impl AssetServer {
    pub fn with_builtins() -> Self {
        Self::default()
    }

    pub fn add_mesh(&mut self, mesh: MeshData) -> MeshHandle {
        let idx = self.meshes.len();
        self.meshes.push(mesh);
        MeshHandle(idx)
    }

    pub fn mesh(&self, handle: MeshHandle) -> Option<&MeshData> {
        self.meshes.get(handle.0)
    }

    pub fn mesh_count(&self) -> usize {
        self.meshes.len()
    }

    pub fn add_material(&mut self, material: PbrMaterial) -> MaterialHandle {
        let idx = self.materials.len();
        self.materials.push(material);
        MaterialHandle(idx)
    }

    pub fn material(&self, handle: MaterialHandle) -> Option<&PbrMaterial> {
        self.materials.get(handle.0)
    }

    pub fn material_mut(&mut self, handle: MaterialHandle) -> Option<&mut PbrMaterial> {
        self.materials.get_mut(handle.0)
    }

    pub fn add_texture(&mut self, texture: TextureData) -> TextureHandle {
        let idx = self.textures.len();
        self.textures.push(texture);
        TextureHandle(idx)
    }

    pub fn texture(&self, handle: TextureHandle) -> Option<&TextureData> {
        self.textures.get(handle.0)
    }

    pub fn texture_count(&self) -> usize {
        self.textures.len()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshRenderer {
    pub mesh: MeshHandle,
    pub material: MaterialHandle,
    pub visible: bool,
    /// Linear RGBA per-entity tint multiplier applied on top of `PbrMaterial::base_color`.
    pub color_tint: [f32; 4],
    /// Linear RGB per-entity emissive offset added on top of material emissive output.
    pub emissive_add: [f32; 3],
}

impl MeshRenderer {
    pub fn new(mesh: MeshHandle, material: MaterialHandle) -> Self {
        Self {
            mesh,
            material,
            visible: true,
            color_tint: [1.0; 4],
            emissive_add: [0.0; 3],
        }
    }

    pub fn with_tint(mut self, rgba: [f32; 4]) -> Self {
        self.color_tint = rgba;
        self
    }

    pub fn with_emissive(mut self, rgb: [f32; 3]) -> Self {
        self.emissive_add = rgb;
        self
    }
}
