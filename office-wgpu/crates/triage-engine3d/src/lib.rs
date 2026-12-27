#![forbid(unsafe_code)]

pub mod animation;
pub mod assets;
pub mod camera;
pub mod ecs;
pub mod gltf_loader;
pub mod light;
pub mod material;
pub mod picking;
pub mod renderer;
pub mod transform;

pub use hecs;

#[cfg(test)]
mod tests {
    use glam::{Quat, Vec3};

    use crate::animation::{
        AnimationClip, AnimationPlayer, Interpolation, KeyframeChannel, TrackOutput,
    };
    use crate::assets::MeshData;
    use crate::camera::OrbitCameraController;
    use crate::ecs::{EngineWorld, HierarchyError};
    use crate::gltf_loader::load_glb_bytes;
    use crate::light::PointLight;
    use crate::material::PbrMaterial;
    use crate::picking::{Aabb, PickCollider, Pickable, Ray, raycast_pick, raycast_pick_snapshots};
    use crate::renderer::OffscreenEngineRenderer;
    use crate::transform::{Children, GlobalTransform, LocalTransform, Parent};

    #[test]
    fn hierarchy_propagation_cycle_detection_and_recursive_despawn() {
        let mut engine = EngineWorld::new();
        let box_mesh = engine.assets.add_mesh(MeshData::unit_box());
        let mat = engine
            .assets
            .add_material(PbrMaterial::matte_srgb([0.8, 0.4, 0.2, 1.0]));

        let root = engine.spawn_mesh(LocalTransform::from_xyz(2.0, 0.0, 0.0), box_mesh, mat);
        let child = engine.spawn_mesh(LocalTransform::from_xyz(0.0, 1.5, 0.0), box_mesh, mat);
        let grandchild = engine.spawn_mesh(LocalTransform::from_xyz(1.0, 0.0, 0.0), box_mesh, mat);

        engine.set_parent(child, root).unwrap();
        engine.set_parent(grandchild, child).unwrap();

        assert_eq!(
            engine.set_parent(root, root),
            Err(HierarchyError::SelfParent)
        );
        assert_eq!(
            engine.set_parent(root, grandchild),
            Err(HierarchyError::CycleDetected)
        );

        engine.step(0.016);
        let gc_pos = engine
            .world
            .get::<&GlobalTransform>(grandchild)
            .unwrap()
            .translation();
        assert!((gc_pos - Vec3::new(3.0, 1.5, 0.0)).length() < 1e-4);

        assert!(engine.world.get::<&Parent>(child).is_ok());
        assert_eq!(engine.world.get::<&Children>(root).unwrap().0.len(), 1);

        engine.set_hovered(Some(root));
        assert!(
            engine
                .world
                .get::<&crate::picking::HoverHighlight>(root)
                .is_ok()
        );
        assert!(
            engine
                .world
                .get::<&crate::picking::HoverHighlight>(child)
                .is_ok()
        );
        assert!(
            engine
                .world
                .get::<&crate::picking::HoverHighlight>(grandchild)
                .is_ok()
        );
        engine.set_hovered(None);
        assert!(
            engine
                .world
                .get::<&crate::picking::HoverHighlight>(grandchild)
                .is_err()
        );

        engine.despawn_recursive(root);
        assert!(!engine.world.contains(root));
        assert!(!engine.world.contains(child));
        assert!(!engine.world.contains(grandchild));
    }

    #[test]
    fn obb_raycast_pick_and_priority_work_on_rotated_scaled_entities() {
        let mut engine = EngineWorld::new();
        let box_mesh = engine.assets.add_mesh(MeshData::unit_box());
        let mat = engine.assets.add_material(PbrMaterial::default());

        let wall = engine.spawn_mesh(
            LocalTransform::from_trs(
                Vec3::new(0.0, 1.0, -3.0),
                Quat::IDENTITY,
                Vec3::new(8.0, 4.0, 0.2),
            ),
            box_mesh,
            mat,
        );
        let _ = engine.world.insert(
            wall,
            (
                Pickable::new("wall"),
                PickCollider::new(Aabb::from_half_extents(Vec3::splat(0.5)), 0),
            ),
        );

        let pet = engine.spawn_mesh(
            LocalTransform::from_trs(
                Vec3::new(0.0, 0.5, -1.5),
                Quat::from_rotation_y(0.75),
                Vec3::new(0.4, 0.4, 0.6),
            ),
            box_mesh,
            mat,
        );
        let _ = engine.world.insert(
            pet,
            (
                Pickable::new("cat"),
                PickCollider::new(
                    Aabb::from_half_extents(Vec3::splat(0.5)).expand(Vec3::splat(0.35)),
                    10,
                ),
            ),
        );

        engine.step(0.016);

        let ray = Ray {
            origin: Vec3::new(0.0, 0.5, 4.0),
            dir: Vec3::NEG_Z,
        };
        let hit = raycast_pick(&engine.world, &ray).expect("ray should hit cat");
        assert_eq!(hit.id, "cat");
        assert_eq!(hit.entity, pet);
        assert!(hit.distance < 5.5);

        let snapshots = engine.snapshot_pickables();
        let snap_hit = raycast_pick_snapshots(&snapshots, &ray).expect("snapshot hit should work");
        assert_eq!(snap_hit.id, "cat");
        assert_eq!(snap_hit.entity, pet);

        engine.world.get::<&mut PickCollider>(pet).unwrap().enabled = false;
        let disabled_hit = raycast_pick(&engine.world, &ray).expect("ray should fall back to wall");
        assert_eq!(disabled_hit.id, "wall");
    }

    #[test]
    fn camera_focus_glides_and_cancels_on_orbit() {
        let mut cam = OrbitCameraController::default();
        let goal = Vec3::new(3.0, 1.0, -2.0);
        cam.set_focus(goal, 9.0);
        assert_eq!(cam.focus_goal(), Some((goal, 9.0)));

        let mut moved = false;
        for _ in 0..40 {
            if cam.step(0.05) {
                moved = true;
            }
        }
        assert!(moved);
        assert!((cam.target - goal).length() < 0.05);
        assert!((cam.distance - 9.0).abs() < 0.05);

        cam.set_focus(Vec3::ZERO, 12.0);
        cam.orbit(15.0, 0.0);
        assert_eq!(cam.focus_goal(), None);

        let ray = cam
            .screen_to_ray(400.0, 300.0, 800.0, 600.0)
            .expect("center screen ray should exist");
        assert!((ray.dir.length() - 1.0).abs() < 1e-4);
    }

    #[test]
    fn keyframe_animation_interpolates_translation_and_rotation() {
        let mut engine = EngineWorld::new();
        let target = engine.spawn_empty(LocalTransform::default());
        let clip = AnimationClip {
            name: "slide".to_string(),
            duration: 2.0,
            channels: vec![
                KeyframeChannel {
                    target,
                    times: vec![0.0, 2.0],
                    interpolation: Interpolation::Linear,
                    output: TrackOutput::Translation(vec![Vec3::ZERO, Vec3::new(4.0, 0.0, 0.0)]),
                },
                KeyframeChannel {
                    target,
                    times: vec![0.0, 2.0],
                    interpolation: Interpolation::Linear,
                    output: TrackOutput::Rotation(vec![
                        Quat::IDENTITY,
                        Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
                    ]),
                },
            ],
        };
        let player = engine.spawn_empty(LocalTransform::default());
        let _ = engine
            .world
            .insert_one(player, AnimationPlayer::new(clip, false));

        for _ in 0..10 {
            engine.step(0.1);
        }
        let pos = engine
            .world
            .get::<&GlobalTransform>(target)
            .unwrap()
            .translation();
        assert!((pos.x - 2.0).abs() < 0.05);
    }

    #[test]
    fn gltf_loader_parses_in_memory_glb_hierarchy_and_animation() {
        // Build a valid minimal glTF 2.0 GLB with 1 node, 1 triangle mesh, and 1 translation clip.
        let mut bin: Vec<u8> = Vec::new();
        // Positions: 3 * vec3<f32> = 36 bytes
        for v in [[0.0_f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            for f in v {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
        // Keyframe times: 2 * f32 = 8 bytes (offset 36)
        for t in [0.0_f32, 1.0_f32] {
            bin.extend_from_slice(&t.to_le_bytes());
        }
        // Keyframe translations: 2 * vec3<f32> = 24 bytes (offset 44)
        for v in [[0.0_f32, 0.0, 0.0], [0.0, 2.0, 0.0]] {
            for f in v {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }

        let json_str = format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0,"name":"tri"}}],"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}},"material":0}}]}}],"materials":[{{"pbrMetallicRoughness":{{"baseColorFactor":[0.2,0.8,0.6,1.0],"metallicFactor":0.5,"roughnessFactor":0.3}}}}],"animations":[{{"name":"rise","samplers":[{{"input":1,"output":2,"interpolation":"LINEAR"}}],"channels":[{{"sampler":0,"target":{{"node":0,"path":"translation"}}}}]}}],"buffers":[{{"byteLength":{}}}],"bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":36}},{{"buffer":0,"byteOffset":36,"byteLength":8}},{{"buffer":0,"byteOffset":44,"byteLength":24}}],"accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]}},{{"bufferView":1,"componentType":5126,"count":2,"type":"SCALAR","min":[0],"max":[1]}},{{"bufferView":2,"componentType":5126,"count":2,"type":"VEC3"}}]}}"#,
            bin.len()
        );
        let mut json_bytes = json_str.into_bytes();
        while !json_bytes.len().is_multiple_of(4) {
            json_bytes.push(b' ');
        }

        let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut glb = Vec::with_capacity(total_len);
        glb.extend_from_slice(&0x4654_6C67_u32.to_le_bytes()); // "glTF"
        glb.extend_from_slice(&2_u32.to_le_bytes());
        glb.extend_from_slice(&(total_len as u32).to_le_bytes());
        glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4E4F_534A_u32.to_le_bytes()); // "JSON"
        glb.extend_from_slice(&json_bytes);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004E_4942_u32.to_le_bytes()); // "BIN\0"
        glb.extend_from_slice(&bin);

        let mut engine = EngineWorld::new();
        let instance = load_glb_bytes(&mut engine, &glb).expect("glb should load");
        assert_eq!(instance.animations.len(), 1);
        assert!(instance.entities.len() >= 2);

        for _ in 0..5 {
            engine.step(0.1);
        }
        let moved = engine
            .world
            .get::<&GlobalTransform>(instance.entities[1])
            .unwrap()
            .translation();
        assert!(moved.y > 0.8);
    }

    #[test]
    fn offscreen_pbr_shadow_renderer_produces_shaded_frame() {
        let mut renderer = match OffscreenEngineRenderer::new(333, 222) {
            Ok(r) => r,
            Err(err) => {
                if matches!(
                    std::env::var("TRIAGE_REQUIRE_GPU").as_deref(),
                    Ok("1" | "true")
                ) {
                    panic!("TRIAGE_REQUIRE_GPU set but adapter acquisition failed: {err}");
                }
                eprintln!("skipping GPU test without adapter: {err}");
                return;
            }
        };
        assert_eq!(renderer.dimensions(), (333, 222));

        let mut engine = EngineWorld::new();
        let plane = engine.assets.add_mesh(MeshData::unit_plane());
        let cube = engine.assets.add_mesh(MeshData::unit_box());
        let sphere = engine.assets.add_mesh(MeshData::uv_sphere(16, 24));
        let floor_mat = engine
            .assets
            .add_material(PbrMaterial::matte_srgb([0.62, 0.45, 0.30, 1.0]));
        let metal_mat = engine
            .assets
            .add_material(PbrMaterial::metal_srgb([0.92, 0.74, 0.36, 1.0], 0.25));
        let accent_mat = engine
            .assets
            .add_material(PbrMaterial::satin_srgb([0.28, 0.72, 0.68, 1.0], 0.45));

        engine.spawn_mesh(
            LocalTransform::from_xyz(0.0, 0.0, 0.0).with_scale(Vec3::new(12.0, 1.0, 12.0)),
            plane,
            floor_mat,
        );
        let hovered = engine.spawn_mesh(
            LocalTransform::from_xyz(0.0, 0.65, 0.0).with_scale(Vec3::new(1.3, 1.3, 1.3)),
            cube,
            accent_mat,
        );
        engine.set_hovered(Some(hovered));
        engine.spawn_mesh(
            LocalTransform::from_xyz(-2.0, 0.8, 0.6).with_scale(Vec3::splat(1.4)),
            sphere,
            metal_mat,
        );
        let light = engine.spawn_empty(LocalTransform::from_xyz(1.5, 2.2, 1.5));
        let _ = engine.world.insert_one(light, PointLight::default());
        engine.step(0.016);

        let cam = OrbitCameraController::default();
        let mut pixels = Vec::new();
        renderer.render_frame(&engine, &cam, &mut pixels).unwrap();
        assert_eq!(pixels.len(), 333 * 222 * 4);
        let chunks = pixels.as_chunks::<4>().0;
        assert!(chunks.iter().all(|px| px[3] == 255));
        let unique_colors: std::collections::HashSet<[u8; 3]> =
            chunks.iter().map(|px| [px[0], px[1], px[2]]).collect();
        assert!(
            unique_colors.len() > 8,
            "expected varied shaded colors, saw {} unique colors",
            unique_colors.len()
        );
        assert!(
            chunks
                .iter()
                .any(|px| px[0] > 20 || px[1] > 20 || px[2] > 20)
        );
    }

    #[test]
    fn non_finite_inputs_do_not_poison_camera_world_or_picking() {
        let mut cam = OrbitCameraController::default();
        let initial_yaw = cam.yaw;
        let initial_dist = cam.distance;
        cam.orbit(f32::NAN, 10.0);
        cam.orbit(10.0, f32::INFINITY);
        cam.zoom(f32::NEG_INFINITY);
        cam.set_focus(Vec3::new(f32::NAN, 0.0, 0.0), 8.0);
        cam.set_focus(Vec3::ZERO, f32::NAN);
        assert_eq!(cam.yaw, initial_yaw);
        assert_eq!(cam.distance, initial_dist);
        assert!(cam.focus_goal().is_none());
        assert!(
            !cam.view_proj(f32::NAN)
                .to_cols_array()
                .iter()
                .any(|v| v.is_nan())
        );

        let box_aabb = crate::picking::Aabb::from_half_extents(Vec3::ONE);
        let bad_ray = crate::picking::Ray {
            origin: Vec3::new(f32::NAN, 0.0, 5.0),
            dir: Vec3::NEG_Z,
        };
        assert!(box_aabb.intersect_ray(&bad_ray).is_none());

        let mut world = EngineWorld::new();
        assert!(!world.step(f32::NAN));
        assert!(cam.project_point(Vec3::ZERO, f32::NAN, 600.0).is_none());
        assert!(cam.project_point(Vec3::NAN, 800.0, 600.0).is_none());
        assert!(
            cam.screen_to_ray(10.0, 10.0, f32::INFINITY, 600.0)
                .is_none()
        );
        assert!(cam.screen_to_ray(f32::NAN, 10.0, 800.0, 600.0).is_none());
    }

    #[test]
    fn decode_16bit_png_strips_to_rgba8() {
        let mut png_bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png_bytes, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Sixteen);
            let mut writer = encoder.write_header().unwrap();
            writer
                .write_image_data(&[0xff, 0x00, 0x80, 0x00, 0x40, 0x00, 0xff, 0xff])
                .unwrap();
        }
        let tex = crate::gltf_loader::decode_png_rgba8(&png_bytes).expect("16-bit PNG decodes");
        assert_eq!(tex.width, 1);
        assert_eq!(tex.height, 1);
        assert_eq!(tex.rgba8, vec![0xff, 0x80, 0x40, 0xff]);
    }

    #[test]
    fn primitive_meshes_have_outward_ccw_winding() {
        for (name, mesh) in [
            ("box", MeshData::unit_box()),
            ("plane", MeshData::unit_plane()),
            ("cylinder", MeshData::unit_cylinder(16)),
            ("sphere", MeshData::uv_sphere(12, 20)),
        ] {
            for (idx, tri) in mesh.indices.as_chunks::<3>().0.iter().enumerate() {
                let v0 = mesh.vertices[tri[0] as usize];
                let v1 = mesh.vertices[tri[1] as usize];
                let v2 = mesh.vertices[tri[2] as usize];
                let p0 = Vec3::from_array(v0.position);
                let p1 = Vec3::from_array(v1.position);
                let p2 = Vec3::from_array(v2.position);
                let cross = (p1 - p0).cross(p2 - p0);
                if cross.length_squared() < 1e-8 {
                    continue;
                }
                let avg_normal = (Vec3::from_array(v0.normal)
                    + Vec3::from_array(v1.normal)
                    + Vec3::from_array(v2.normal))
                .normalize_or_zero();
                assert!(
                    cross.dot(avg_normal) > 0.0,
                    "{name} tri {idx}: triangle winding points inward: p0={p0:?} p1={p1:?} p2={p2:?} cross={cross:?}, normal={avg_normal:?}"
                );
            }
        }
    }
}
