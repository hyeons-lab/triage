#![forbid(unsafe_code)]

use glam::Vec3;
use serde::{Deserialize, Serialize};

pub const OFFICE_DOOR_POS: Vec3 = Vec3::new(-6.6, 0.0, -2.5);
pub const WHITEBOARD_HIT_ID: &str = "__whiteboard__";
pub const PET_CAT_HIT_ID: &str = "__pet_cat__";
pub const PET_DOG_HIT_ID: &str = "__pet_dog__";
pub const CAFE_HIT_ID: &str = "__cafe__";
pub const DOOR_HIT_ID: &str = "__door__";
pub const LAMP_HIT_ID: &str = "__lamp__";
pub const WINDOW_HIT_ID: &str = "__window__";

const RESIDENT_WAYPOINTS: [Vec3; 5] = [
    Vec3::new(4.8, 0.0, -2.2),
    Vec3::new(3.2, 0.0, -3.5),
    Vec3::new(-5.6, 0.0, -3.8),
    Vec3::new(-2.8, 0.0, 2.2),
    Vec3::new(1.5, 0.0, 3.2),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkyPhase {
    Dawn,
    #[default]
    Day,
    Sunset,
    Night,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WeatherKind {
    #[default]
    Clear,
    Clouds,
    Rain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerMood {
    Typing,
    Thinking,
    WaitingApproval,
    #[default]
    Napping,
    Completed,
    ErrorSpark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Edit,
    Execute,
    Search,
    Think,
    #[default]
    Other,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DeskInput {
    pub session_id: String,
    pub label: String,
    #[serde(default)]
    pub agent_kind: Option<String>,
    #[serde(default)]
    pub mood: WorkerMood,
    #[serde(default)]
    pub tool_kind: ToolKind,
    #[serde(default)]
    pub bubble_text: Option<String>,
    #[serde(default)]
    pub status_line: Option<String>,
    #[serde(default)]
    pub context_fill: f32,
    #[serde(default = "default_monitor_count")]
    pub monitor_count: u8,
    #[serde(default)]
    pub active_subagents: Vec<String>,
    pub desk_x: f32,
    pub desk_y: f32,
    pub worker_x: f32,
    pub worker_y: f32,
    #[serde(default)]
    pub is_selected: bool,
}

fn default_monitor_count() -> u8 {
    1
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ResidentInput {
    pub id: String,
    pub name: String,
    pub color: u32,
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct OfficeSceneInput {
    #[serde(default)]
    pub sky_phase: SkyPhase,
    #[serde(default)]
    pub weather: WeatherKind,
    #[serde(default = "default_true")]
    pub show_ambient_life: bool,
    #[serde(default)]
    pub waiting_approvals: u32,
    #[serde(default)]
    pub active_agents: u32,
    #[serde(default)]
    pub whiteboard_metrics: Option<String>,
    #[serde(default)]
    pub clock_label: Option<String>,
    #[serde(default = "default_true")]
    pub lights_on: bool,
    #[serde(default)]
    pub door_open: bool,
    #[serde(default)]
    pub cat_pet_seq: u32,
    #[serde(default)]
    pub dog_pet_seq: u32,
    #[serde(default)]
    pub cafe_brew_seq: u32,
    #[serde(default)]
    pub desks: Vec<DeskInput>,
    #[serde(default)]
    pub residents: Vec<ResidentInput>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone)]
pub struct SubagentEntity {
    pub name: String,
    pub current_world: Vec3,
    pub target_world: Vec3,
    pub facing_yaw: f32,
    pub is_walking: bool,
}

#[derive(Debug, Clone)]
pub struct DeskEntity {
    pub data: DeskInput,
    pub desk_world: Vec3,
    pub current_worker_world: Vec3,
    pub target_worker_world: Vec3,
    pub facing_yaw: f32,
    pub is_walking: bool,
    pub subagents: Vec<SubagentEntity>,
}

#[derive(Debug, Clone)]
pub struct ResidentEntity {
    pub data: ResidentInput,
    pub current_world: Vec3,
    pub waypoint_index: usize,
    pub facing_yaw: f32,
    pub is_walking: bool,
    pub pause_remaining: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectedLabel {
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtext: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bubble: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mood: Option<&'static str>,
    pub x: f32,
    pub y: f32,
    pub waiting: bool,
    pub selected: bool,
    pub error: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cam_dist: Option<f32>,
}

pub fn floor_to_world(nx: f32, ny: f32, y: f32) -> Vec3 {
    let clamped_x = if nx.is_finite() {
        nx.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let clamped_y = if ny.is_finite() {
        ny.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let safe_y = if y.is_finite() { y } else { 0.0 };
    let wx = (clamped_x - 0.5) * 13.6;
    let wz = (clamped_y - 0.55) * 10.6;
    Vec3::new(wx, safe_y, wz)
}

pub const MAX_RENDERED_DESKS: usize = 12;

fn desk_mood_priority(mood: WorkerMood) -> u8 {
    match mood {
        WorkerMood::WaitingApproval => 0,
        WorkerMood::ErrorSpark => 1,
        WorkerMood::Typing | WorkerMood::Thinking => 2,
        WorkerMood::Completed | WorkerMood::Napping => 3,
    }
}

#[derive(Debug)]
pub struct OfficeWorld {
    pub sky_phase: SkyPhase,
    pub weather: WeatherKind,
    pub show_ambient_life: bool,
    pub waiting_approvals: u32,
    pub active_agents: u32,
    pub whiteboard_metrics: Option<String>,
    pub clock_label: Option<String>,
    pub lights_on: bool,
    pub door_open: bool,
    pub door_open_frac: f32,
    pub cat_pet_seq: u32,
    pub cat_happy_remaining: f32,
    pub dog_pet_seq: u32,
    pub dog_happy_remaining: f32,
    pub cafe_brew_seq: u32,
    pub cafe_brew_remaining: f32,
    pub desks: Vec<DeskEntity>,
    pub residents: Vec<ResidentEntity>,
    pub elapsed: f32,
}

impl Default for OfficeWorld {
    fn default() -> Self {
        Self {
            sky_phase: SkyPhase::Day,
            weather: WeatherKind::Clear,
            show_ambient_life: true,
            waiting_approvals: 0,
            active_agents: 0,
            whiteboard_metrics: None,
            clock_label: None,
            lights_on: true,
            door_open: false,
            door_open_frac: 0.0,
            cat_pet_seq: 0,
            cat_happy_remaining: 0.0,
            dog_pet_seq: 0,
            dog_happy_remaining: 0.0,
            cafe_brew_seq: 0,
            cafe_brew_remaining: 0.0,
            desks: Vec::new(),
            residents: Vec::new(),
            elapsed: 0.0,
        }
    }
}

impl OfficeWorld {
    pub fn apply_input(&mut self, input: OfficeSceneInput) {
        self.sky_phase = input.sky_phase;
        self.weather = input.weather;
        self.show_ambient_life = input.show_ambient_life;
        self.waiting_approvals = input.waiting_approvals;
        self.active_agents = input.active_agents;
        self.whiteboard_metrics = input.whiteboard_metrics;
        self.clock_label = input.clock_label;
        self.lights_on = input.lights_on;
        self.door_open = input.door_open;
        if input.cat_pet_seq > self.cat_pet_seq {
            self.cat_pet_seq = input.cat_pet_seq;
            self.cat_happy_remaining = 3.2;
        }
        if input.dog_pet_seq > self.dog_pet_seq {
            self.dog_pet_seq = input.dog_pet_seq;
            self.dog_happy_remaining = 3.2;
        }
        if input.cafe_brew_seq > self.cafe_brew_seq {
            self.cafe_brew_seq = input.cafe_brew_seq;
            self.cafe_brew_remaining = 3.5;
        }

        let mut next_residents = Vec::with_capacity(input.residents.len());
        for (idx, res) in input.residents.into_iter().enumerate() {
            if let Some(existing) = self.residents.iter().find(|r| r.data.id == res.id) {
                next_residents.push(ResidentEntity {
                    data: res,
                    current_world: existing.current_world,
                    waypoint_index: existing.waypoint_index,
                    facing_yaw: existing.facing_yaw,
                    is_walking: existing.is_walking,
                    pause_remaining: existing.pause_remaining,
                });
            } else {
                let start = floor_to_world(res.x, res.y, 0.0);
                let waypoint_index = idx % RESIDENT_WAYPOINTS.len();
                next_residents.push(ResidentEntity {
                    data: res,
                    current_world: start,
                    waypoint_index,
                    facing_yaw: 0.2,
                    is_walking: true,
                    pause_remaining: 0.0,
                });
            }
        }
        self.residents = next_residents;

        let mut input_desks = input.desks;
        if input_desks.len() > MAX_RENDERED_DESKS {
            let mut indexed: Vec<(usize, DeskInput)> =
                input_desks.into_iter().enumerate().collect();
            indexed.sort_by_key(|(idx, d)| (!d.is_selected, desk_mood_priority(d.mood), *idx));
            indexed.truncate(MAX_RENDERED_DESKS);
            input_desks = indexed.into_iter().map(|(_, d)| d).collect();
        }

        let mut next_desks = Vec::with_capacity(input_desks.len());
        for desk in input_desks {
            let desk_world = floor_to_world(desk.desk_x, desk.desk_y, 0.0);
            let target_worker_world = floor_to_world(desk.worker_x, desk.worker_y, 0.0);
            let existing = self
                .desks
                .iter()
                .find(|d| d.data.session_id == desk.session_id);
            let prev_pos = existing
                .map(|d| d.current_worker_world)
                .unwrap_or(target_worker_world);
            let resting_yaw = if desk.mood == WorkerMood::WaitingApproval {
                -1.25
            } else {
                std::f32::consts::PI
            };
            let facing_yaw = existing.map(|d| d.facing_yaw).unwrap_or(resting_yaw);
            let is_walking = prev_pos.distance_squared(target_worker_world) > 0.0004;

            let mut subagents = Vec::with_capacity(desk.active_subagents.len().min(3));
            for (idx, sub_name) in desk.active_subagents.iter().take(3).enumerate() {
                let target = desk_world + Vec3::new(1.18 + (idx as f32) * 0.46, 0.0, 0.42);
                let prev_sub =
                    existing.and_then(|d| d.subagents.iter().find(|s| s.name == *sub_name));
                let cur = prev_sub.map(|s| s.current_world).unwrap_or(OFFICE_DOOR_POS);
                let delta = target - cur;
                let moving = delta.length_squared() > 0.0004;
                let yaw = if moving {
                    delta.x.atan2(delta.z)
                } else {
                    std::f32::consts::PI
                };
                subagents.push(SubagentEntity {
                    name: sub_name.clone(),
                    current_world: cur,
                    target_world: target,
                    facing_yaw: yaw,
                    is_walking: moving,
                });
            }

            next_desks.push(DeskEntity {
                data: desk,
                desk_world,
                current_worker_world: prev_pos,
                target_worker_world,
                facing_yaw,
                is_walking,
                subagents,
            });
        }
        self.desks = next_desks;
    }

    pub fn step(&mut self, dt: f32) -> bool {
        if !dt.is_finite() || dt <= 0.0 {
            return false;
        }
        let clamped_dt = dt.clamp(0.0, 0.1);
        self.elapsed += clamped_dt;
        let max_step = 3.2 * clamped_dt;
        let sub_step = 2.9 * clamped_dt;
        let resident_step = 1.15 * clamped_dt;
        let mut moved = false;

        if self.cat_happy_remaining > 0.0 {
            self.cat_happy_remaining = (self.cat_happy_remaining - clamped_dt).max(0.0);
            moved = true;
        }
        if self.dog_happy_remaining > 0.0 {
            self.dog_happy_remaining = (self.dog_happy_remaining - clamped_dt).max(0.0);
            moved = true;
        }
        if self.cafe_brew_remaining > 0.0 {
            self.cafe_brew_remaining = (self.cafe_brew_remaining - clamped_dt).max(0.0);
            moved = true;
        }

        let mut near_door = false;
        for desk in &self.desks {
            if desk
                .subagents
                .iter()
                .any(|sub| sub.current_world.distance(OFFICE_DOOR_POS) < 1.8)
            {
                near_door = true;
                break;
            }
        }
        let target_door = if self.door_open || near_door {
            1.0_f32
        } else {
            0.0_f32
        };
        let door_diff = target_door - self.door_open_frac;
        if door_diff.abs() > 0.002 {
            let step = (3.0 * clamped_dt).min(door_diff.abs());
            self.door_open_frac = (self.door_open_frac + door_diff.signum() * step).clamp(0.0, 1.0);
            moved = true;
        } else {
            self.door_open_frac = target_door;
        }

        for desk in &mut self.desks {
            let resting_yaw = if desk.data.mood == WorkerMood::WaitingApproval {
                -1.25
            } else {
                std::f32::consts::PI
            };
            if advance_toward(
                &mut desk.current_worker_world,
                desk.target_worker_world,
                max_step,
                &mut desk.facing_yaw,
            ) {
                desk.is_walking = true;
                moved = true;
            } else {
                desk.is_walking = false;
                desk.facing_yaw = resting_yaw;
            }

            for sub in &mut desk.subagents {
                if advance_toward(
                    &mut sub.current_world,
                    sub.target_world,
                    sub_step,
                    &mut sub.facing_yaw,
                ) {
                    sub.is_walking = true;
                    moved = true;
                } else {
                    sub.is_walking = false;
                    sub.facing_yaw = std::f32::consts::PI;
                }
            }
        }

        for (idx, res) in self.residents.iter_mut().enumerate() {
            if res.pause_remaining > 0.0 {
                res.pause_remaining = (res.pause_remaining - clamped_dt).max(0.0);
                res.is_walking = false;
                continue;
            }
            let target = RESIDENT_WAYPOINTS[res.waypoint_index % RESIDENT_WAYPOINTS.len()];
            if advance_toward(
                &mut res.current_world,
                target,
                resident_step,
                &mut res.facing_yaw,
            ) {
                res.is_walking = true;
                moved = true;
            } else {
                res.is_walking = false;
                res.pause_remaining = 2.2 + ((idx % 3) as f32) * 0.9;
                res.waypoint_index =
                    (res.waypoint_index + 1 + (idx % 2)) % RESIDENT_WAYPOINTS.len();
            }
        }
        moved
    }

    pub fn cat_world_position(&self) -> (Vec3, f32) {
        let t = self.elapsed * 0.36;
        let x = -4.2 + t.sin() * 1.35;
        let z = 3.25 + (t * 1.6).cos() * 0.35;
        let dx = t.cos() * 1.35 * 0.36;
        let dz = -(t * 1.6).sin() * 0.35 * 0.36 * 1.6;
        (Vec3::new(x, 0.0, z), dx.atan2(dz))
    }

    pub fn dog_world_position(&self) -> (Vec3, f32) {
        let t = self.elapsed * 0.44 + 1.1;
        let x = 2.4 + t.cos() * 2.1;
        let z = 1.95 + (t * 1.2).sin() * 0.95;
        let dx = -t.sin() * 2.1 * 0.44;
        let dz = (t * 1.2).cos() * 0.95 * 0.44 * 1.2;
        (Vec3::new(x, 0.0, z), dx.atan2(dz))
    }
}

fn advance_toward(cur: &mut Vec3, target: Vec3, max_step: f32, yaw: &mut f32) -> bool {
    let delta = target - *cur;
    let dist = delta.length();
    if dist <= 0.015 {
        *cur = target;
        return false;
    }
    *yaw = delta.x.atan2(delta.z);
    if dist <= max_step {
        *cur = target;
        false
    } else {
        *cur += delta * (max_step / dist);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_interpolates_worker_between_desk_and_lounge() {
        let mut world = OfficeWorld::default();
        let desk = DeskInput {
            session_id: "s1".to_string(),
            label: "triage / main".to_string(),
            agent_kind: Some("claude".to_string()),
            mood: WorkerMood::Typing,
            tool_kind: ToolKind::Read,
            bubble_text: Some("read_file".to_string()),
            status_line: None,
            context_fill: 0.45,
            monitor_count: 2,
            active_subagents: vec!["sub-1".to_string()],
            desk_x: 0.6,
            desk_y: 0.5,
            worker_x: 0.6,
            worker_y: 0.57,
            is_selected: false,
        };
        world.apply_input(OfficeSceneInput {
            sky_phase: SkyPhase::Night,
            show_ambient_life: true,
            waiting_approvals: 0,
            desks: vec![desk.clone()],
            residents: vec![],
            ..Default::default()
        });
        let start = world.desks[0].current_worker_world;

        let mut waiting = desk;
        waiting.mood = WorkerMood::WaitingApproval;
        waiting.worker_x = 0.22;
        waiting.worker_y = 0.65;
        world.apply_input(OfficeSceneInput {
            sky_phase: SkyPhase::Night,
            show_ambient_life: true,
            waiting_approvals: 1,
            desks: vec![waiting],
            residents: vec![],
            ..Default::default()
        });
        assert_eq!(world.desks[0].current_worker_world, start);
        assert!(world.step(0.05));
        assert!(world.desks[0].current_worker_world.x < start.x);
    }

    #[test]
    fn new_subagents_enter_through_office_door_and_walk_to_desk() {
        let mut world = OfficeWorld::default();
        world.apply_input(OfficeSceneInput {
            desks: vec![DeskInput {
                session_id: "s1".to_string(),
                label: "triage / lead".to_string(),
                agent_kind: Some("claude".to_string()),
                mood: WorkerMood::Typing,
                tool_kind: ToolKind::Edit,
                bubble_text: None,
                status_line: None,
                context_fill: 0.3,
                monitor_count: 1,
                active_subagents: vec!["helper-a".to_string()],
                desk_x: 0.6,
                desk_y: 0.5,
                worker_x: 0.6,
                worker_y: 0.56,
                is_selected: false,
            }],
            ..Default::default()
        });
        let sub = &world.desks[0].subagents[0];
        assert_eq!(sub.current_world, OFFICE_DOOR_POS);
        assert!(sub.is_walking);

        world.step(0.08);
        let moved_sub = &world.desks[0].subagents[0];
        assert!(moved_sub.current_world.x > OFFICE_DOOR_POS.x);
    }

    #[test]
    fn pet_brew_and_door_timers_animate_and_decay() {
        let mut world = OfficeWorld::default();
        world.apply_input(OfficeSceneInput {
            door_open: true,
            cat_pet_seq: 1,
            dog_pet_seq: 2,
            cafe_brew_seq: 3,
            ..Default::default()
        });
        assert!(world.cat_happy_remaining > 3.0);
        assert!(world.dog_happy_remaining > 3.0);
        assert!(world.cafe_brew_remaining > 3.0);

        assert!(world.step(0.1));
        assert!(world.door_open_frac > 0.0);
        assert!(world.cat_happy_remaining < 3.2);
        assert!(world.dog_happy_remaining < 3.2);
        assert!(world.cafe_brew_remaining < 3.5);
    }

    #[test]
    fn apply_input_caps_rendered_desks_by_priority() {
        let mut world = OfficeWorld::default();
        let mut desks = Vec::new();
        for i in 0..40 {
            let (mood, is_selected) = match i {
                35 => (WorkerMood::Napping, true),
                28 => (WorkerMood::WaitingApproval, false),
                24 => (WorkerMood::ErrorSpark, false),
                _ => (WorkerMood::Completed, false),
            };
            desks.push(DeskInput {
                session_id: format!("s-{i}"),
                label: format!("Session {i}"),
                agent_kind: Some("claude".to_string()),
                mood,
                tool_kind: ToolKind::Edit,
                bubble_text: None,
                status_line: None,
                context_fill: 0.25,
                monitor_count: 1,
                active_subagents: vec![],
                desk_x: 0.5,
                desk_y: 0.5,
                worker_x: 0.5,
                worker_y: 0.56,
                is_selected,
            });
        }
        world.apply_input(OfficeSceneInput {
            desks,
            ..Default::default()
        });
        assert_eq!(world.desks.len(), MAX_RENDERED_DESKS);
        let ids: Vec<&str> = world
            .desks
            .iter()
            .map(|d| d.data.session_id.as_str())
            .collect();
        assert!(ids.contains(&"s-35"));
        assert!(ids.contains(&"s-28"));
        assert!(ids.contains(&"s-24"));
    }

    #[test]
    fn non_finite_inputs_do_not_poison_office_world_or_floor_to_world() {
        assert!(floor_to_world(f32::NAN, f32::INFINITY, f32::NEG_INFINITY).is_finite());
        let mut world = OfficeWorld::default();
        let initial_elapsed = world.elapsed;
        assert!(!world.step(f32::NAN));
        assert!(!world.step(f32::INFINITY));
        assert_eq!(world.elapsed, initial_elapsed);
    }
}
