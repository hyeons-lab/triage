#![forbid(unsafe_code)]

use glam::{Mat4, Vec3, Vec4};

use crate::scene::{
    CAFE_HIT_ID, DOOR_HIT_ID, LAMP_HIT_ID, OfficeWorld, PET_CAT_HIT_ID, PET_DOG_HIT_ID,
    ProjectedLabel, WHITEBOARD_HIT_ID, WINDOW_HIT_ID, WeatherKind, WorkerMood,
};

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
        let proj = perspective_rh(fov_y, safe_aspect, 1.0, 60.0);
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
        let mut out = Vec::with_capacity(world.desks.len() * 2 + world.residents.len() + 4);

        // SF Skyline window live time & weather badge.
        let window_anchor = Vec3::new(-2.8, 3.52, -5.12);
        if let Some((x, y)) = self.project_point(window_anchor, width, height) {
            let weather = weather_label(world.weather);
            let text = match world.clock_label.as_deref() {
                Some(clock) if !clock.trim().is_empty() => {
                    format!("SF · {} · {weather}", clock.trim())
                }
                _ => format!("SF SKYLINE · {weather}"),
            };
            out.push(ProjectedLabel {
                kind: "window",
                session_id: None,
                text,
                subtext: None,
                bubble: None,
                mood: Some("window"),
                x,
                y,
                waiting: false,
                selected: false,
                error: false,
            });
        }

        // Whiteboard status label on the right half of the back wall.
        let whiteboard_anchor = Vec3::new(3.2, 2.75, -5.12);
        if let Some((x, y)) = self.project_point(whiteboard_anchor, width, height) {
            out.push(ProjectedLabel {
                kind: "whiteboard",
                session_id: None,
                text: format!(
                    "WHITEBOARD · {} Active · {} Wait",
                    world.active_agents, world.waiting_approvals
                ),
                subtext: world.whiteboard_metrics.clone(),
                bubble: None,
                mood: Some("whiteboard"),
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
                subtext: None,
                bubble: (world.cafe_brew_remaining > 0.0)
                    .then(|| "Brewing fresh espresso!".to_string()),
                mood: Some("cafe"),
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
                text: if world.waiting_approvals > 0 {
                    "You (Review)".to_string()
                } else {
                    "You (Lounge)".to_string()
                },
                subtext: None,
                bubble: (world.waiting_approvals > 0)
                    .then(|| format!("Review {} waiting!", world.waiting_approvals)),
                mood: Some("host"),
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
                        subtext: None,
                        bubble: Some(
                            resident_activity(res.waypoint_index, res.is_walking).to_string(),
                        ),
                        mood: Some("resident"),
                        x,
                        y,
                        waiting: false,
                        selected: false,
                        error: false,
                    });
                }
            }
            if world.cat_happy_remaining > 0.0 {
                let anchor = world.cat_world_position().0 + Vec3::new(0.0, 0.85, 0.0);
                if let Some((x, y)) = self.project_point(anchor, width, height) {
                    out.push(ProjectedLabel {
                        kind: "pet",
                        session_id: None,
                        text: "Mochi".to_string(),
                        subtext: None,
                        bubble: Some("Purrr <3".to_string()),
                        mood: Some("pet"),
                        x,
                        y,
                        waiting: false,
                        selected: false,
                        error: false,
                    });
                }
            }
            if world.dog_happy_remaining > 0.0 {
                let anchor = world.dog_world_position().0 + Vec3::new(0.0, 0.95, 0.0);
                if let Some((x, y)) = self.project_point(anchor, width, height) {
                    out.push(ProjectedLabel {
                        kind: "pet",
                        session_id: None,
                        text: "Biscuit".to_string(),
                        subtext: None,
                        bubble: Some("Woof! <3".to_string()),
                        mood: Some("pet"),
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
                    subtext: desk.data.status_line.clone(),
                    bubble: desk.data.bubble_text.clone(),
                    mood: Some(mood_tag(desk.data.mood)),
                    x,
                    y,
                    waiting: desk.data.mood == WorkerMood::WaitingApproval,
                    selected: desk.data.is_selected,
                    error: desk.data.mood == WorkerMood::ErrorSpark,
                });
            }

            for sub in &desk.subagents {
                let sub_anchor = sub.current_world + Vec3::new(0.0, 1.32, 0.0);
                if let Some((x, y)) = self.project_point(sub_anchor, width, height) {
                    out.push(ProjectedLabel {
                        kind: "subagent",
                        session_id: Some(desk.data.session_id.clone()),
                        text: sub.name.clone(),
                        subtext: None,
                        bubble: Some(if sub.is_walking {
                            "Walking in...".to_string()
                        } else {
                            "Assisting".to_string()
                        }),
                        mood: Some("subagent"),
                        x,
                        y,
                        waiting: false,
                        selected: desk.data.is_selected,
                        error: false,
                    });
                }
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
            for sub in &desk.subagents {
                if let Some((sx, sy)) =
                    self.project_point(sub.current_world + Vec3::new(0.0, 0.65, 0.0), width, height)
                {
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

        if world.show_ambient_life {
            let mut pet_best: Option<(f32, &str)> = None;
            let (cat_pos, _) = world.cat_world_position();
            if let Some((cx, cy)) =
                self.project_point(cat_pos + Vec3::new(0.0, 0.25, 0.0), width, height)
            {
                let d2 = (cx - tap_x).powi(2) + (cy - tap_y).powi(2);
                if d2 <= 44.0 * 44.0 {
                    pet_best = Some((d2, PET_CAT_HIT_ID));
                }
            }
            let (dog_pos, _) = world.dog_world_position();
            if let Some((gx, gy)) =
                self.project_point(dog_pos + Vec3::new(0.0, 0.30, 0.0), width, height)
            {
                let d2 = (gx - tap_x).powi(2) + (gy - tap_y).powi(2);
                if d2 <= 46.0 * 46.0 && pet_best.as_ref().is_none_or(|(b, _)| d2 < *b) {
                    pet_best = Some((d2, PET_DOG_HIT_ID));
                }
            }
            if let Some((_, id)) = pet_best {
                return Some(id.to_string());
            }
        }

        let prop_targets: &[(Vec3, f32, &str)] = &[
            (Vec3::new(3.2, 2.34, -5.2), 68.0, WHITEBOARD_HIT_ID),
            (Vec3::new(5.5, 0.95, -3.5), 54.0, CAFE_HIT_ID),
            (Vec3::new(-7.15, 1.15, -2.5), 54.0, DOOR_HIT_ID),
            (Vec3::new(-5.95, 1.85, 0.45), 44.0, LAMP_HIT_ID),
            (Vec3::new(-2.2, 3.55, -3.65), 38.0, LAMP_HIT_ID),
            (Vec3::new(2.8, 3.55, -3.65), 38.0, LAMP_HIT_ID),
            (Vec3::new(-2.8, 2.38, -5.2), 68.0, WINDOW_HIT_ID),
        ];
        let mut prop_best: Option<(f32, &str)> = None;
        for &(anchor, radius, hit_id) in prop_targets {
            if let Some((px, py)) = self.project_point(anchor, width, height) {
                let d2 = (px - tap_x).powi(2) + (py - tap_y).powi(2);
                if d2 <= radius * radius && prop_best.as_ref().is_none_or(|(b, _)| d2 < *b) {
                    prop_best = Some((d2, hit_id));
                }
            }
        }
        prop_best.map(|(_, id)| id.to_string())
    }
}

fn weather_label(weather: WeatherKind) -> &'static str {
    match weather {
        WeatherKind::Clear => "Sunny",
        WeatherKind::Clouds => "Cloudy",
        WeatherKind::Rain => "Rain",
    }
}

fn resident_activity(waypoint_index: usize, is_walking: bool) -> &'static str {
    match (waypoint_index, is_walking) {
        (0, true) => "Heading to cafe",
        (0, false) => "Brewing espresso",
        (1, true) => "Heading to board",
        (1, false) => "Checking metrics",
        (2, true) => "Heading to shelf",
        (2, false) => "Browsing books",
        (3, true) => "Heading to lounge",
        (3, false) => "Relaxing in lounge",
        (_, true) => "Strolling office",
        (_, false) => "Chatting by desks",
    }
}

fn mood_tag(mood: WorkerMood) -> &'static str {
    match mood {
        WorkerMood::Typing => "typing",
        WorkerMood::Thinking => "thinking",
        WorkerMood::WaitingApproval => "waiting",
        WorkerMood::Napping => "napping",
        WorkerMood::Completed => "completed",
        WorkerMood::ErrorSpark => "error",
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
    use crate::scene::{DeskInput, OfficeSceneInput, ResidentInput, ToolKind};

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
                status_line: None,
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
                status_line: Some("Claude · 40% ctx".to_string()),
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
                status_line: None,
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

    #[test]
    fn project_labels_includes_window_resident_activity_and_subagents() {
        let cam = OrbitCamera::default();
        let mut world = OfficeWorld::default();
        world.apply_input(OfficeSceneInput {
            weather: WeatherKind::Clouds,
            clock_label: Some("10:15 AM".to_string()),
            show_ambient_life: true,
            waiting_approvals: 1,
            active_agents: 1,
            whiteboard_metrics: Some("24k tok · $0.08 · Tap".to_string()),
            desks: vec![DeskInput {
                session_id: "s-main".to_string(),
                label: "triage / main".to_string(),
                agent_kind: Some("claude".to_string()),
                mood: WorkerMood::Typing,
                tool_kind: ToolKind::Edit,
                bubble_text: Some("Editing renderer.rs".to_string()),
                status_line: Some("Claude · 45% ctx · 24k tok · +1 sub".to_string()),
                context_fill: 0.45,
                monitor_count: 2,
                active_subagents: vec!["researcher".to_string()],
                desk_x: 0.55,
                desk_y: 0.55,
                worker_x: 0.55,
                worker_y: 0.62,
                is_selected: true,
            }],
            residents: vec![ResidentInput {
                id: "res-1".to_string(),
                name: "Nova".to_string(),
                color: 0xff7fd1c7,
                x: 0.84,
                y: 0.34,
            }],
            ..Default::default()
        });

        let labels = cam.project_labels(&world, 1000.0, 700.0);
        let win = labels
            .iter()
            .find(|l| l.kind == "window")
            .expect("window label");
        assert!(win.text.contains("10:15 AM"));
        assert!(win.text.contains("Cloudy"));

        let wb = labels
            .iter()
            .find(|l| l.kind == "whiteboard")
            .expect("whiteboard label");
        assert_eq!(wb.subtext.as_deref(), Some("24k tok · $0.08 · Tap"));

        let host = labels
            .iter()
            .find(|l| l.kind == "host")
            .expect("host label");
        assert_eq!(host.bubble.as_deref(), Some("Review 1 waiting!"));

        let res = labels
            .iter()
            .find(|l| l.kind == "resident")
            .expect("resident label");
        assert_eq!(res.bubble.as_deref(), Some("Heading to cafe"));

        let sess = labels
            .iter()
            .find(|l| l.kind == "session")
            .expect("session label");
        assert_eq!(
            sess.subtext.as_deref(),
            Some("Claude · 45% ctx · 24k tok · +1 sub")
        );
        assert_eq!(sess.mood, Some("typing"));

        let sub = labels
            .iter()
            .find(|l| l.kind == "subagent")
            .expect("subagent label");
        assert_eq!(sub.text, "researcher");
        assert_eq!(sub.bubble.as_deref(), Some("Walking in..."));
    }

    #[test]
    fn hit_test_detects_pets_cafe_door_lamps_and_window() {
        let cam = OrbitCamera::default();
        let mut world = OfficeWorld::default();
        world.apply_input(OfficeSceneInput {
            show_ambient_life: true,
            cat_pet_seq: 1,
            dog_pet_seq: 1,
            cafe_brew_seq: 1,
            ..Default::default()
        });

        let labels = cam.project_labels(&world, 1000.0, 700.0);
        let cafe = labels
            .iter()
            .find(|l| l.kind == "cafe")
            .expect("cafe label");
        assert_eq!(cafe.bubble.as_deref(), Some("Brewing fresh espresso!"));
        assert_eq!(labels.iter().filter(|l| l.kind == "pet").count(), 2);

        let (cat_pos, _) = world.cat_world_position();
        let (dog_pos, _) = world.dog_world_position();
        for (world_pt, expected_id) in [
            (cat_pos + Vec3::new(0.0, 0.25, 0.0), PET_CAT_HIT_ID),
            (dog_pos + Vec3::new(0.0, 0.30, 0.0), PET_DOG_HIT_ID),
            (Vec3::new(5.5, 0.95, -3.5), CAFE_HIT_ID),
            (Vec3::new(-7.15, 1.15, -2.5), DOOR_HIT_ID),
            (Vec3::new(-5.95, 1.85, 0.45), LAMP_HIT_ID),
            (Vec3::new(-2.8, 2.38, -5.2), WINDOW_HIT_ID),
        ] {
            let (sx, sy) = cam
                .project_point(world_pt, 1000.0, 700.0)
                .expect("prop should project");
            assert_eq!(
                cam.hit_test(sx, sy, 1000.0, 700.0, &world).as_deref(),
                Some(expected_id)
            );
        }
    }
}
