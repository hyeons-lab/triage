#![forbid(unsafe_code)]

use glam::{Mat4, Vec3, Vec4};

use crate::scene::{OfficeWorld, ProjectedLabel, WHITEBOARD_HIT_ID, WorkerMood};

#[derive(Debug, Clone)]
pub struct OrbitCamera {
    pub yaw: f32,
    pub pitch: f32,
    pub distance: f32,
    pub target: Vec3,
}

impl Default for OrbitCamera {
    fn default() -> Self {
        Self {
            yaw: 0.78,
            pitch: 0.56,
            distance: 16.0,
            target: Vec3::new(0.0, 0.75, 0.15),
        }
    }
}

impl OrbitCamera {
    pub fn orbit(&mut self, dx: f32, dy: f32) {
        self.yaw = (self.yaw + dx * 0.0075).rem_euclid(std::f32::consts::TAU);
        self.pitch = (self.pitch + dy * 0.0065).clamp(0.24, 1.18);
    }

    pub fn zoom(&mut self, delta: f32) {
        self.distance = (self.distance + delta).clamp(7.5, 30.0);
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn eye_position(&self) -> Vec3 {
        let cos_pitch = self.pitch.cos();
        let x = self.distance * cos_pitch * self.yaw.cos();
        let y = self.distance * self.pitch.sin();
        let z = self.distance * cos_pitch * self.yaw.sin();
        self.target + Vec3::new(x, y, z)
    }

    pub fn view_proj(&self, aspect: f32) -> Mat4 {
        let safe_aspect = aspect.max(0.25);
        let base_fov_y = 42.0_f32.to_radians();
        // Expand vertical FOV on portrait viewports so horizontal room framing stays intact.
        let fov_y = if safe_aspect < 1.0 {
            let desired_half_tan_x = (base_fov_y * 0.5).tan() * 1.45;
            let adaptive_y = 2.0 * (desired_half_tan_x / safe_aspect).atan();
            adaptive_y.clamp(base_fov_y, 85.0_f32.to_radians())
        } else {
            base_fov_y
        };
        let proj = perspective_rh(fov_y, safe_aspect, 0.2, 80.0);
        let view = look_at_rh(self.eye_position(), self.target, Vec3::Y);
        proj * view
    }

    pub fn project_point(&self, world_pos: Vec3, width: f32, height: f32) -> Option<(f32, f32)> {
        if width <= 1.0 || height <= 1.0 {
            return None;
        }
        let vp = self.view_proj(width / height);
        let clip: Vec4 = vp * world_pos.extend(1.0);
        if clip.w <= 0.05 {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        if ndc.z < 0.0 || ndc.z > 1.0 {
            return None;
        }
        let sx = (ndc.x * 0.5 + 0.5) * width;
        let sy = (1.0 - (ndc.y * 0.5 + 0.5)) * height;
        Some((sx, sy))
    }

    pub fn project_labels(
        &self,
        world: &OfficeWorld,
        width: f32,
        height: f32,
    ) -> Vec<ProjectedLabel> {
        let mut out = Vec::with_capacity(world.desks.len() + world.residents.len() + 3);

        // Whiteboard status label on the right half of the back wall.
        let whiteboard_anchor = Vec3::new(3.2, 2.65, -5.12);
        if let Some((x, y)) = self.project_point(whiteboard_anchor, width, height) {
            out.push(ProjectedLabel {
                kind: "whiteboard",
                session_id: None,
                text: format!(
                    "WHITEBOARD  Active {}  Wait {}",
                    world.active_agents, world.waiting_approvals
                ),
                bubble: world.whiteboard_metrics.clone(),
                x,
                y,
                waiting: world.waiting_approvals > 0,
                selected: false,
                error: false,
            });
        }

        // Cafe corner label.
        let cafe_anchor = Vec3::new(5.5, 1.85, -3.5);
        if let Some((x, y)) = self.project_point(cafe_anchor, width, height) {
            out.push(ProjectedLabel {
                kind: "cafe",
                session_id: None,
                text: "CAFE".to_string(),
                bubble: None,
                x,
                y,
                waiting: false,
                selected: false,
                error: false,
            });
        }

        // Lounge host label.
        let host_anchor = Vec3::new(-4.95, 1.55, 1.75);
        if let Some((x, y)) = self.project_point(host_anchor, width, height) {
            out.push(ProjectedLabel {
                kind: "host",
                session_id: None,
                text: "You (Review)".to_string(),
                bubble: None,
                x,
                y,
                waiting: world.waiting_approvals > 0,
                selected: false,
                error: false,
            });
        }

        if world.show_ambient_life {
            for res in &world.residents {
                let anchor = res.current_world + Vec3::new(0.0, 1.38, 0.0);
                if let Some((x, y)) = self.project_point(anchor, width, height) {
                    out.push(ProjectedLabel {
                        kind: "resident",
                        session_id: None,
                        text: res.data.name.clone(),
                        bubble: None,
                        x,
                        y,
                        waiting: false,
                        selected: false,
                        error: false,
                    });
                }
            }
        }

        for desk in &world.desks {
            let anchor = desk.current_worker_world + Vec3::new(0.0, 1.52, 0.0);
            if let Some((x, y)) = self.project_point(anchor, width, height) {
                out.push(ProjectedLabel {
                    kind: "session",
                    session_id: Some(desk.data.session_id.clone()),
                    text: desk.data.label.clone(),
                    bubble: desk.data.bubble_text.clone(),
                    x,
                    y,
                    waiting: desk.data.mood == WorkerMood::WaitingApproval,
                    selected: desk.data.is_selected,
                    error: desk.data.mood == WorkerMood::ErrorSpark,
                });
            }
        }
        out
    }

    pub fn hit_test(
        &self,
        tap_x: f32,
        tap_y: f32,
        width: f32,
        height: f32,
        world: &OfficeWorld,
    ) -> Option<String> {
        const MAX_RADIUS_SQ: f32 = 46.0 * 46.0;
        let mut best: Option<(f32, String)> = None;

        // Waiting characters at the lounge get first priority.
        for desk in &world.desks {
            if desk.data.mood == WorkerMood::WaitingApproval
                && let Some((sx, sy)) = self.project_point(
                    desk.current_worker_world + Vec3::new(0.0, 0.75, 0.0),
                    width,
                    height,
                )
            {
                let dx = sx - tap_x;
                let dy = sy - tap_y;
                let d2 = dx * dx + dy * dy;
                if d2 <= MAX_RADIUS_SQ && best.as_ref().is_none_or(|(b, _)| d2 < *b) {
                    best = Some((d2, desk.data.session_id.clone()));
                }
            }
        }
        if let Some((_, id)) = best {
            return Some(id);
        }

        for desk in &world.desks {
            for pt in [
                desk.desk_world + Vec3::new(0.0, 0.65, 0.0),
                desk.current_worker_world + Vec3::new(0.0, 0.75, 0.0),
            ] {
                if let Some((sx, sy)) = self.project_point(pt, width, height) {
                    let dx = sx - tap_x;
                    let dy = sy - tap_y;
                    let d2 = dx * dx + dy * dy;
                    if d2 <= MAX_RADIUS_SQ && best.as_ref().is_none_or(|(b, _)| d2 < *b) {
                        best = Some((d2, desk.data.session_id.clone()));
                    }
                }
            }
        }

        if let Some((_, id)) = best {
            return Some(id);
        }

        if let Some((wx, wy)) = self.project_point(Vec3::new(3.2, 2.34, -5.2), width, height) {
            let dx = wx - tap_x;
            let dy = wy - tap_y;
            if dx * dx + dy * dy <= 68.0 * 68.0 {
                return Some(WHITEBOARD_HIT_ID.to_string());
            }
        }

        None
    }
}

fn perspective_rh(fov_y_rad: f32, aspect: f32, z_near: f32, z_far: f32) -> Mat4 {
    let f = 1.0 / (fov_y_rad * 0.5).tan();
    let nf = 1.0 / (z_near - z_far);
    Mat4::from_cols(
        Vec4::new(f / aspect, 0.0, 0.0, 0.0),
        Vec4::new(0.0, f, 0.0, 0.0),
        Vec4::new(0.0, 0.0, z_far * nf, -1.0),
        Vec4::new(0.0, 0.0, (z_far * z_near) * nf, 0.0),
    )
}

fn look_at_rh(eye: Vec3, center: Vec3, up: Vec3) -> Mat4 {
    let f = (center - eye).normalize();
    let s = f.cross(up).normalize();
    let u = s.cross(f);
    Mat4::from_cols(
        Vec4::new(s.x, u.x, -f.x, 0.0),
        Vec4::new(s.y, u.y, -f.y, 0.0),
        Vec4::new(s.z, u.z, -f.z, 0.0),
        Vec4::new(-s.dot(eye), -u.dot(eye), f.dot(eye), 1.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{DeskInput, OfficeSceneInput, ToolKind};

    #[test]
    fn orbit_clamps_pitch_and_distance() {
        let mut cam = OrbitCamera::default();
        cam.orbit(0.0, 10000.0);
        assert!((cam.pitch - 1.18).abs() < 1e-4);
        cam.orbit(0.0, -10000.0);
        assert!((cam.pitch - 0.24).abs() < 1e-4);
        cam.zoom(-100.0);
        assert!((cam.distance - 7.5).abs() < 1e-4);
        cam.zoom(100.0);
        assert!((cam.distance - 30.0).abs() < 1e-4);
    }

    #[test]
    fn project_and_hit_test_finds_desk() {
        let cam = OrbitCamera::default();
        let mut world = OfficeWorld::default();
        world.apply_input(OfficeSceneInput {
            desks: vec![DeskInput {
                session_id: "s-pick".to_string(),
                label: "pick".to_string(),
                agent_kind: None,
                mood: WorkerMood::Typing,
                tool_kind: ToolKind::Edit,
                bubble_text: None,
                context_fill: 0.2,
                monitor_count: 1,
                active_subagents: vec![],
                desk_x: 0.55,
                desk_y: 0.55,
                worker_x: 0.55,
                worker_y: 0.62,
                is_selected: false,
            }],
            ..Default::default()
        });
        let pt = cam
            .project_point(
                world.desks[0].desk_world + Vec3::new(0.0, 0.65, 0.0),
                800.0,
                600.0,
            )
            .expect("desk should project in front of camera");
        let hit = cam.hit_test(pt.0, pt.1, 800.0, 600.0, &world);
        assert_eq!(hit.as_deref(), Some("s-pick"));
        assert_eq!(cam.hit_test(5.0, 5.0, 800.0, 600.0, &world), None);
    }

    #[test]
    fn orbit_drag_right_moves_foreground_point_right_on_screen() {
        let mut cam = OrbitCamera::default();
        let foreground = cam.target.lerp(cam.eye_position(), 0.35);
        let before = cam
            .project_point(foreground, 800.0, 600.0)
            .expect("foreground point should project");
        cam.orbit(40.0, 0.0);
        let after = cam
            .project_point(foreground, 800.0, 600.0)
            .expect("foreground point should still project");
        assert!(
            after.0 > before.0,
            "expected right drag to move foreground point right: before={}, after={}",
            before.0,
            after.0
        );
    }

    #[test]
    fn project_labels_includes_whiteboard_cafe_host_and_desks_in_viewport() {
        let cam = OrbitCamera::default();
        let mut world = OfficeWorld::default();
        world.apply_input(OfficeSceneInput {
            waiting_approvals: 1,
            active_agents: 2,
            whiteboard_metrics: Some("12k tok  $0.04".to_string()),
            desks: vec![DeskInput {
                session_id: "s-label".to_string(),
                label: "triage / label".to_string(),
                agent_kind: Some("claude".to_string()),
                mood: WorkerMood::Typing,
                tool_kind: ToolKind::Edit,
                bubble_text: Some("edit_file".to_string()),
                context_fill: 0.4,
                monitor_count: 1,
                active_subagents: vec![],
                desk_x: 0.55,
                desk_y: 0.55,
                worker_x: 0.55,
                worker_y: 0.62,
                is_selected: false,
            }],
            ..Default::default()
        });

        let labels = cam.project_labels(&world, 800.0, 600.0);
        for kind in ["whiteboard", "cafe", "host", "session"] {
            let label = labels
                .iter()
                .find(|l| l.kind == kind)
                .unwrap_or_else(|| panic!("expected label kind {kind}"));
            assert!(
                label.x >= 0.0 && label.x <= 800.0 && label.y >= 0.0 && label.y <= 600.0,
                "label {kind} out of bounds: ({}, {})",
                label.x,
                label.y
            );
        }
    }

    #[test]
    fn project_labels_fits_room_in_portrait_viewport() {
        let cam = OrbitCamera::default();
        let mut world = OfficeWorld::default();
        world.apply_input(OfficeSceneInput {
            waiting_approvals: 1,
            active_agents: 1,
            desks: vec![DeskInput {
                session_id: "s-center".to_string(),
                label: "triage / center".to_string(),
                agent_kind: Some("claude".to_string()),
                mood: WorkerMood::Typing,
                tool_kind: ToolKind::Read,
                bubble_text: None,
                context_fill: 0.3,
                monitor_count: 1,
                active_subagents: vec![],
                desk_x: 0.5,
                desk_y: 0.5,
                worker_x: 0.5,
                worker_y: 0.55,
                is_selected: false,
            }],
            ..Default::default()
        });

        let labels = cam.project_labels(&world, 420.0, 760.0);
        for kind in ["whiteboard", "cafe", "host", "session"] {
            let label = labels
                .iter()
                .find(|l| l.kind == kind)
                .unwrap_or_else(|| panic!("expected label kind {kind}"));
            assert!(
                label.x >= 0.0 && label.x <= 420.0 && label.y >= 0.0 && label.y <= 760.0,
                "portrait label {kind} out of bounds: ({}, {})",
                label.x,
                label.y
            );
        }
    }

    #[test]
    fn hit_test_detects_whiteboard_projection() {
        let cam = OrbitCamera::default();
        let world = OfficeWorld::default();
        let (wx, wy) = cam
            .project_point(Vec3::new(3.2, 2.34, -5.2), 800.0, 600.0)
            .expect("whiteboard should project");
        assert_eq!(
            cam.hit_test(wx, wy, 800.0, 600.0, &world).as_deref(),
            Some(WHITEBOARD_HIT_ID)
        );
    }
}
