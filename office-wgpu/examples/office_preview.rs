use std::env;
use std::fs::File;
use std::io::BufWriter;

use triage_office_wgpu::camera::OrbitCamera;
use triage_office_wgpu::office_scene::OfficeSceneGraph;
use triage_office_wgpu::renderer::OffscreenWgpuRenderer;
use triage_office_wgpu::scene::{
    DeskInput, OfficeSceneInput, OfficeWorld, ResidentInput, SkyPhase, ToolKind, WeatherKind,
    WorkerMood,
};

fn build_demo_desks() -> Vec<DeskInput> {
    vec![
        DeskInput {
            session_id: "s-lead".to_string(),
            label: "triage / engine3d".to_string(),
            agent_kind: Some("antigravity".to_string()),
            mood: WorkerMood::Typing,
            tool_kind: ToolKind::Edit,
            bubble_text: Some("office_scene.rs".to_string()),
            status_line: Some("48% ctx".to_string()),
            context_fill: 0.48,
            monitor_count: 3,
            active_subagents: vec!["researcher".to_string()],
            desk_x: 0.44,
            desk_y: 0.48,
            worker_x: 0.44,
            worker_y: 0.55,
            is_selected: true,
        },
        DeskInput {
            session_id: "s-review".to_string(),
            label: "triage / review".to_string(),
            agent_kind: Some("claude".to_string()),
            mood: WorkerMood::WaitingApproval,
            tool_kind: ToolKind::Execute,
            bubble_text: Some("cargo test".to_string()),
            status_line: Some("Waiting".to_string()),
            context_fill: 0.86,
            monitor_count: 2,
            active_subagents: vec![],
            desk_x: 0.68,
            desk_y: 0.46,
            worker_x: 0.28,
            worker_y: 0.66,
            is_selected: false,
        },
        DeskInput {
            session_id: "s-nap".to_string(),
            label: "triage / docs".to_string(),
            agent_kind: Some("codex".to_string()),
            mood: WorkerMood::Napping,
            tool_kind: ToolKind::Read,
            bubble_text: None,
            status_line: Some("Idle".to_string()),
            context_fill: 0.22,
            monitor_count: 1,
            active_subagents: vec![],
            desk_x: 0.60,
            desk_y: 0.72,
            worker_x: 0.60,
            worker_y: 0.79,
            is_selected: false,
        },
    ]
}

fn render_to_png(
    renderer: &mut OffscreenWgpuRenderer,
    sky_phase: SkyPhase,
    weather: WeatherKind,
    lights_on: bool,
    out_path: &str,
) {
    let mut world = OfficeWorld::default();
    world.apply_input(OfficeSceneInput {
        sky_phase,
        weather,
        show_ambient_life: true,
        waiting_approvals: 1,
        active_agents: 2,
        lights_on,
        door_open: true,
        cat_pet_seq: 1,
        cafe_brew_seq: 1,
        desks: build_demo_desks(),
        residents: vec![ResidentInput {
            id: "r1".to_string(),
            name: "Nova".to_string(),
            color: 0xff7fd1c7,
            x: 0.76,
            y: 0.62,
        }],
        ..Default::default()
    });
    for _ in 0..25 {
        world.step(0.05);
    }

    let mut scene = OfficeSceneGraph::new();
    scene.sync(&world, 0.05);
    let cam = OrbitCamera::default();
    let mut bgra = Vec::new();
    renderer
        .render_frame(&scene, &cam, &mut bgra)
        .expect("render preview frame");

    let mut rgba = Vec::with_capacity(bgra.len());
    for px in bgra.as_chunks::<4>().0 {
        rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }

    let file = File::create(out_path).expect("create output png");
    let mut encoder = png::Encoder::new(BufWriter::new(file), 1280, 720);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("write png header");
    writer.write_image_data(&rgba).expect("write png data");
    println!("Wrote {out_path}");
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let day_path = args
        .get(1)
        .map(String::as_str)
        .unwrap_or("office_m2_day.png");
    let night_path = args
        .get(2)
        .map(String::as_str)
        .unwrap_or("office_m2_night.png");

    let mut renderer = OffscreenWgpuRenderer::new(1280, 720).expect("init offscreen renderer");
    render_to_png(
        &mut renderer,
        SkyPhase::Day,
        WeatherKind::Clear,
        true,
        day_path,
    );
    render_to_png(
        &mut renderer,
        SkyPhase::Night,
        WeatherKind::Rain,
        true,
        night_path,
    );
}
