use std::env;
use std::fs::File;
use std::io::BufWriter;

use glam::{Quat, Vec3};
use triage_engine3d::assets::MeshData;
use triage_engine3d::camera::OrbitCameraController;
use triage_engine3d::ecs::EngineWorld;
use triage_engine3d::light::PointLight;
use triage_engine3d::material::PbrMaterial;
use triage_engine3d::renderer::OffscreenEngineRenderer;
use triage_engine3d::transform::LocalTransform;

fn main() {
    let out_path = env::args()
        .nth(1)
        .unwrap_or_else(|| "engine3d_preview.png".to_string());

    let mut engine = EngineWorld::new();
    let plane = engine.assets.add_mesh(MeshData::unit_plane());
    let box_mesh = engine.assets.add_mesh(MeshData::unit_box());
    let sphere_mesh = engine.assets.add_mesh(MeshData::uv_sphere(20, 32));
    let cyl_mesh = engine.assets.add_mesh(MeshData::unit_cylinder(20));

    let floor_mat = engine
        .assets
        .add_material(PbrMaterial::matte_srgb([0.58, 0.41, 0.27, 1.0]));
    let brass_mat = engine
        .assets
        .add_material(PbrMaterial::metal_srgb([0.94, 0.76, 0.36, 1.0], 0.22));
    let teal_mat = engine
        .assets
        .add_material(PbrMaterial::satin_srgb([0.24, 0.68, 0.64, 1.0], 0.42));
    let terra_mat = engine
        .assets
        .add_material(PbrMaterial::matte_srgb([0.82, 0.38, 0.28, 1.0]));
    let glow_mat = engine
        .assets
        .add_material(PbrMaterial::emissive_srgb([1.0, 0.86, 0.48, 1.0], 1.8));

    engine.spawn_mesh(
        LocalTransform::from_xyz(0.0, 0.0, 0.0).with_scale(Vec3::new(14.0, 1.0, 14.0)),
        plane,
        floor_mat,
    );

    let ped = engine.spawn_mesh(
        LocalTransform::from_xyz(0.0, 0.6, 0.0)
            .with_rotation(Quat::from_rotation_y(0.4))
            .with_scale(Vec3::new(1.2, 1.2, 1.2)),
        box_mesh,
        teal_mat,
    );
    engine.set_hovered(Some(ped));

    let crown = engine.spawn_mesh(
        LocalTransform::from_xyz(0.0, 0.82, 0.0)
            .with_rotation(Quat::from_rotation_y(0.7))
            .with_scale(Vec3::new(0.42, 0.42, 0.42)),
        box_mesh,
        glow_mat,
    );
    let _ = engine.set_parent(crown, ped);

    engine.spawn_mesh(
        LocalTransform::from_xyz(-2.1, 0.85, 0.6).with_scale(Vec3::splat(1.7)),
        sphere_mesh,
        brass_mat,
    );
    engine.spawn_mesh(
        LocalTransform::from_xyz(2.1, 0.75, -0.8).with_scale(Vec3::new(1.1, 1.5, 1.1)),
        cyl_mesh,
        terra_mat,
    );

    let pt = engine.spawn_empty(LocalTransform::from_xyz(1.2, 2.6, 1.4));
    let _ = engine.world.insert_one(
        pt,
        PointLight {
            color: [1.0, 0.85, 0.58],
            intensity: 3.4,
            range: 9.0,
            enabled: true,
        },
    );
    engine.step(0.016);

    let mut cam = OrbitCameraController::default();
    cam.set_focus(Vec3::new(0.0, 0.7, 0.0), 8.2);
    for _ in 0..40 {
        cam.step(0.05);
    }

    let mut renderer = OffscreenEngineRenderer::new(1280, 720).expect("init offscreen renderer");
    let mut bgra = Vec::new();
    renderer
        .render_frame(&engine, &cam, &mut bgra)
        .expect("render preview frame");

    let mut rgba = Vec::with_capacity(bgra.len());
    for px in bgra.as_chunks::<4>().0 {
        rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }

    let file = File::create(&out_path).expect("create output png");
    let mut encoder = png::Encoder::new(BufWriter::new(file), 1280, 720);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("write png header");
    writer.write_image_data(&rgba).expect("write png data");
    println!("Wrote {out_path}");
}
