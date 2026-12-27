#![forbid(unsafe_code)]

use bytemuck::{Pod, Zeroable};
use glam::{Mat3, Vec3};

use crate::scene::{DeskEntity, OfficeWorld, SkyPhase, ToolKind, WorkerMood, floor_to_world};

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub color: [f32; 4],
    pub emissive: f32,
}

#[derive(Debug, Default)]
pub struct OfficeMeshData {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
}

impl OfficeMeshData {
    pub fn clear(&mut self) {
        self.vertices.clear();
        self.indices.clear();
    }

    pub fn add_box(&mut self, center: Vec3, half_extents: Vec3, color: [f32; 4], emissive: f32) {
        self.add_box_yaw(center, half_extents, 0.0, color, emissive);
    }

    pub fn add_box_yaw(
        &mut self,
        center: Vec3,
        half_extents: Vec3,
        yaw: f32,
        color: [f32; 4],
        emissive: f32,
    ) {
        let rot = Mat3::from_rotation_y(yaw);
        let hx = half_extents.x;
        let hy = half_extents.y;
        let hz = half_extents.z;

        // 6 faces in outward CCW order.
        let faces: [([Vec3; 4], Vec3); 6] = [
            // +Y top
            (
                [
                    Vec3::new(-hx, hy, hz),
                    Vec3::new(hx, hy, hz),
                    Vec3::new(hx, hy, -hz),
                    Vec3::new(-hx, hy, -hz),
                ],
                Vec3::Y,
            ),
            // -Y bottom
            (
                [
                    Vec3::new(-hx, -hy, -hz),
                    Vec3::new(hx, -hy, -hz),
                    Vec3::new(hx, -hy, hz),
                    Vec3::new(-hx, -hy, hz),
                ],
                Vec3::NEG_Y,
            ),
            // +Z front
            (
                [
                    Vec3::new(-hx, -hy, hz),
                    Vec3::new(hx, -hy, hz),
                    Vec3::new(hx, hy, hz),
                    Vec3::new(-hx, hy, hz),
                ],
                Vec3::Z,
            ),
            // -Z back
            (
                [
                    Vec3::new(hx, -hy, -hz),
                    Vec3::new(-hx, -hy, -hz),
                    Vec3::new(-hx, hy, -hz),
                    Vec3::new(hx, hy, -hz),
                ],
                Vec3::NEG_Z,
            ),
            // +X right
            (
                [
                    Vec3::new(hx, -hy, hz),
                    Vec3::new(hx, -hy, -hz),
                    Vec3::new(hx, hy, -hz),
                    Vec3::new(hx, hy, hz),
                ],
                Vec3::X,
            ),
            // -X left
            (
                [
                    Vec3::new(-hx, -hy, -hz),
                    Vec3::new(-hx, -hy, hz),
                    Vec3::new(-hx, hy, hz),
                    Vec3::new(-hx, hy, -hz),
                ],
                Vec3::NEG_X,
            ),
        ];

        for (corners, local_n) in faces {
            let base = self.vertices.len() as u32;
            let n = (rot * local_n).normalize().to_array();
            for c in corners {
                let p = (center + rot * c).to_array();
                self.vertices.push(Vertex {
                    position: p,
                    normal: n,
                    color,
                    emissive,
                });
            }
            self.indices
                .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
    }

    pub fn add_cylinder_y(
        &mut self,
        center: Vec3,
        radius: f32,
        height: f32,
        segments: u32,
        color: [f32; 4],
        emissive: f32,
    ) {
        let half_h = height * 0.5;
        let segs = segments.max(6);
        let tau = std::f32::consts::TAU;

        // Side quads.
        for i in 0..segs {
            let a0 = (i as f32 / segs as f32) * tau;
            let a1 = ((i + 1) as f32 / segs as f32) * tau;
            let (s0, c0) = a0.sin_cos();
            let (s1, c1) = a1.sin_cos();
            let mid = ((a0 + a1) * 0.5).sin_cos();
            let normal = [mid.1, 0.0, mid.0];
            let base = self.vertices.len() as u32;
            for p in [
                center + Vec3::new(c0 * radius, -half_h, s0 * radius),
                center + Vec3::new(c1 * radius, -half_h, s1 * radius),
                center + Vec3::new(c1 * radius, half_h, s1 * radius),
                center + Vec3::new(c0 * radius, half_h, s0 * radius),
            ] {
                self.vertices.push(Vertex {
                    position: p.to_array(),
                    normal,
                    color,
                    emissive,
                });
            }
            self.indices
                .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }

        // Top cap fan.
        let top_center_idx = self.vertices.len() as u32;
        self.vertices.push(Vertex {
            position: (center + Vec3::new(0.0, half_h, 0.0)).to_array(),
            normal: [0.0, 1.0, 0.0],
            color,
            emissive,
        });
        for i in 0..=segs {
            let a = (i as f32 / segs as f32) * tau;
            let (s, c) = a.sin_cos();
            self.vertices.push(Vertex {
                position: (center + Vec3::new(c * radius, half_h, s * radius)).to_array(),
                normal: [0.0, 1.0, 0.0],
                color,
                emissive,
            });
        }
        for i in 0..segs {
            self.indices.extend_from_slice(&[
                top_center_idx,
                top_center_idx + 1 + i,
                top_center_idx + 2 + i,
            ]);
        }
    }
}

pub fn build_office_mesh(world: &OfficeWorld, out: &mut OfficeMeshData) {
    out.clear();

    // Floor slab + grid inlays.
    out.add_box(
        Vec3::new(0.0, -0.15, 0.2),
        Vec3::new(7.4, 0.15, 5.6),
        [0.085, 0.115, 0.125, 1.0],
        0.0,
    );
    for gx in -6..=6 {
        out.add_box(
            Vec3::new(gx as f32 * 1.1, 0.004, 0.2),
            Vec3::new(0.015, 0.004, 5.5),
            [0.12, 0.16, 0.175, 1.0],
            0.0,
        );
    }
    for gz in -4..=4 {
        out.add_box(
            Vec3::new(0.0, 0.004, gz as f32 * 1.1 + 0.2),
            Vec3::new(7.3, 0.004, 0.015),
            [0.12, 0.16, 0.175, 1.0],
            0.0,
        );
    }

    // Cutaway back wall (-Z) and left wall (-X).
    out.add_box(
        Vec3::new(0.0, 1.9, -5.5),
        Vec3::new(7.55, 2.0, 0.16),
        [0.13, 0.17, 0.185, 1.0],
        0.0,
    );
    out.add_box(
        Vec3::new(-7.4, 1.9, 0.2),
        Vec3::new(0.16, 2.0, 5.85),
        [0.115, 0.155, 0.17, 1.0],
        0.0,
    );
    // Baseboards.
    out.add_box(
        Vec3::new(0.0, 0.12, -5.33),
        Vec3::new(7.35, 0.12, 0.03),
        [0.20, 0.26, 0.28, 1.0],
        0.0,
    );
    out.add_box(
        Vec3::new(-7.23, 0.12, 0.2),
        Vec3::new(0.03, 0.12, 5.55),
        [0.20, 0.26, 0.28, 1.0],
        0.0,
    );

    // Sky window on back wall.
    let sky_color = match world.sky_phase {
        SkyPhase::Dawn => [0.55, 0.42, 0.56, 1.0],
        SkyPhase::Day => [0.35, 0.62, 0.85, 1.0],
        SkyPhase::Sunset => [0.80, 0.45, 0.34, 1.0],
        SkyPhase::Night => [0.09, 0.15, 0.29, 1.0],
    };
    out.add_box(
        Vec3::new(-2.8, 2.35, -5.32),
        Vec3::new(2.6, 0.98, 0.05),
        [0.24, 0.31, 0.34, 1.0],
        0.0,
    );
    out.add_box(
        Vec3::new(-2.8, 2.35, -5.29),
        Vec3::new(2.44, 0.85, 0.03),
        sky_color,
        0.48,
    );
    for mx in [-3.65_f32, -1.95] {
        out.add_box(
            Vec3::new(mx, 2.35, -5.26),
            Vec3::new(0.04, 0.86, 0.03),
            [0.21, 0.27, 0.29, 1.0],
            0.0,
        );
    }

    // Framed whiteboard on right half of back wall + colored 3D sticky notes.
    out.add_box(
        Vec3::new(3.2, 2.3, -5.32),
        Vec3::new(2.55, 1.0, 0.05),
        [0.29, 0.37, 0.39, 1.0],
        0.0,
    );
    out.add_box(
        Vec3::new(3.2, 2.3, -5.29),
        Vec3::new(2.42, 0.88, 0.03),
        [0.14, 0.20, 0.22, 1.0],
        0.08,
    );
    let sticky_palette = [
        [1.0, 0.78, 0.34, 1.0],
        [0.50, 0.82, 0.78, 1.0],
        [0.37, 0.83, 0.55, 1.0],
        [0.95, 0.61, 0.64, 1.0],
        [0.62, 0.77, 1.0, 1.0],
    ];
    let sticky_count = 3 + (world.desks.len().min(6));
    for i in 0..sticky_count {
        let sx = 1.25 + (i as f32) * 0.44;
        let sy = 1.72 + if i % 2 == 0 { 0.0 } else { 0.14 };
        out.add_box(
            Vec3::new(sx, sy, -5.25),
            Vec3::new(0.14, 0.12, 0.02),
            sticky_palette[i % sticky_palette.len()],
            0.15,
        );
    }

    // Coffee bar in upper-right corner.
    let cafe_pos = Vec3::new(5.5, 0.0, -3.5);
    out.add_box(
        cafe_pos + Vec3::new(0.0, 0.45, 0.0),
        Vec3::new(1.1, 0.45, 0.55),
        [0.24, 0.19, 0.16, 1.0],
        0.0,
    );
    out.add_box(
        cafe_pos + Vec3::new(-0.35, 1.12, 0.0),
        Vec3::new(0.28, 0.24, 0.26),
        [0.36, 0.41, 0.43, 1.0],
        0.0,
    );
    out.add_box(
        cafe_pos + Vec3::new(0.35, 0.98, 0.05),
        Vec3::new(0.09, 0.09, 0.09),
        [0.92, 0.95, 0.96, 1.0],
        0.0,
    );

    // Potted plants.
    add_plant(out, Vec3::new(-6.4, 0.0, -4.5), 1.0);
    add_plant(out, Vec3::new(6.6, 0.0, -1.8), 0.9);
    add_plant(out, Vec3::new(-6.4, 0.0, 4.4), 0.85);

    // Approval lounge (rug + sofa + coffee table + Human Host).
    let lounge_highlight = if world.waiting_approvals > 0 {
        0.35
    } else {
        0.0
    };
    out.add_box(
        Vec3::new(-4.5, 0.015, 2.0),
        Vec3::new(2.1, 0.015, 2.35),
        if world.waiting_approvals > 0 {
            [0.22, 0.22, 0.16, 1.0]
        } else {
            [0.12, 0.18, 0.20, 1.0]
        },
        lounge_highlight * 0.4,
    );
    // Sofa base & back.
    out.add_box(
        Vec3::new(-5.7, 0.28, 2.0),
        Vec3::new(0.65, 0.28, 1.35),
        [0.17, 0.28, 0.31, 1.0],
        0.0,
    );
    out.add_box(
        Vec3::new(-6.18, 0.62, 2.0),
        Vec3::new(0.20, 0.38, 1.35),
        [0.22, 0.35, 0.39, 1.0],
        0.0,
    );
    // Human host sitting at sofa.
    add_character(
        out,
        Vec3::new(-5.35, 0.22, 1.85),
        std::f32::consts::FRAC_PI_2,
        [0.50, 0.82, 0.78, 1.0],
        WorkerMood::Completed,
        0.0,
        false,
        1.0,
    );

    if world.show_ambient_life {
        add_office_cat(out, world.cat_world_position(), world.elapsed);
        for (i, res) in world.residents.iter().enumerate() {
            let sway = (world.elapsed * 0.9 + i as f32 * 2.1).sin() * 0.45;
            let pos = floor_to_world(res.x, res.y, 0.0) + Vec3::new(sway, 0.0, 0.0);
            add_character(
                out,
                pos,
                0.2,
                rgba_from_u32(res.color),
                WorkerMood::Completed,
                world.elapsed + i as f32,
                false,
                0.85,
            );
        }
    }

    // Dynamic desks + lead workers + subagents.
    for desk in &world.desks {
        add_desk_station(out, desk, world.elapsed);
    }
}

fn add_plant(out: &mut OfficeMeshData, base: Vec3, scale: f32) {
    out.add_cylinder_y(
        base + Vec3::new(0.0, 0.24 * scale, 0.0),
        0.26 * scale,
        0.48 * scale,
        10,
        [0.56, 0.35, 0.24, 1.0],
        0.0,
    );
    for (ox, oy, oz) in [
        (-0.18, 0.68, 0.08),
        (0.18, 0.64, -0.08),
        (0.0, 0.84, 0.12),
        (0.04, 0.74, -0.18),
    ] {
        out.add_box_yaw(
            base + Vec3::new(ox * scale, oy * scale, oz * scale),
            Vec3::splat(0.22 * scale),
            ox * 2.5,
            [0.24, 0.56, 0.38, 1.0],
            0.0,
        );
    }
}

fn add_office_cat(out: &mut OfficeMeshData, pos: Vec3, elapsed: f32) {
    let bob = (elapsed * 5.0).sin().abs() * 0.04;
    let cat_color = [0.91, 0.61, 0.33, 1.0];
    out.add_box(
        pos + Vec3::new(0.0, 0.16 + bob, 0.0),
        Vec3::new(0.24, 0.13, 0.14),
        cat_color,
        0.0,
    );
    out.add_box(
        pos + Vec3::new(0.22, 0.27 + bob, 0.0),
        Vec3::new(0.12, 0.11, 0.12),
        cat_color,
        0.0,
    );
    // Ears.
    out.add_box(
        pos + Vec3::new(0.24, 0.40 + bob, -0.07),
        Vec3::new(0.03, 0.05, 0.03),
        cat_color,
        0.0,
    );
    out.add_box(
        pos + Vec3::new(0.24, 0.40 + bob, 0.07),
        Vec3::new(0.03, 0.05, 0.03),
        cat_color,
        0.0,
    );
    // Tail.
    let wag = (elapsed * 4.5).sin() * 0.45;
    out.add_box_yaw(
        pos + Vec3::new(-0.28, 0.26 + bob, wag * 0.15),
        Vec3::new(0.14, 0.035, 0.035),
        wag,
        cat_color,
        0.0,
    );
}

fn add_desk_station(out: &mut OfficeMeshData, desk: &DeskEntity, elapsed: f32) {
    let c = desk.desk_world;
    let is_waiting = desk.data.mood == WorkerMood::WaitingApproval;
    let is_selected = desk.data.is_selected;

    // Selection or waiting floor halo pad.
    if is_selected || is_waiting {
        let pulse = 0.45 + 0.35 * (elapsed * 4.0).sin().abs();
        let pad_color = if is_selected {
            [0.50, 0.82, 0.78, 1.0]
        } else {
            [1.0, 0.78, 0.34, 1.0]
        };
        out.add_box(
            c + Vec3::new(0.0, 0.015, 0.12),
            Vec3::new(1.18, 0.015, 0.82),
            pad_color,
            pulse,
        );
    }

    // Wooden desk top + 4 legs.
    out.add_box(
        c + Vec3::new(0.0, 0.74, 0.0),
        Vec3::new(1.02, 0.05, 0.56),
        [0.31, 0.23, 0.18, 1.0],
        0.0,
    );
    for (lx, lz) in [(-0.92, -0.46), (0.92, -0.46), (-0.92, 0.46), (0.92, 0.46)] {
        out.add_box(
            c + Vec3::new(lx, 0.36, lz),
            Vec3::new(0.05, 0.36, 0.05),
            [0.20, 0.16, 0.14, 1.0],
            0.0,
        );
    }

    // Context meter bar along front bevel of the desk.
    let fill = desk.data.context_fill.clamp(0.0, 1.0);
    out.add_box(
        c + Vec3::new(0.0, 0.74, 0.57),
        Vec3::new(0.86, 0.025, 0.02),
        [0.14, 0.18, 0.20, 1.0],
        0.0,
    );
    if fill > 0.01 {
        let bar_color = if fill > 0.85 {
            [1.0, 0.78, 0.34, 1.0]
        } else {
            [0.50, 0.82, 0.78, 1.0]
        };
        let half_w = 0.84 * fill;
        out.add_box(
            c + Vec3::new(-(0.84 - half_w), 0.74, 0.59),
            Vec3::new(half_w, 0.024, 0.018),
            bar_color,
            0.45,
        );
    }

    // Desk lamp.
    out.add_box(
        c + Vec3::new(-0.78, 0.90, -0.25),
        Vec3::new(0.04, 0.12, 0.04),
        [0.24, 0.28, 0.30, 1.0],
        0.0,
    );
    out.add_box(
        c + Vec3::new(-0.74, 1.03, -0.22),
        Vec3::new(0.10, 0.05, 0.10),
        [1.0, 0.84, 0.48, 1.0],
        0.75,
    );

    // Monitors (1 to 3 based on context usage).
    let screen_color = tool_screen_color(desk.data.tool_kind, desk.data.mood);
    let screen_emissive = match desk.data.mood {
        WorkerMood::Napping => 0.12,
        WorkerMood::ErrorSpark => 0.95,
        _ => 0.78,
    };
    let monitor_layouts: &[(f32, f32)] = match desk.data.monitor_count {
        3 => &[(-0.46, 0.24), (0.04, 0.0), (0.54, -0.24)],
        2 => &[(-0.26, 0.14), (0.30, -0.14)],
        _ => &[(0.04, 0.0)],
    };
    for &(mx, yaw) in monitor_layouts {
        let base = c + Vec3::new(mx, 0.98, -0.26);
        out.add_box_yaw(
            base + Vec3::new(0.0, -0.14, 0.0),
            Vec3::new(0.04, 0.08, 0.04),
            yaw,
            [0.14, 0.18, 0.20, 1.0],
            0.0,
        );
        out.add_box_yaw(
            base,
            Vec3::new(0.24, 0.16, 0.03),
            yaw,
            [0.09, 0.12, 0.14, 1.0],
            0.0,
        );
        out.add_box_yaw(
            base + Vec3::new(0.0, 0.0, 0.025),
            Vec3::new(0.21, 0.13, 0.015),
            yaw,
            screen_color,
            screen_emissive,
        );
    }

    // Chair behind/in front of desk.
    out.add_box(
        c + Vec3::new(0.0, 0.44, 0.74),
        Vec3::new(0.26, 0.05, 0.26),
        [0.18, 0.23, 0.25, 1.0],
        0.0,
    );
    out.add_box(
        c + Vec3::new(0.0, 0.76, 0.98),
        Vec3::new(0.24, 0.28, 0.05),
        [0.21, 0.27, 0.29, 1.0],
        0.0,
    );

    // Lead character.
    let facing_yaw = if is_waiting {
        -1.25
    } else {
        std::f32::consts::PI
    };
    add_character(
        out,
        desk.current_worker_world,
        facing_yaw,
        agent_shirt_color(desk.data.agent_kind.as_deref()),
        desk.data.mood,
        elapsed + c.x,
        is_selected,
        1.0,
    );

    // Floating alert diamond above waiting-approval characters.
    if is_waiting {
        let bounce = (elapsed * 5.0).sin().abs() * 0.14;
        out.add_box_yaw(
            desk.current_worker_world + Vec3::new(0.0, 1.75 + bounce, 0.0),
            Vec3::new(0.11, 0.15, 0.11),
            elapsed * 2.2,
            [1.0, 0.78, 0.34, 1.0],
            0.9,
        );
    }

    // Subagent helper mini-characters + mini laptops beside desk.
    for (idx, _) in desk.data.active_subagents.iter().take(3).enumerate() {
        let helper_pos = c + Vec3::new(1.18 + (idx as f32) * 0.42, 0.0, 0.42);
        add_character(
            out,
            helper_pos,
            std::f32::consts::PI,
            [1.0, 0.78, 0.34, 1.0],
            WorkerMood::Typing,
            elapsed + idx as f32,
            false,
            0.66,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn add_character(
    out: &mut OfficeMeshData,
    pos: Vec3,
    yaw: f32,
    shirt_color: [f32; 4],
    mood: WorkerMood,
    anim_t: f32,
    selected: bool,
    scale: f32,
) {
    let bob = match mood {
        WorkerMood::Typing | WorkerMood::Thinking => (anim_t * 9.0).sin().abs() * 0.05 * scale,
        WorkerMood::WaitingApproval => (anim_t * 4.0).sin().abs() * 0.06 * scale,
        _ => 0.0,
    };
    let head_drop = if mood == WorkerMood::Napping {
        -0.10 * scale
    } else {
        0.0
    };

    if selected {
        out.add_box(
            pos + Vec3::new(0.0, 0.02, 0.0),
            Vec3::new(0.38 * scale, 0.02, 0.38 * scale),
            [0.50, 0.82, 0.78, 1.0],
            0.55,
        );
    }

    // Legs.
    out.add_box_yaw(
        pos + Vec3::new(0.0, 0.20 * scale, 0.0),
        Vec3::new(0.16 * scale, 0.20 * scale, 0.13 * scale),
        yaw,
        [0.14, 0.18, 0.22, 1.0],
        0.0,
    );
    // Torso.
    out.add_box_yaw(
        pos + Vec3::new(0.0, 0.56 * scale + bob, 0.0),
        Vec3::new(0.22 * scale, 0.22 * scale, 0.15 * scale),
        yaw,
        shirt_color,
        0.05,
    );
    // Head.
    out.add_box_yaw(
        pos + Vec3::new(0.0, 0.96 * scale + bob + head_drop, 0.0),
        Vec3::splat(0.19 * scale),
        yaw,
        [0.95, 0.80, 0.68, 1.0],
        0.0,
    );
}

fn agent_shirt_color(kind: Option<&str>) -> [f32; 4] {
    match kind.map(str::to_ascii_lowercase).as_deref() {
        Some("claude") => [0.91, 0.57, 0.35, 1.0],
        Some("codex") => [0.37, 0.83, 0.55, 1.0],
        Some("antigravity") => [0.50, 0.82, 0.78, 1.0],
        Some("muse") => [0.81, 0.66, 1.0, 1.0],
        Some("grok") => [0.61, 0.69, 0.70, 1.0],
        _ => [0.50, 0.82, 0.78, 1.0],
    }
}

fn tool_screen_color(tool: ToolKind, mood: WorkerMood) -> [f32; 4] {
    match mood {
        WorkerMood::ErrorSpark => return [1.0, 0.48, 0.45, 1.0],
        WorkerMood::WaitingApproval => return [1.0, 0.78, 0.34, 1.0],
        WorkerMood::Napping => return [0.18, 0.24, 0.26, 1.0],
        _ => {}
    }
    match tool {
        ToolKind::Read => [0.50, 0.82, 0.78, 1.0],
        ToolKind::Edit => [0.37, 0.83, 0.55, 1.0],
        ToolKind::Execute => [1.0, 0.78, 0.34, 1.0],
        ToolKind::Search => [0.62, 0.77, 1.0, 1.0],
        ToolKind::Think => [0.81, 0.66, 1.0, 1.0],
        ToolKind::Other => [0.50, 0.82, 0.78, 1.0],
    }
}

fn rgba_from_u32(argb: u32) -> [f32; 4] {
    let r = ((argb >> 16) & 0xff) as f32 / 255.0;
    let g = ((argb >> 8) & 0xff) as f32 / 255.0;
    let b = (argb & 0xff) as f32 / 255.0;
    [r, g, b, 1.0]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{DeskInput, OfficeSceneInput};

    #[test]
    fn builds_non_empty_indexed_3d_office_mesh() {
        let mut world = OfficeWorld::default();
        world.apply_input(OfficeSceneInput {
            sky_phase: SkyPhase::Sunset,
            desks: vec![DeskInput {
                session_id: "s1".to_string(),
                label: "triage".to_string(),
                agent_kind: Some("antigravity".to_string()),
                mood: WorkerMood::Typing,
                tool_kind: ToolKind::Edit,
                bubble_text: Some("edit_file".to_string()),
                context_fill: 0.82,
                monitor_count: 3,
                active_subagents: vec!["helper-1".to_string()],
                desk_x: 0.5,
                desk_y: 0.5,
                worker_x: 0.5,
                worker_y: 0.56,
                is_selected: true,
            }],
            ..Default::default()
        });
        let mut mesh = OfficeMeshData::default();
        build_office_mesh(&world, &mut mesh);
        assert!(!mesh.vertices.is_empty());
        assert_eq!(mesh.indices.len() % 3, 0);
        for &idx in &mesh.indices {
            assert!((idx as usize) < mesh.vertices.len());
        }
    }
}
