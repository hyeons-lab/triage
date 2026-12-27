use std::collections::HashMap;
use std::io::Cursor;

use glam::{Quat, Vec3};
use gltf::mesh::Mode;

use crate::animation::{
    AnimationClip, AnimationPlayer, Interpolation, KeyframeChannel, TrackOutput,
};
use crate::assets::{MaterialHandle, MeshData, MeshHandle, TextureData, TextureHandle, Vertex};
use crate::ecs::EngineWorld;
use crate::material::{PbrMaterial, rgba_srgb_to_linear};
use crate::picking::PickCollider;
use crate::transform::{GlobalTransform, LocalTransform, propagate_transforms};

#[derive(Debug, Clone)]
pub struct GltfSceneInstance {
    pub root: hecs::Entity,
    pub entities: Vec<hecs::Entity>,
    pub animations: Vec<AnimationClip>,
}

/// Loads a rigid-hierarchy `.glb` binary asset into `engine`, returning its root entity and animation clips.
pub fn load_glb_bytes(engine: &mut EngineWorld, bytes: &[u8]) -> Result<GltfSceneInstance, String> {
    let gltf = gltf::Gltf::from_slice(bytes).map_err(|e| format!("failed to parse glb: {e}"))?;
    let blob = gltf
        .blob
        .as_deref()
        .ok_or_else(|| "glb has no embedded binary chunk".to_string())?;

    let mut buffer_slices: Vec<&[u8]> = Vec::with_capacity(gltf.buffers().count());
    for buf in gltf.buffers() {
        match buf.source() {
            gltf::buffer::Source::Bin => buffer_slices.push(blob),
            gltf::buffer::Source::Uri(uri) => {
                if uri.is_empty() {
                    buffer_slices.push(blob);
                } else {
                    return Err(format!(
                        "external gltf buffer URIs are not supported: {uri}"
                    ));
                }
            }
        }
    }

    let get_buf = |b: gltf::Buffer<'_>| buffer_slices.get(b.index()).copied();

    // Decode embedded PNG textures.
    let mut image_handles: Vec<Option<TextureHandle>> = Vec::with_capacity(gltf.images().count());
    for image in gltf.images() {
        let handle = match image.source() {
            gltf::image::Source::View { view, mime_type } => {
                let Some(buf) = get_buf(view.buffer()) else {
                    image_handles.push(None);
                    continue;
                };
                let start = view.offset();
                let end = start.saturating_add(view.length());
                if end > buf.len() || mime_type != "image/png" {
                    image_handles.push(None);
                    continue;
                }
                decode_png_rgba8(&buf[start..end]).map(|tex| engine.assets.add_texture(tex))
            }
            gltf::image::Source::Uri { .. } => None,
        };
        image_handles.push(handle);
    }

    // Load PBR materials.
    let default_mat = engine.assets.add_material(PbrMaterial::default());
    let mut material_handles: Vec<MaterialHandle> = Vec::with_capacity(gltf.materials().count());
    for mat in gltf.materials() {
        let pbr = mat.pbr_metallic_roughness();
        let tex_handle = pbr
            .base_color_texture()
            .and_then(|info| image_handles.get(info.texture().source().index()).copied())
            .flatten();
        let emissive = mat.emissive_factor();
        let max_emissive = emissive[0].max(emissive[1]).max(emissive[2]);
        let handle = engine.assets.add_material(PbrMaterial {
            base_color: pbr.base_color_factor(),
            metallic: pbr.metallic_factor(),
            roughness: pbr.roughness_factor().max(0.06),
            emissive,
            emissive_strength: if max_emissive > 0.0 { 1.0 } else { 0.0 },
            base_color_texture: tex_handle,
            cast_shadows: true,
            receive_shadows: true,
        });
        material_handles.push(handle);
    }

    // Load mesh primitives.
    let mut mesh_primitives: Vec<Vec<(MeshHandle, MaterialHandle)>> =
        Vec::with_capacity(gltf.meshes().count());
    for mesh in gltf.meshes() {
        let mut prims = Vec::new();
        for prim in mesh.primitives() {
            if prim.mode() != Mode::Triangles {
                continue;
            }
            let reader = prim.reader(get_buf);
            let Some(pos_iter) = reader.read_positions() else {
                continue;
            };
            let positions: Vec<[f32; 3]> = pos_iter.collect();
            if positions.is_empty() {
                continue;
            }

            let raw_normals: Vec<[f32; 3]> = reader
                .read_normals()
                .map(|it| it.collect())
                .unwrap_or_default();
            let uvs: Vec<[f32; 2]> = reader
                .read_tex_coords(0)
                .map(|tc| tc.into_f32().collect())
                .unwrap_or_default();
            let colors: Vec<[f32; 4]> = reader
                .read_colors(0)
                .map(|c| c.into_rgba_f32().map(rgba_srgb_to_linear).collect())
                .unwrap_or_default();
            let indices: Vec<u32> = reader
                .read_indices()
                .map(|ind| ind.into_u32().collect())
                .unwrap_or_else(|| (0..positions.len() as u32).collect());

            let has_normals = raw_normals.len() == positions.len();
            let mut vertices: Vec<Vertex> = (0..positions.len())
                .map(|i| Vertex {
                    position: positions[i],
                    normal: if has_normals {
                        raw_normals[i]
                    } else {
                        [0.0, 1.0, 0.0]
                    },
                    uv: uvs.get(i).copied().unwrap_or([0.0, 0.0]),
                    color: colors.get(i).copied().unwrap_or([1.0, 1.0, 1.0, 1.0]),
                })
                .collect();

            if !has_normals {
                compute_flat_normals(&mut vertices, &indices);
            }

            let mesh_handle = engine
                .assets
                .add_mesh(MeshData::from_geometry(vertices, indices));
            let mat_handle = prim
                .material()
                .index()
                .and_then(|idx| material_handles.get(idx).copied())
                .unwrap_or(default_mat);
            prims.push((mesh_handle, mat_handle));
        }
        mesh_primitives.push(prims);
    }

    let root = engine.spawn_empty(LocalTransform::default());
    let mut all_entities = vec![root];
    let mut node_to_entity: HashMap<usize, hecs::Entity> = HashMap::new();

    if let Some(scene) = gltf.default_scene().or_else(|| gltf.scenes().next()) {
        let mut visited = std::collections::HashSet::new();
        for node in scene.nodes() {
            spawn_gltf_node(
                engine,
                &node,
                root,
                &mesh_primitives,
                &mut all_entities,
                &mut node_to_entity,
                &mut visited,
                0,
            );
        }
    }

    // Build keyframe animation clips referencing spawned node entities.
    let mut animations = Vec::new();
    for anim in gltf.animations() {
        let mut channels = Vec::new();
        let mut duration = 0.0_f32;
        for channel in anim.channels() {
            let Some(&target) = node_to_entity.get(&channel.target().node().index()) else {
                continue;
            };
            let reader = channel.reader(get_buf);
            let Some(times_iter) = reader.read_inputs() else {
                continue;
            };
            let times: Vec<f32> = times_iter.collect();
            if times.is_empty() {
                continue;
            }
            if let Some(&last_t) = times.last() {
                duration = duration.max(last_t);
            }
            let interpolation = match channel.sampler().interpolation() {
                gltf::animation::Interpolation::Step => Interpolation::Step,
                _ => Interpolation::Linear,
            };
            let Some(outputs) = reader.read_outputs() else {
                continue;
            };
            let track_output = match outputs {
                gltf::animation::util::ReadOutputs::Translations(it) => {
                    TrackOutput::Translation(it.map(Vec3::from_array).collect())
                }
                gltf::animation::util::ReadOutputs::Rotations(it) => TrackOutput::Rotation(
                    it.into_f32()
                        .map(|q| Quat::from_xyzw(q[0], q[1], q[2], q[3]).normalize())
                        .collect(),
                ),
                gltf::animation::util::ReadOutputs::Scales(it) => {
                    TrackOutput::Scale(it.map(Vec3::from_array).collect())
                }
                gltf::animation::util::ReadOutputs::MorphTargetWeights(_) => continue,
            };
            channels.push(KeyframeChannel {
                target,
                times,
                interpolation,
                output: track_output,
            });
        }
        if !channels.is_empty() {
            animations.push(AnimationClip {
                name: anim.name().unwrap_or("clip").to_string(),
                duration,
                channels,
            });
        }
    }

    if let Some(first_clip) = animations.first().cloned() {
        let _ = engine
            .world
            .insert_one(root, AnimationPlayer::new(first_clip, true));
    }

    propagate_transforms(&mut engine.world);
    Ok(GltfSceneInstance {
        root,
        entities: all_entities,
        animations,
    })
}

const MAX_GLTF_NODE_DEPTH: usize = 64;

#[allow(clippy::too_many_arguments)]
fn spawn_gltf_node(
    engine: &mut EngineWorld,
    node: &gltf::Node<'_>,
    parent: hecs::Entity,
    mesh_primitives: &[Vec<(MeshHandle, MaterialHandle)>],
    all_entities: &mut Vec<hecs::Entity>,
    node_to_entity: &mut HashMap<usize, hecs::Entity>,
    visited: &mut std::collections::HashSet<usize>,
    depth: usize,
) {
    if depth >= MAX_GLTF_NODE_DEPTH || !visited.insert(node.index()) {
        return;
    }
    let (tr, rot, sc) = node.transform().decomposed();
    let local = LocalTransform::from_trs(
        Vec3::from_array(tr),
        Quat::from_xyzw(rot[0], rot[1], rot[2], rot[3]),
        Vec3::from_array(sc),
    );
    let entity = engine.spawn_empty(local);
    let _ = engine.set_parent(entity, parent);
    all_entities.push(entity);
    node_to_entity.insert(node.index(), entity);

    if let Some(mesh) = node.mesh()
        && let Some(prims) = mesh_primitives.get(mesh.index())
    {
        if prims.len() == 1 {
            let (mh, math) = prims[0];
            if let Some(data) = engine.assets.mesh(mh) {
                let aabb = data.local_aabb;
                let _ = engine.world.insert(
                    entity,
                    (
                        crate::assets::MeshRenderer::new(mh, math),
                        PickCollider::new(aabb, 0),
                    ),
                );
            }
        } else {
            for &(mh, math) in prims {
                let aabb = engine
                    .assets
                    .mesh(mh)
                    .map(|m| m.local_aabb)
                    .unwrap_or_default();
                let child = engine.world.spawn((
                    LocalTransform::default(),
                    GlobalTransform::default(),
                    crate::assets::MeshRenderer::new(mh, math),
                    PickCollider::new(aabb, 0),
                ));
                let _ = engine.set_parent(child, entity);
                all_entities.push(child);
            }
        }
    }

    for child_node in node.children() {
        spawn_gltf_node(
            engine,
            &child_node,
            entity,
            mesh_primitives,
            all_entities,
            node_to_entity,
            visited,
            depth + 1,
        );
    }
}

fn compute_flat_normals(vertices: &mut [Vertex], indices: &[u32]) {
    let mut accum = vec![Vec3::ZERO; vertices.len()];
    for tri in indices.as_chunks::<3>().0 {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= vertices.len() || i1 >= vertices.len() || i2 >= vertices.len() {
            continue;
        }
        let p0 = Vec3::from_array(vertices[i0].position);
        let p1 = Vec3::from_array(vertices[i1].position);
        let p2 = Vec3::from_array(vertices[i2].position);
        let n = (p1 - p0).cross(p2 - p0).normalize_or_zero();
        accum[i0] += n;
        accum[i1] += n;
        accum[i2] += n;
    }
    for (v, n) in vertices.iter_mut().zip(accum) {
        let norm = n.normalize_or_zero();
        v.normal = if norm.length_squared() > 0.0 {
            norm.to_array()
        } else {
            [0.0, 1.0, 0.0]
        };
    }
}

pub(crate) fn decode_png_rgba8(bytes: &[u8]) -> Option<TextureData> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(
        png::Transformations::ALPHA | png::Transformations::EXPAND | png::Transformations::STRIP_16,
    );
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let raw = &buf[..info.buffer_size()];

    let rgba8 = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => raw
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => raw
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|c| [c[0], c[0], c[0], c[1]])
            .collect(),
        png::ColorType::Grayscale => raw.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return None,
    };

    Some(TextureData {
        width: info.width,
        height: info.height,
        rgba8,
    })
}
