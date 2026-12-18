#![forbid(unsafe_code)]

use std::f32::consts::PI;

use bytemuck::{Pod, Zeroable};
use glam::{Mat3, Vec3};

use crate::scene::{DeskEntity, OfficeWorld, SkyPhase, ToolKind, WeatherKind, WorkerMood};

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

        let faces: [([Vec3; 4], Vec3); 6] = [
            (
                [
                    Vec3::new(-hx, hy, hz),
                    Vec3::new(hx, hy, hz),
                    Vec3::new(hx, hy, -hz),
                    Vec3::new(-hx, hy, -hz),
                ],
                Vec3::Y,
            ),
            (
                [
                    Vec3::new(-hx, -hy, -hz),
                    Vec3::new(hx, -hy, -hz),
                    Vec3::new(hx, -hy, hz),
                    Vec3::new(-hx, -hy, hz),
                ],
                Vec3::NEG_Y,
            ),
            (
                [
                    Vec3::new(-hx, -hy, hz),
                    Vec3::new(hx, -hy, hz),
                    Vec3::new(hx, hy, hz),
                    Vec3::new(-hx, hy, hz),
                ],
                Vec3::Z,
            ),
            (
                [
                    Vec3::new(hx, -hy, -hz),
                    Vec3::new(-hx, -hy, -hz),
                    Vec3::new(-hx, hy, -hz),
                    Vec3::new(hx, hy, -hz),
                ],
                Vec3::NEG_Z,
            ),
            (
                [
                    Vec3::new(hx, -hy, hz),
                    Vec3::new(hx, -hy, -hz),
                    Vec3::new(hx, hy, -hz),
                    Vec3::new(hx, hy, hz),
                ],
                Vec3::X,
            ),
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
        let segs = segments.max(6);
        let half_h = height * 0.5;
        let tau = std::f32::consts::TAU;

        for i in 0..segs {
            let a0 = (i as f32 / segs as f32) * tau;
            let a1 = ((i + 1) as f32 / segs as f32) * tau;
            let (s0, c0) = a0.sin_cos();
            let (s1, c1) = a1.sin_cos();
            let base = self.vertices.len() as u32;
            let n0 = [c0, 0.0, s0];
            let n1 = [c1, 0.0, s1];
            self.vertices.push(Vertex {
                position: (center + Vec3::new(c0 * radius, -half_h, s0 * radius)).to_array(),
                normal: n0,
                color,
                emissive,
            });
            self.vertices.push(Vertex {
                position: (center + Vec3::new(c1 * radius, -half_h, s1 * radius)).to_array(),
                normal: n1,
                color,
                emissive,
            });
            self.vertices.push(Vertex {
                position: (center + Vec3::new(c1 * radius, half_h, s1 * radius)).to_array(),
                normal: n1,
                color,
                emissive,
            });
            self.vertices.push(Vertex {
                position: (center + Vec3::new(c0 * radius, half_h, s0 * radius)).to_array(),
                normal: n0,
                color,
                emissive,
            });
            self.indices
                .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }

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

    pub fn add_shadow(&mut self, center_xz: Vec3, half_x: f32, half_z: f32) {
        self.add_box(
            Vec3::new(center_xz.x, 0.010, center_xz.z),
            Vec3::new(half_x, 0.003, half_z),
            [0.14, 0.10, 0.08, 1.0],
            0.0,
        );
    }
}

pub fn build_office_mesh(world: &OfficeWorld, out: &mut OfficeMeshData) {
    out.clear();
    add_loft_shell(out);
    add_skyline_window(out, world.sky_phase, world.weather, world.elapsed);
    add_whiteboard(out, world);
    add_left_wall_decor(out, world.door_open_frac);
    add_pendant_lights(out, world.lights_on);
    add_cafe_and_cooler(out, world.elapsed, world.cafe_brew_remaining);
    add_lounge_area(out, world);

    // Decorative corner floor plants.
    add_plant(out, Vec3::new(-6.45, 0.0, -5.05), 1.05);
    add_plant(out, Vec3::new(6.65, 0.0, -1.55), 0.95);
    add_plant(out, Vec3::new(-6.45, 0.0, 4.65), 0.90);

    if world.show_ambient_life {
        let (cat_pos, cat_yaw) = world.cat_world_position();
        add_office_cat(
            out,
            cat_pos,
            cat_yaw,
            world.elapsed,
            world.cat_happy_remaining,
        );
        let (dog_pos, dog_yaw) = world.dog_world_position();
        add_office_dog(
            out,
            dog_pos,
            dog_yaw,
            world.elapsed,
            world.dog_happy_remaining,
        );

        for (i, res) in world.residents.iter().enumerate() {
            add_character(
                out,
                res.current_world,
                res.facing_yaw,
                rgba_from_u32(res.data.color),
                WorkerMood::Completed,
                world.elapsed + i as f32 * 1.3,
                res.is_walking,
                false,
                0.88,
                hash_str(&res.data.id),
            );
        }
    }

    for desk in &world.desks {
        add_desk_station(out, desk, world.elapsed);
    }
}

fn add_loft_shell(out: &mut OfficeMeshData) {
    // Subfloor slab & walnut border trim.
    out.add_box(
        Vec3::new(0.0, -0.16, 0.2),
        Vec3::new(7.45, 0.16, 5.65),
        [0.24, 0.16, 0.11, 1.0],
        0.0,
    );

    // Alternating warm hardwood planks.
    let plank_palette = [
        [0.58, 0.41, 0.27, 1.0],
        [0.53, 0.37, 0.24, 1.0],
        [0.62, 0.45, 0.30, 1.0],
        [0.49, 0.34, 0.22, 1.0],
    ];
    let rows = 14_usize;
    let total_x = 14.5_f32;
    let row_depth = 10.95_f32 / rows as f32;
    for r in 0..rows {
        let z = -5.25 + (r as f32 + 0.5) * row_depth;
        let stagger = ((r % 3) as f32) * 1.1;
        let cols = 5_usize;
        let seg_w = total_x / cols as f32;
        for c in 0..cols {
            let raw_x0 = -7.25 + c as f32 * seg_w + (if c > 0 { stagger * 0.22 } else { 0.0 });
            let raw_x1 = (-7.25 + (c + 1) as f32 * seg_w + stagger * 0.22).min(7.25);
            if raw_x1 - raw_x0 <= 0.15 {
                continue;
            }
            let cx = (raw_x0 + raw_x1) * 0.5;
            let hw = (raw_x1 - raw_x0) * 0.5 - 0.014;
            let color = plank_palette[(r * 3 + c) % plank_palette.len()];
            out.add_box(
                Vec3::new(cx, 0.002, z),
                Vec3::new(hw, 0.003, row_depth * 0.5 - 0.012),
                color,
                0.0,
            );
        }
    }

    // Cutaway back wall (-Z) and left wall (-X): cream plaster upper + wood wainscoting lower.
    out.add_box(
        Vec3::new(0.0, 1.95, -5.52),
        Vec3::new(7.58, 2.02, 0.16),
        [0.86, 0.82, 0.75, 1.0],
        0.0,
    );
    out.add_box(
        Vec3::new(-7.42, 1.95, 0.2),
        Vec3::new(0.16, 2.02, 5.88),
        [0.81, 0.77, 0.70, 1.0],
        0.0,
    );

    // Lower wainscoting panels + dado rails + oak baseboards.
    out.add_box(
        Vec3::new(0.0, 0.52, -5.34),
        Vec3::new(7.36, 0.50, 0.025),
        [0.72, 0.69, 0.63, 1.0],
        0.0,
    );
    out.add_box(
        Vec3::new(0.0, 1.03, -5.32),
        Vec3::new(7.38, 0.035, 0.04),
        [0.45, 0.32, 0.22, 1.0],
        0.0,
    );
    out.add_box(
        Vec3::new(0.0, 0.09, -5.32),
        Vec3::new(7.38, 0.09, 0.038),
        [0.36, 0.25, 0.17, 1.0],
        0.0,
    );

    out.add_box(
        Vec3::new(-7.24, 0.52, 0.2),
        Vec3::new(0.025, 0.50, 5.56),
        [0.68, 0.65, 0.59, 1.0],
        0.0,
    );
    out.add_box(
        Vec3::new(-7.22, 1.03, 0.2),
        Vec3::new(0.04, 0.035, 5.58),
        [0.45, 0.32, 0.22, 1.0],
        0.0,
    );
    out.add_box(
        Vec3::new(-7.22, 0.09, 0.2),
        Vec3::new(0.038, 0.09, 5.58),
        [0.36, 0.25, 0.17, 1.0],
        0.0,
    );
}

fn add_skyline_window(out: &mut OfficeMeshData, sky: SkyPhase, weather: WeatherKind, elapsed: f32) {
    let win_c = Vec3::new(-2.8, 2.38, -5.29);
    let oak = [0.42, 0.29, 0.20, 1.0];

    // Perimeter oak window frame bars (top, left, right) + deep windowsill so no coplanar slab overlaps glass.
    out.add_box(
        Vec3::new(win_c.x, 3.34, win_c.z),
        Vec3::new(2.68, 0.07, 0.06),
        oak,
        0.0,
    );
    for sx in [-5.41_f32, -0.19] {
        out.add_box(
            Vec3::new(sx, 2.345, win_c.z),
            Vec3::new(0.07, 0.92, 0.06),
            oak,
            0.0,
        );
    }
    out.add_box(
        Vec3::new(win_c.x, 1.37, -5.20),
        Vec3::new(2.74, 0.045, 0.14),
        [0.52, 0.36, 0.25, 1.0],
        0.0,
    );

    // Small terracotta succulents on the sunny sill.
    for sx in [-4.75_f32, -1.05] {
        out.add_cylinder_y(
            Vec3::new(sx, 1.48, -5.20),
            0.09,
            0.13,
            8,
            [0.72, 0.41, 0.28, 1.0],
            0.0,
        );
        out.add_box(
            Vec3::new(sx, 1.59, -5.20),
            Vec3::new(0.075, 0.075, 0.075),
            [0.30, 0.64, 0.42, 1.0],
            0.0,
        );
    }

    let (mut top_sky, mut horizon_sky, orb_color, city_lit) = match sky {
        SkyPhase::Dawn => (
            [0.48, 0.42, 0.62, 1.0],
            [0.95, 0.66, 0.56, 1.0],
            [1.0, 0.80, 0.55, 1.0],
            0.45,
        ),
        SkyPhase::Day => (
            [0.38, 0.68, 0.94, 1.0],
            [0.68, 0.86, 0.98, 1.0],
            [1.0, 0.95, 0.72, 1.0],
            0.0,
        ),
        SkyPhase::Sunset => (
            [0.42, 0.30, 0.54, 1.0],
            [0.96, 0.52, 0.36, 1.0],
            [1.0, 0.56, 0.32, 1.0],
            0.75,
        ),
        SkyPhase::Night => (
            [0.08, 0.12, 0.24, 1.0],
            [0.14, 0.20, 0.36, 1.0],
            [0.92, 0.94, 0.84, 1.0],
            0.95,
        ),
    };

    if weather == WeatherKind::Rain {
        top_sky = [top_sky[0] * 0.55, top_sky[1] * 0.58, top_sky[2] * 0.65, 1.0];
        horizon_sky = [
            horizon_sky[0] * 0.60,
            horizon_sky[1] * 0.64,
            horizon_sky[2] * 0.70,
            1.0,
        ];
    } else if weather == WeatherKind::Clouds {
        top_sky = [
            top_sky[0] * 0.82 + 0.12,
            top_sky[1] * 0.82 + 0.12,
            top_sky[2] * 0.84 + 0.12,
            1.0,
        ];
    }

    // Sky backdrop (non-overlapping top + horizon gradient bands).
    out.add_box(
        Vec3::new(win_c.x, 2.81, -5.330),
        Vec3::new(2.53, 0.46, 0.008),
        top_sky,
        0.55,
    );
    out.add_box(
        Vec3::new(win_c.x, 1.885, -5.330),
        Vec3::new(2.53, 0.465, 0.008),
        horizon_sky,
        0.58,
    );

    // Sun or Moon + stars at night.
    if weather != WeatherKind::Rain {
        out.add_box(
            Vec3::new(-4.35, 2.86, -5.302),
            Vec3::new(0.18, 0.18, 0.006),
            orb_color,
            0.92,
        );
    }
    if sky == SkyPhase::Night {
        for (i, &(sx, sy)) in [
            (-4.95_f32, 3.05_f32),
            (-3.4, 3.12),
            (-2.1, 2.95),
            (-0.85, 3.08),
            (-1.4, 2.72),
        ]
        .iter()
        .enumerate()
        {
            let twinkle = 0.5 + 0.5 * (elapsed * 2.4 + i as f32).sin();
            out.add_box(
                Vec3::new(sx, sy, -5.302),
                Vec3::new(0.03, 0.03, 0.006),
                [0.95, 0.96, 1.0, 1.0],
                0.55 + twinkle * 0.4,
            );
        }
    }

    // San Francisco Bay + Golden Gate bridge on the left windowpane.
    let bridge_red = [0.76, 0.25, 0.19, 1.0];
    out.add_box(
        Vec3::new(-4.48, 1.88, -5.280),
        Vec3::new(0.04, 0.36, 0.006),
        bridge_red,
        0.15,
    );
    out.add_box(
        Vec3::new(-3.82, 1.88, -5.280),
        Vec3::new(0.04, 0.36, 0.006),
        bridge_red,
        0.15,
    );
    out.add_box(
        Vec3::new(-4.15, 1.72, -5.260),
        Vec3::new(0.88, 0.025, 0.005),
        bridge_red,
        0.15,
    );

    // Downtown SF towers (including Transamerica Pyramid & Salesforce spire).
    let silhouette = if sky == SkyPhase::Night {
        [0.10, 0.13, 0.20, 1.0]
    } else {
        [0.24, 0.30, 0.38, 1.0]
    };
    let buildings: &[(f32, f32, f32)] = &[
        (-3.05, 0.18, 0.48),
        (-2.62, 0.16, 0.72), // Transamerica base
        (-2.15, 0.20, 0.88), // Salesforce spire
        (-1.68, 0.18, 0.56),
        (-1.22, 0.22, 0.64),
        (-0.74, 0.20, 0.44),
    ];
    for &(bx, bw, bh) in buildings {
        let base_y = 1.48 + bh * 0.5;
        out.add_box(
            Vec3::new(bx, base_y, -5.280),
            Vec3::new(bw, bh * 0.5, 0.006),
            silhouette,
            0.05,
        );
        if city_lit > 0.1 {
            out.add_box(
                Vec3::new(bx - bw * 0.35, base_y + 0.05, -5.260),
                Vec3::new(0.035, 0.035, 0.005),
                [1.0, 0.86, 0.48, 1.0],
                city_lit,
            );
            out.add_box(
                Vec3::new(bx + bw * 0.30, base_y - 0.08, -5.260),
                Vec3::new(0.035, 0.035, 0.005),
                [1.0, 0.86, 0.48, 1.0],
                city_lit,
            );
        }
    }
    // Transamerica pyramid peak stacked cleanly above base top (2.20).
    out.add_box(
        Vec3::new(-2.62, 2.31, -5.280),
        Vec3::new(0.08, 0.11, 0.006),
        silhouette,
        0.05,
    );

    // Drifting clouds or animated rain inside the window (per-cloud staggered Z prevents coplanar overlap).
    let cloud_color = if weather == WeatherKind::Rain {
        [0.48, 0.54, 0.62, 1.0]
    } else {
        [0.96, 0.96, 0.98, 1.0]
    };
    let cloud_count = match weather {
        WeatherKind::Clear => 2,
        WeatherKind::Clouds | WeatherKind::Rain => 4,
    };
    for ci in 0..cloud_count {
        let span = 4.2_f32;
        let offset = ((elapsed * 0.28 + ci as f32 * 1.15) % span) - span * 0.5;
        let cx = (win_c.x + offset).clamp(-4.8, -0.8);
        let cy = 2.68 + ((ci % 2) as f32) * 0.24;
        out.add_box(
            Vec3::new(cx, cy, -5.242 + (ci as f32) * 0.004),
            Vec3::new(0.32, 0.09, 0.0015),
            cloud_color,
            0.32,
        );
    }
    if weather == WeatherKind::Rain {
        for ri in 0..14 {
            let rx = -4.95 + (ri as f32) * 0.33;
            let cycle = (elapsed * 3.4 + ri as f32 * 0.37).fract();
            let ry = 2.95 - cycle * 1.35;
            out.add_box_yaw(
                Vec3::new(rx, ry, -5.214),
                Vec3::new(0.014, 0.11, 0.004),
                0.0,
                [0.72, 0.86, 0.98, 1.0],
                0.55,
            );
        }
    }

    // Window mullions on front of glass.
    for mx in [-3.65_f32, -1.95] {
        out.add_box(
            Vec3::new(mx, 2.345, -5.184),
            Vec3::new(0.04, 0.92, 0.012),
            oak,
            0.0,
        );
    }
}

fn add_whiteboard(out: &mut OfficeMeshData, world: &OfficeWorld) {
    let wb = Vec3::new(3.2, 2.34, -5.28);
    let oak = [0.45, 0.31, 0.21, 1.0];

    // Perimeter oak frame bars + recessed off-white board surface so front faces never coplanarly fight.
    out.add_box(
        Vec3::new(wb.x, 3.30, wb.z),
        Vec3::new(2.56, 0.06, 0.055),
        oak,
        0.0,
    );
    out.add_box(
        Vec3::new(wb.x, 1.38, wb.z),
        Vec3::new(2.56, 0.06, 0.055),
        oak,
        0.0,
    );
    for sx in [0.70_f32, 5.70] {
        out.add_box(
            Vec3::new(sx, wb.y, wb.z),
            Vec3::new(0.06, 0.89, 0.055),
            oak,
            0.0,
        );
    }
    out.add_box(
        Vec3::new(wb.x, wb.y, -5.31),
        Vec3::new(2.43, 0.89, 0.025),
        [0.94, 0.92, 0.88, 1.0],
        0.10,
    );

    // Marker tray & colored dry-erase markers.
    out.add_box(
        Vec3::new(wb.x, 1.36, -5.18),
        Vec3::new(1.5, 0.035, 0.045),
        [0.54, 0.58, 0.60, 1.0],
        0.0,
    );
    for (idx, color) in [
        [0.20, 0.56, 0.82, 1.0],
        [0.86, 0.32, 0.30, 1.0],
        [0.24, 0.70, 0.44, 1.0],
    ]
    .iter()
    .enumerate()
    {
        out.add_box(
            Vec3::new(2.4 + idx as f32 * 0.28, 1.415, -5.18),
            Vec3::new(0.08, 0.015, 0.018),
            *color,
            0.0,
        );
    }

    // Colorful sticky notes on left half + status bar chart on right half.
    let sticky_palette = [
        [1.0, 0.84, 0.38, 1.0],
        [0.56, 0.85, 0.78, 1.0],
        [0.46, 0.84, 0.58, 1.0],
        [0.98, 0.64, 0.62, 1.0],
        [0.64, 0.78, 1.0, 1.0],
    ];
    let sticky_count = 3 + world.desks.len().min(6);
    for i in 0..sticky_count {
        let sx = 1.20 + (i % 5) as f32 * 0.36;
        let sy = 2.68 - (i / 5) as f32 * 0.34;
        out.add_box(
            Vec3::new(sx, sy, -5.258),
            Vec3::new(0.13, 0.12, 0.012),
            sticky_palette[i % sticky_palette.len()],
            0.12,
        );
    }

    // Mini bar chart representing active & waiting agents.
    let active_h = (0.14 + world.active_agents.min(5) as f32 * 0.10).min(0.62);
    let wait_h = (0.08 + world.waiting_approvals.min(5) as f32 * 0.11).min(0.62);
    out.add_box(
        Vec3::new(4.15, 1.72 + active_h * 0.5, -5.258),
        Vec3::new(0.14, active_h * 0.5, 0.012),
        [0.26, 0.74, 0.66, 1.0],
        0.35,
    );
    out.add_box(
        Vec3::new(4.62, 1.72 + wait_h * 0.5, -5.258),
        Vec3::new(0.14, wait_h * 0.5, 0.012),
        if world.waiting_approvals > 0 {
            [1.0, 0.76, 0.30, 1.0]
        } else {
            [0.64, 0.68, 0.70, 1.0]
        },
        if world.waiting_approvals > 0 {
            0.55
        } else {
            0.10
        },
    );
}

fn add_left_wall_decor(out: &mut OfficeMeshData, door_open_frac: f32) {
    // Oak entrance door on left wall (perimeter trim bars clear dado/baseboard & pivot inward when open).
    let trim_color = [0.36, 0.24, 0.16, 1.0];
    out.add_box(
        Vec3::new(-7.19, 2.24, -2.5),
        Vec3::new(0.06, 0.06, 0.62),
        trim_color,
        0.0,
    );
    for dz in [-3.06_f32, -1.94] {
        out.add_box(
            Vec3::new(-7.19, 1.09, dz),
            Vec3::new(0.06, 1.09, 0.06),
            trim_color,
            0.0,
        );
    }
    let hinge = Vec3::new(-7.162, 0.0, -3.00);
    let door_yaw = door_open_frac.clamp(0.0, 1.0) * 1.18;
    let door_rot = Mat3::from_rotation_y(door_yaw);
    out.add_box_yaw(
        hinge + door_rot * Vec3::new(0.0, 1.09, 0.50),
        Vec3::new(0.015, 1.09, 0.50),
        door_yaw,
        [0.54, 0.36, 0.23, 1.0],
        0.0,
    );
    // Door window + brass handle + welcome mat.
    out.add_box_yaw(
        hinge + door_rot * Vec3::new(0.029, 1.56, 0.50),
        Vec3::new(0.010, 0.30, 0.22),
        door_yaw,
        [0.64, 0.80, 0.86, 1.0],
        0.28,
    );
    out.add_box_yaw(
        hinge + door_rot * Vec3::new(0.057, 1.02, 0.88),
        Vec3::new(0.015, 0.03, 0.08),
        door_yaw,
        [0.88, 0.74, 0.38, 1.0],
        0.0,
    );
    out.add_box(
        Vec3::new(-6.78, 0.012, -2.5),
        Vec3::new(0.38, 0.004, 0.58),
        [0.72, 0.38, 0.25, 1.0],
        0.0,
    );

    // Tall bookshelf stocked with colorful books (-7.05, 0, -4.15).
    out.add_shadow(Vec3::new(-6.98, 0.0, -4.15), 0.32, 0.68);
    out.add_box(
        Vec3::new(-7.06, 1.05, -4.15),
        Vec3::new(0.18, 1.05, 0.62),
        [0.44, 0.30, 0.20, 1.0],
        0.0,
    );
    let book_colors = [
        [0.88, 0.42, 0.32, 1.0],
        [0.34, 0.66, 0.78, 1.0],
        [0.94, 0.76, 0.34, 1.0],
        [0.44, 0.74, 0.48, 1.0],
        [0.74, 0.56, 0.88, 1.0],
    ];
    for shelf_y in [0.48_f32, 1.02, 1.56] {
        out.add_box(
            Vec3::new(-6.92, shelf_y - 0.14, -4.15),
            Vec3::new(0.22, 0.03, 0.58),
            [0.56, 0.39, 0.26, 1.0],
            0.0,
        );
        for bi in 0..5 {
            out.add_box(
                Vec3::new(-6.82, shelf_y, -4.55 + bi as f32 * 0.19),
                Vec3::new(0.11, 0.13 + ((bi % 2) as f32) * 0.03, 0.045),
                book_colors[(bi + shelf_y as usize) % book_colors.len()],
                0.0,
            );
        }
    }

    // Framed indie-studio wall posters along the left wall.
    for (pz, inner) in [
        (-0.25_f32, [0.95, 0.72, 0.42, 1.0]),
        (1.25, [0.48, 0.78, 0.74, 1.0]),
    ] {
        out.add_box(
            Vec3::new(-7.24, 2.25, pz),
            Vec3::new(0.015, 0.48, 0.38),
            [0.34, 0.24, 0.17, 1.0],
            0.0,
        );
        out.add_box(
            Vec3::new(-7.198, 2.25, pz),
            Vec3::new(0.012, 0.40, 0.30),
            inner,
            0.12,
        );
    }

    // Wall clock on the back wall between window and whiteboard.
    out.add_box(
        Vec3::new(0.22, 2.74, -5.335),
        Vec3::new(0.24, 0.24, 0.020),
        [0.38, 0.27, 0.19, 1.0],
        0.0,
    );
    out.add_box(
        Vec3::new(0.22, 2.74, -5.295),
        Vec3::new(0.19, 0.19, 0.012),
        [0.96, 0.94, 0.89, 1.0],
        0.20,
    );
    out.add_box(
        Vec3::new(0.22, 2.815, -5.265),
        Vec3::new(0.015, 0.070, 0.008),
        [0.20, 0.22, 0.24, 1.0],
        0.0,
    );
    out.add_box(
        Vec3::new(0.275, 2.74, -5.265),
        Vec3::new(0.050, 0.015, 0.008),
        [0.82, 0.32, 0.28, 1.0],
        0.0,
    );
}

fn add_pendant_lights(out: &mut OfficeMeshData, lights_on: bool) {
    let bulb_emissive = if lights_on { 0.95 } else { 0.05 };
    let bulb_color = if lights_on {
        [1.0, 0.92, 0.72, 1.0]
    } else {
        [0.42, 0.39, 0.34, 1.0]
    };
    for px in [-2.2_f32, 2.8] {
        out.add_cylinder_y(
            Vec3::new(px, 3.85, -3.65),
            0.03,
            0.55,
            6,
            [0.24, 0.22, 0.20, 1.0],
            0.0,
        );
        out.add_cylinder_y(
            Vec3::new(px, 3.55, -3.65),
            0.26,
            0.16,
            10,
            [0.84, 0.66, 0.38, 1.0],
            if lights_on { 0.05 } else { 0.0 },
        );
        out.add_cylinder_y(
            Vec3::new(px, 3.46, -3.65),
            0.12,
            0.06,
            8,
            bulb_color,
            bulb_emissive,
        );
    }
}

fn add_cafe_and_cooler(out: &mut OfficeMeshData, elapsed: f32, brew_remaining: f32) {
    let cafe_pos = Vec3::new(5.5, 0.0, -3.5);
    let is_brewing = brew_remaining > 0.0;
    out.add_shadow(cafe_pos, 1.25, 0.65);

    // Warm cabinetry + oak butcher-block top.
    out.add_box(
        cafe_pos + Vec3::new(0.0, 0.42, 0.0),
        Vec3::new(1.12, 0.42, 0.54),
        [0.44, 0.30, 0.21, 1.0],
        0.0,
    );
    out.add_box(
        cafe_pos + Vec3::new(0.0, 0.87, 0.02),
        Vec3::new(1.18, 0.045, 0.58),
        [0.72, 0.54, 0.36, 1.0],
        0.0,
    );
    // Espresso machine + portafilter + status glow.
    out.add_box(
        cafe_pos + Vec3::new(-0.42, 1.15, -0.04),
        Vec3::new(0.28, 0.24, 0.25),
        [0.24, 0.28, 0.30, 1.0],
        0.0,
    );
    out.add_box(
        cafe_pos + Vec3::new(-0.42, 1.28, 0.22),
        Vec3::new(0.04, 0.03, 0.02),
        if is_brewing {
            [0.46, 0.96, 0.62, 1.0]
        } else {
            [0.37, 0.83, 0.55, 1.0]
        },
        if is_brewing { 1.0 } else { 0.8 },
    );
    // Ceramic mug + animated rising steam puffs + golden croissant pastry tray.
    out.add_cylinder_y(
        cafe_pos + Vec3::new(0.18, 1.01, 0.12),
        0.08,
        0.15,
        8,
        [0.95, 0.93, 0.88, 1.0],
        0.0,
    );
    let steam_count = if is_brewing { 6 } else { 3 };
    let steam_speed = if is_brewing { 1.65 } else { 0.9 };
    for si in 0..steam_count {
        let phase = (elapsed * steam_speed + si as f32 * (1.0 / steam_count as f32)).fract();
        let sy = 1.16 + phase * if is_brewing { 0.72 } else { 0.48 };
        let sx = 0.18 + (elapsed * 2.8 + si as f32).sin() * if is_brewing { 0.08 } else { 0.05 };
        let puff_scale = if is_brewing { 0.055 } else { 0.04 };
        out.add_box(
            cafe_pos + Vec3::new(sx, sy, 0.12),
            Vec3::splat(puff_scale * (1.0 - phase * 0.55)),
            [0.95, 0.95, 0.96, 1.0],
            if is_brewing { 0.65 } else { 0.35 },
        );
    }
    out.add_cylinder_y(
        cafe_pos + Vec3::new(0.68, 0.95, 0.05),
        0.16,
        0.04,
        8,
        [0.88, 0.84, 0.78, 1.0],
        0.0,
    );
    out.add_box(
        cafe_pos + Vec3::new(0.68, 1.01, 0.05),
        Vec3::new(0.09, 0.045, 0.06),
        [0.86, 0.58, 0.24, 1.0],
        0.0,
    );

    // Office water cooler next to the cafe counter.
    let cooler = Vec3::new(6.88, 0.0, -4.35);
    out.add_shadow(cooler, 0.28, 0.28);
    out.add_box(
        cooler + Vec3::new(0.0, 0.52, 0.0),
        Vec3::new(0.22, 0.52, 0.22),
        [0.90, 0.92, 0.94, 1.0],
        0.0,
    );
    out.add_cylinder_y(
        cooler + Vec3::new(0.0, 1.24, 0.0),
        0.16,
        0.38,
        10,
        [0.36, 0.74, 0.94, 1.0],
        0.22,
    );
}

fn add_lounge_area(out: &mut OfficeMeshData, world: &OfficeWorld) {
    // Cozy woven terracotta & cream rug stacked cleanly above floor planks.
    let is_waiting = world.waiting_approvals > 0;
    out.add_box(
        Vec3::new(-4.5, 0.012, 2.0),
        Vec3::new(2.2, 0.004, 2.45),
        if is_waiting {
            [0.74, 0.56, 0.34, 1.0]
        } else {
            [0.68, 0.38, 0.28, 1.0]
        },
        if is_waiting { 0.14 } else { 0.0 },
    );
    out.add_box(
        Vec3::new(-4.5, 0.022, 2.0),
        Vec3::new(1.75, 0.004, 2.00),
        [0.82, 0.76, 0.65, 1.0],
        0.0,
    );

    // Standing brass arc floor lamp beside the sofa.
    let lamp = Vec3::new(-6.05, 0.0, 0.35);
    out.add_cylinder_y(
        lamp + Vec3::new(0.0, 0.04, 0.0),
        0.22,
        0.08,
        10,
        [0.34, 0.26, 0.20, 1.0],
        0.0,
    );
    out.add_cylinder_y(
        lamp + Vec3::new(0.0, 1.15, 0.0),
        0.035,
        2.2,
        8,
        [0.82, 0.68, 0.36, 1.0],
        0.0,
    );
    out.add_cylinder_y(
        lamp + Vec3::new(0.18, 2.18, 0.18),
        0.24,
        0.24,
        10,
        if world.lights_on {
            [1.0, 0.88, 0.60, 1.0]
        } else {
            [0.54, 0.46, 0.34, 1.0]
        },
        if world.lights_on { 0.72 } else { 0.06 },
    );

    // Tufted teal-slate L-sofa + throw pillows.
    out.add_shadow(Vec3::new(-5.78, 0.0, 2.0), 0.78, 1.45);
    out.add_box(
        Vec3::new(-5.70, 0.30, 2.0),
        Vec3::new(0.66, 0.26, 1.38),
        [0.24, 0.44, 0.48, 1.0],
        0.0,
    );
    out.add_box(
        Vec3::new(-6.20, 0.66, 2.0),
        Vec3::new(0.20, 0.38, 1.38),
        [0.28, 0.50, 0.54, 1.0],
        0.0,
    );
    // Sofa armrests & colorful throw pillows.
    out.add_box(
        Vec3::new(-5.70, 0.52, 0.68),
        Vec3::new(0.66, 0.22, 0.14),
        [0.28, 0.50, 0.54, 1.0],
        0.0,
    );
    out.add_box(
        Vec3::new(-5.70, 0.52, 3.32),
        Vec3::new(0.66, 0.22, 0.14),
        [0.28, 0.50, 0.54, 1.0],
        0.0,
    );
    out.add_box_yaw(
        Vec3::new(-5.88, 0.66, 1.15),
        Vec3::new(0.12, 0.18, 0.18),
        0.25,
        [0.95, 0.68, 0.32, 1.0],
        0.0,
    );
    out.add_box_yaw(
        Vec3::new(-5.88, 0.66, 2.82),
        Vec3::new(0.12, 0.18, 0.18),
        -0.25,
        [0.90, 0.46, 0.38, 1.0],
        0.0,
    );

    // Oak coffee table with mugs & notebook.
    let table = Vec3::new(-3.85, 0.0, 2.0);
    out.add_shadow(table, 0.54, 0.92);
    out.add_box(
        table + Vec3::new(0.0, 0.38, 0.0),
        Vec3::new(0.46, 0.04, 0.84),
        [0.64, 0.45, 0.30, 1.0],
        0.0,
    );
    for (lx, lz) in [(-0.38, -0.72), (0.38, -0.72), (-0.38, 0.72), (0.38, 0.72)] {
        out.add_box(
            table + Vec3::new(lx, 0.18, lz),
            Vec3::new(0.04, 0.18, 0.04),
            [0.36, 0.25, 0.17, 1.0],
            0.0,
        );
    }
    out.add_cylinder_y(
        table + Vec3::new(0.10, 0.47, -0.25),
        0.06,
        0.10,
        8,
        [0.95, 0.94, 0.90, 1.0],
        0.0,
    );
    out.add_box(
        table + Vec3::new(-0.08, 0.43, 0.24),
        Vec3::new(0.14, 0.018, 0.18),
        [0.96, 0.84, 0.52, 1.0],
        0.0,
    );

    // Human Host seated on sofa with headphones.
    add_character(
        out,
        Vec3::new(-5.32, 0.24, 1.95),
        std::f32::consts::FRAC_PI_2,
        [0.36, 0.74, 0.68, 1.0],
        WorkerMood::Completed,
        0.0,
        false,
        false,
        1.0,
        777,
    );
}

fn add_plant(out: &mut OfficeMeshData, base: Vec3, scale: f32) {
    out.add_shadow(base, 0.34 * scale, 0.34 * scale);
    out.add_cylinder_y(
        base + Vec3::new(0.0, 0.25 * scale, 0.0),
        0.26 * scale,
        0.50 * scale,
        10,
        [0.72, 0.41, 0.28, 1.0],
        0.0,
    );
    out.add_cylinder_y(
        base + Vec3::new(0.0, 0.52 * scale, 0.0),
        0.06 * scale,
        0.48 * scale,
        6,
        [0.42, 0.29, 0.20, 1.0],
        0.0,
    );
    for (ox, oy, oz) in [
        (-0.20, 0.74, 0.10),
        (0.20, 0.70, -0.10),
        (0.0, 0.94, 0.12),
        (0.06, 0.82, -0.20),
    ] {
        out.add_box_yaw(
            base + Vec3::new(ox * scale, oy * scale, oz * scale),
            Vec3::splat(0.22 * scale),
            ox * 2.5,
            [0.25, 0.60, 0.39, 1.0],
            0.0,
        );
    }
}

fn add_office_cat(
    out: &mut OfficeMeshData,
    pos: Vec3,
    yaw: f32,
    elapsed: f32,
    happy_remaining: f32,
) {
    let rot = Mat3::from_rotation_y(yaw);
    let is_happy = happy_remaining > 0.0;
    let bob = if is_happy {
        (elapsed * 12.0).sin().abs() * 0.09
    } else {
        (elapsed * 6.0).sin().abs() * 0.03
    };
    let ginger = [0.92, 0.58, 0.28, 1.0];
    let cream = [0.98, 0.90, 0.78, 1.0];

    out.add_shadow(pos, 0.26, 0.26);
    out.add_box_yaw(
        pos + Vec3::new(0.0, 0.16 + bob, 0.0),
        Vec3::new(0.13, 0.11, 0.22),
        yaw,
        ginger,
        0.0,
    );
    out.add_box_yaw(
        pos + rot * Vec3::new(0.0, 0.27 + bob, 0.19),
        Vec3::new(0.11, 0.10, 0.11),
        yaw,
        ginger,
        0.0,
    );
    out.add_box_yaw(
        pos + rot * Vec3::new(0.0, 0.15 + bob, 0.20),
        Vec3::new(0.08, 0.07, 0.04),
        yaw,
        cream,
        0.0,
    );
    for ex in [-0.07_f32, 0.07] {
        out.add_box_yaw(
            pos + rot * Vec3::new(ex, 0.39 + bob, 0.20),
            Vec3::new(0.025, 0.05, 0.025),
            yaw,
            ginger,
            0.0,
        );
    }
    let wag = (elapsed * if is_happy { 11.0 } else { 5.0 }).sin() * 0.65;
    out.add_box_yaw(
        pos + rot * Vec3::new(wag * 0.10, 0.27 + bob, -0.25),
        Vec3::new(0.03, 0.035, 0.14),
        yaw + wag,
        ginger,
        0.0,
    );
    if is_happy {
        for hi in 0..2 {
            let phase = (elapsed * 1.4 + hi as f32 * 0.45).fract();
            out.add_box(
                pos + Vec3::new((hi as f32 - 0.5) * 0.18, 0.52 + phase * 0.36, 0.0),
                Vec3::splat(0.045 * (1.0 - phase * 0.4)),
                [1.0, 0.48, 0.60, 1.0],
                0.9,
            );
        }
    }
}

fn add_office_dog(
    out: &mut OfficeMeshData,
    pos: Vec3,
    yaw: f32,
    elapsed: f32,
    happy_remaining: f32,
) {
    let rot = Mat3::from_rotation_y(yaw);
    let is_happy = happy_remaining > 0.0;
    let bob = if is_happy {
        (elapsed * 14.0).sin().abs() * 0.11
    } else {
        (elapsed * 7.5).sin().abs() * 0.04
    };
    let golden = [0.90, 0.68, 0.30, 1.0];
    let white = [0.97, 0.94, 0.88, 1.0];
    let dark = [0.22, 0.16, 0.12, 1.0];

    out.add_shadow(pos, 0.32, 0.32);
    // Body + white chest + 4 animated legs.
    out.add_box_yaw(
        pos + Vec3::new(0.0, 0.22 + bob, 0.0),
        Vec3::new(0.16, 0.13, 0.27),
        yaw,
        golden,
        0.0,
    );
    out.add_box_yaw(
        pos + rot * Vec3::new(0.0, 0.20 + bob, 0.23),
        Vec3::new(0.12, 0.10, 0.06),
        yaw,
        white,
        0.0,
    );
    for (idx, &(lx, lz)) in [
        (-0.09_f32, 0.15_f32),
        (0.09, 0.15),
        (-0.09, -0.15),
        (0.09, -0.15),
    ]
    .iter()
    .enumerate()
    {
        let swing = (elapsed * 8.0 + if idx % 2 == 0 { 0.0 } else { PI }).sin() * 0.05;
        out.add_box_yaw(
            pos + rot * Vec3::new(lx, 0.08, lz + swing),
            Vec3::new(0.04, 0.08, 0.04),
            yaw,
            white,
            0.0,
        );
    }

    // Head, snout, floppy ears & wagging tail.
    out.add_box_yaw(
        pos + rot * Vec3::new(0.0, 0.36 + bob, 0.23),
        Vec3::new(0.13, 0.12, 0.13),
        yaw,
        golden,
        0.0,
    );
    out.add_box_yaw(
        pos + rot * Vec3::new(0.0, 0.32 + bob, 0.37),
        Vec3::new(0.06, 0.05, 0.06),
        yaw,
        white,
        0.0,
    );
    out.add_box_yaw(
        pos + rot * Vec3::new(0.0, 0.35 + bob, 0.43),
        Vec3::new(0.025, 0.02, 0.02),
        yaw,
        dark,
        0.0,
    );
    for ex in [-0.14_f32, 0.14] {
        out.add_box_yaw(
            pos + rot * Vec3::new(ex, 0.40 + bob, 0.21),
            Vec3::new(0.03, 0.08, 0.04),
            yaw,
            golden,
            0.0,
        );
    }
    let wag = (elapsed * if is_happy { 18.0 } else { 9.0 }).sin() * 0.72;
    out.add_box_yaw(
        pos + rot * Vec3::new(wag * 0.08, 0.31 + bob, -0.29),
        Vec3::new(0.04, 0.04, 0.08),
        yaw + wag,
        white,
        0.0,
    );
    if is_happy {
        for hi in 0..2 {
            let phase = (elapsed * 1.5 + hi as f32 * 0.45).fract();
            out.add_box(
                pos + Vec3::new((hi as f32 - 0.5) * 0.22, 0.62 + phase * 0.38, 0.0),
                Vec3::splat(0.05 * (1.0 - phase * 0.4)),
                [1.0, 0.48, 0.60, 1.0],
                0.9,
            );
        }
    }
}

fn add_desk_station(out: &mut OfficeMeshData, desk: &DeskEntity, elapsed: f32) {
    let c = desk.desk_world;
    let is_waiting = desk.data.mood == WorkerMood::WaitingApproval;
    let is_selected = desk.data.is_selected;

    out.add_shadow(c, 1.15, 0.72);

    // Selection or waiting floor halo pad.
    if is_selected || is_waiting {
        let pulse = 0.45 + 0.35 * (elapsed * 4.0).sin().abs();
        let pad_color = if is_selected {
            [0.36, 0.80, 0.74, 1.0]
        } else {
            [1.0, 0.78, 0.34, 1.0]
        };
        out.add_box(
            c + Vec3::new(0.0, 0.019, 0.12),
            Vec3::new(1.18, 0.004, 0.82),
            pad_color,
            pulse,
        );
    }

    // Warm oak desktop + matte charcoal legs + desk mat.
    out.add_box(
        c + Vec3::new(0.0, 0.74, 0.0),
        Vec3::new(1.04, 0.045, 0.58),
        [0.64, 0.45, 0.30, 1.0],
        0.0,
    );
    out.add_box(
        c + Vec3::new(0.04, 0.79, 0.10),
        Vec3::new(0.46, 0.006, 0.24),
        [0.16, 0.28, 0.29, 1.0],
        0.0,
    );
    for (lx, lz) in [(-0.92, -0.46), (0.92, -0.46), (-0.92, 0.46), (0.92, 0.46)] {
        out.add_box(
            c + Vec3::new(lx, 0.36, lz),
            Vec3::new(0.045, 0.36, 0.045),
            [0.19, 0.21, 0.23, 1.0],
            0.0,
        );
    }

    // Keyboard & mouse on the desk mat.
    out.add_box(
        c + Vec3::new(-0.02, 0.805, 0.12),
        Vec3::new(0.22, 0.012, 0.08),
        [0.24, 0.27, 0.30, 1.0],
        0.0,
    );
    out.add_box(
        c + Vec3::new(0.32, 0.805, 0.12),
        Vec3::new(0.045, 0.012, 0.065),
        [0.28, 0.32, 0.35, 1.0],
        0.0,
    );

    // Context meter bar along front bevel of the desk.
    let fill = desk.data.context_fill.clamp(0.0, 1.0);
    out.add_box(
        c + Vec3::new(0.0, 0.74, 0.60),
        Vec3::new(0.86, 0.025, 0.012),
        [0.14, 0.18, 0.20, 1.0],
        0.0,
    );
    if fill > 0.01 {
        let bar_color = if fill > 0.85 {
            [1.0, 0.74, 0.28, 1.0]
        } else {
            [0.36, 0.82, 0.76, 1.0]
        };
        let half_w = 0.84 * fill;
        out.add_box(
            c + Vec3::new(-(0.84 - half_w), 0.74, 0.626),
            Vec3::new(half_w, 0.022, 0.008),
            bar_color,
            0.55,
        );
    }

    // Desk lamp + ceramic mug.
    out.add_box(
        c + Vec3::new(-0.82, 0.90, -0.26),
        Vec3::new(0.035, 0.12, 0.035),
        [0.24, 0.26, 0.28, 1.0],
        0.0,
    );
    out.add_box(
        c + Vec3::new(-0.78, 1.04, -0.23),
        Vec3::new(0.10, 0.05, 0.10),
        [1.0, 0.88, 0.54, 1.0],
        0.85,
    );
    out.add_cylinder_y(
        c + Vec3::new(0.66, 0.84, 0.16),
        0.05,
        0.10,
        8,
        [0.92, 0.44, 0.34, 1.0],
        0.0,
    );

    // Physical context clutter scaling up as context fills.
    if fill > 0.30 {
        out.add_box_yaw(
            c + Vec3::new(-0.62, 0.82, 0.14),
            Vec3::new(0.13, 0.035, 0.17),
            0.12,
            [0.94, 0.92, 0.86, 1.0],
            0.0,
        );
    }
    if fill > 0.55 {
        out.add_cylinder_y(
            c + Vec3::new(0.82, 0.84, 0.02),
            0.05,
            0.10,
            8,
            [0.38, 0.72, 0.82, 1.0],
            0.0,
        );
        out.add_box_yaw(
            c + Vec3::new(-0.56, 0.86, 0.08),
            Vec3::new(0.12, 0.028, 0.16),
            -0.18,
            [1.0, 0.84, 0.42, 1.0],
            0.0,
        );
    }
    if fill > 0.80 {
        out.add_box_yaw(
            c + Vec3::new(-0.60, 0.91, 0.18),
            Vec3::new(0.12, 0.04, 0.15),
            0.28,
            [0.96, 0.62, 0.58, 1.0],
            0.0,
        );
    }

    // Live monitors with animated scrolling syntax-highlighted code lines.
    let screen_accent = tool_screen_color(desk.data.tool_kind, desk.data.mood);
    let monitor_layouts: &[(f32, f32)] = match desk.data.monitor_count {
        3 => &[(-0.48, 0.24), (0.04, 0.0), (0.56, -0.24)],
        2 => &[(-0.27, 0.14), (0.31, -0.14)],
        _ => &[(0.04, 0.0)],
    };
    let scroll_speed = match desk.data.mood {
        WorkerMood::Typing | WorkerMood::Thinking => 1.8,
        WorkerMood::Napping => 0.0,
        _ => 0.35,
    };
    for (mi, &(mx, yaw)) in monitor_layouts.iter().enumerate() {
        let base = c + Vec3::new(mx, 1.00, -0.26);
        let rot = Mat3::from_rotation_y(yaw);
        out.add_box_yaw(
            base + Vec3::new(0.0, -0.14, 0.0),
            Vec3::new(0.04, 0.08, 0.04),
            yaw,
            [0.18, 0.20, 0.22, 1.0],
            0.0,
        );
        out.add_box_yaw(
            base,
            Vec3::new(0.25, 0.17, 0.024),
            yaw,
            [0.12, 0.14, 0.16, 1.0],
            0.0,
        );
        out.add_box_yaw(
            base + rot * Vec3::new(0.0, 0.0, 0.038),
            Vec3::new(0.22, 0.14, 0.008),
            yaw,
            if desk.data.mood == WorkerMood::Napping {
                [0.10, 0.13, 0.15, 1.0]
            } else {
                [0.08, 0.11, 0.14, 1.0]
            },
            0.18,
        );

        // 5 scrolling code lines inside each active monitor.
        if desk.data.mood != WorkerMood::Napping {
            for li in 0..5 {
                let phase = ((elapsed * scroll_speed + mi as f32 * 0.27 + li as f32 * 0.2).fract())
                    * 0.22
                    - 0.11;
                let line_w = 0.07 + (((li * 3 + mi) % 4) as f32) * 0.03;
                let line_x = -0.16 + line_w;
                let line_col = if li % 2 == 0 {
                    screen_accent
                } else {
                    [0.72, 0.80, 0.86, 1.0]
                };
                out.add_box_yaw(
                    base + rot * Vec3::new(line_x, phase, 0.056),
                    Vec3::new(line_w, 0.011, 0.006),
                    yaw,
                    line_col,
                    0.85,
                );
            }
        }
    }

    // Ergonomic desk chair.
    out.add_box(
        c + Vec3::new(0.0, 0.44, 0.74),
        Vec3::new(0.26, 0.05, 0.26),
        [0.18, 0.24, 0.27, 1.0],
        0.0,
    );
    out.add_box(
        c + Vec3::new(0.0, 0.76, 0.98),
        Vec3::new(0.24, 0.28, 0.05),
        [0.21, 0.28, 0.31, 1.0],
        0.0,
    );
    out.add_box(
        c + Vec3::new(0.0, 0.22, 0.74),
        Vec3::new(0.05, 0.20, 0.05),
        [0.14, 0.16, 0.18, 1.0],
        0.0,
    );

    // Lead character.
    add_character(
        out,
        desk.current_worker_world,
        desk.facing_yaw,
        agent_shirt_color(desk.data.agent_kind.as_deref()),
        desk.data.mood,
        elapsed + c.x,
        desk.is_walking,
        is_selected,
        1.0,
        hash_str(&desk.data.session_id),
    );

    // Floating alert diamond above waiting-approval characters.
    if is_waiting {
        let bounce = (elapsed * 5.0).sin().abs() * 0.14;
        out.add_box_yaw(
            desk.current_worker_world + Vec3::new(0.0, 1.78 + bounce, 0.0),
            Vec3::new(0.11, 0.15, 0.11),
            elapsed * 2.4,
            [1.0, 0.78, 0.34, 1.0],
            0.95,
        );
    }

    // Subagent helpers walking in from entrance door + open mini-laptop once seated.
    for (idx, sub) in desk.subagents.iter().enumerate() {
        add_character(
            out,
            sub.current_world,
            sub.facing_yaw,
            [0.98, 0.76, 0.34, 1.0],
            if sub.is_walking {
                WorkerMood::Completed
            } else {
                WorkerMood::Typing
            },
            elapsed + idx as f32 * 0.9,
            sub.is_walking,
            false,
            0.68,
            hash_str(&sub.name),
        );
        if !sub.is_walking {
            let laptop = sub.target_world + Vec3::new(0.0, 0.42, -0.34);
            out.add_box(
                laptop,
                Vec3::new(0.15, 0.015, 0.11),
                [0.22, 0.25, 0.28, 1.0],
                0.0,
            );
            out.add_box(
                laptop + Vec3::new(0.0, 0.09, -0.09),
                Vec3::new(0.14, 0.09, 0.012),
                [0.37, 0.83, 0.55, 1.0],
                0.78,
            );
        }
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
    is_walking: bool,
    selected: bool,
    scale: f32,
    seed: u64,
) {
    let rot = Mat3::from_rotation_y(yaw);
    let bob = if is_walking {
        (anim_t * 11.0).sin().abs() * 0.055 * scale
    } else {
        match mood {
            WorkerMood::Typing | WorkerMood::Thinking => (anim_t * 8.5).sin().abs() * 0.035 * scale,
            WorkerMood::WaitingApproval => (anim_t * 4.5).sin().abs() * 0.06 * scale,
            _ => 0.0,
        }
    };
    let head_drop = if !is_walking && mood == WorkerMood::Napping {
        -0.11 * scale
    } else {
        0.0
    };

    out.add_shadow(pos, 0.26 * scale, 0.24 * scale);

    if selected {
        out.add_box(
            pos + Vec3::new(0.0, 0.02, 0.0),
            Vec3::new(0.40 * scale, 0.02, 0.40 * scale),
            [0.44, 0.84, 0.78, 1.0],
            0.55,
        );
    }

    // Articulated left & right legs + shoes.
    let stride = if is_walking {
        (anim_t * 11.0).sin() * 0.14 * scale
    } else {
        0.0
    };
    let pants = [0.16, 0.20, 0.26, 1.0];
    let shoes = [0.24, 0.17, 0.14, 1.0];
    for (lx, lz_off) in [(-0.08 * scale, stride), (0.08 * scale, -stride)] {
        out.add_box_yaw(
            pos + rot * Vec3::new(lx, 0.21 * scale, lz_off),
            Vec3::new(0.07 * scale, 0.18 * scale, 0.09 * scale),
            yaw,
            pants,
            0.0,
        );
        out.add_box_yaw(
            pos + rot * Vec3::new(lx, 0.04 * scale, lz_off + 0.02 * scale),
            Vec3::new(0.075 * scale, 0.04 * scale, 0.11 * scale),
            yaw,
            shoes,
            0.0,
        );
    }

    // Torso.
    out.add_box_yaw(
        pos + Vec3::new(0.0, 0.56 * scale + bob, 0.0),
        Vec3::new(0.21 * scale, 0.21 * scale, 0.14 * scale),
        yaw,
        shirt_color,
        0.05,
    );

    // Articulated arms reacting to walk/mood.
    let skin = [0.95, 0.80, 0.68, 1.0];
    let (l_arm_y, l_arm_z, r_arm_y, r_arm_z) = if is_walking {
        (
            0.54 * scale + bob,
            -stride * 0.9,
            0.54 * scale + bob,
            stride * 0.9,
        )
    } else {
        match mood {
            WorkerMood::Typing => (
                0.56 * scale + bob + (anim_t * 16.0).sin() * 0.04 * scale,
                0.16 * scale,
                0.56 * scale + bob - (anim_t * 16.0).sin() * 0.04 * scale,
                0.16 * scale,
            ),
            WorkerMood::WaitingApproval => (
                0.54 * scale + bob,
                0.04 * scale,
                0.86 * scale + bob + (anim_t * 7.0).sin() * 0.08 * scale,
                0.10 * scale,
            ),
            WorkerMood::Thinking => (
                0.54 * scale + bob,
                0.04 * scale,
                0.76 * scale + bob,
                0.14 * scale,
            ),
            _ => (
                0.53 * scale + bob,
                0.03 * scale,
                0.53 * scale + bob,
                0.03 * scale,
            ),
        }
    };
    out.add_box_yaw(
        pos + rot * Vec3::new(-0.27 * scale, l_arm_y, l_arm_z),
        Vec3::new(0.06 * scale, 0.17 * scale, 0.07 * scale),
        yaw,
        shirt_color,
        0.05,
    );
    out.add_box_yaw(
        pos + rot * Vec3::new(0.27 * scale, r_arm_y, r_arm_z),
        Vec3::new(0.06 * scale, 0.17 * scale, 0.07 * scale),
        yaw,
        shirt_color,
        0.05,
    );

    // Head + eyes.
    let head_center = pos + Vec3::new(0.0, 0.96 * scale + bob + head_drop, 0.0);
    out.add_box_yaw(head_center, Vec3::splat(0.185 * scale), yaw, skin, 0.0);
    for ex in [-0.07 * scale, 0.07 * scale] {
        out.add_box_yaw(
            head_center + rot * Vec3::new(ex, 0.01 * scale, 0.188 * scale),
            Vec3::splat(0.024 * scale),
            yaw,
            [0.14, 0.16, 0.20, 1.0],
            0.0,
        );
    }

    // Deterministic hair cap & accessories (glasses or studio headphones).
    let hair_palette = [
        [0.24, 0.17, 0.13, 1.0],
        [0.45, 0.26, 0.16, 1.0],
        [0.76, 0.42, 0.20, 1.0],
        [0.86, 0.72, 0.40, 1.0],
        [0.18, 0.20, 0.24, 1.0],
    ];
    let hair_col = hair_palette[(seed as usize) % hair_palette.len()];
    let hair_h = match (seed >> 4) % 3 {
        0 => 0.06 * scale,
        1 => 0.09 * scale,
        _ => 0.07 * scale,
    };
    out.add_box_yaw(
        head_center + Vec3::new(0.0, 0.175 * scale, 0.0),
        Vec3::new(0.195 * scale, hair_h, 0.195 * scale),
        yaw,
        hair_col,
        0.0,
    );
    // Side/back hair trim.
    out.add_box_yaw(
        head_center + rot * Vec3::new(0.0, 0.02 * scale, -0.175 * scale),
        Vec3::new(0.19 * scale, 0.15 * scale, 0.03 * scale),
        yaw,
        hair_col,
        0.0,
    );
    if (seed >> 8).is_multiple_of(3) {
        // Cozy studio headphones.
        for hx in [-0.205 * scale, 0.205 * scale] {
            out.add_box_yaw(
                head_center + rot * Vec3::new(hx, 0.02 * scale, 0.0),
                Vec3::new(0.03 * scale, 0.08 * scale, 0.07 * scale),
                yaw,
                [0.24, 0.27, 0.30, 1.0],
                0.0,
            );
        }
    }

    // Floating ZZZ cubes when napping.
    if !is_walking && mood == WorkerMood::Napping {
        for zi in 0..3 {
            let phase = (anim_t * 0.65 + zi as f32 * 0.33).fract();
            let zpos = head_center + Vec3::new(0.18 + zi as f32 * 0.10, 0.24 + phase * 0.52, 0.0);
            out.add_box(
                zpos,
                Vec3::splat((0.055 - phase * 0.025) * scale),
                [0.64, 0.80, 0.96, 1.0],
                0.65,
            );
        }
    }
}

fn hash_str(s: &str) -> u64 {
    let mut h: u64 = 14695981039346656037;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(1099511628211);
    }
    h
}

fn agent_shirt_color(kind: Option<&str>) -> [f32; 4] {
    match kind.map(str::to_ascii_lowercase).as_deref() {
        Some("claude") => [0.91, 0.55, 0.34, 1.0],
        Some("codex") => [0.35, 0.80, 0.54, 1.0],
        Some("antigravity") => [0.42, 0.80, 0.76, 1.0],
        Some("muse") => [0.78, 0.62, 0.96, 1.0],
        Some("grok") => [0.60, 0.68, 0.72, 1.0],
        _ => [0.44, 0.78, 0.74, 1.0],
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
        ToolKind::Read => [0.48, 0.84, 0.78, 1.0],
        ToolKind::Edit => [0.37, 0.84, 0.55, 1.0],
        ToolKind::Execute => [1.0, 0.78, 0.34, 1.0],
        ToolKind::Search => [0.62, 0.78, 1.0, 1.0],
        ToolKind::Think => [0.82, 0.66, 1.0, 1.0],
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
            weather: WeatherKind::Rain,
            desks: vec![DeskInput {
                session_id: "s1".to_string(),
                label: "triage".to_string(),
                agent_kind: Some("antigravity".to_string()),
                mood: WorkerMood::Typing,
                tool_kind: ToolKind::Edit,
                bubble_text: Some("edit_file".to_string()),
                status_line: None,
                context_fill: 0.85,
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
