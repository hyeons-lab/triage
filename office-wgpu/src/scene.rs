#![forbid(unsafe_code)]

use glam::Vec3;
use serde::{Deserialize, Serialize};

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
    #[serde(default = "default_true")]
    pub show_ambient_life: bool,
    #[serde(default)]
    pub waiting_approvals: u32,
    #[serde(default)]
    pub active_agents: u32,
    #[serde(default)]
    pub whiteboard_metrics: Option<String>,
    #[serde(default)]
    pub desks: Vec<DeskInput>,
    #[serde(default)]
    pub residents: Vec<ResidentInput>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone)]
pub struct DeskEntity {
    pub data: DeskInput,
    pub desk_world: Vec3,
    pub current_worker_world: Vec3,
    pub target_worker_world: Vec3,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectedLabel {
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bubble: Option<String>,
    pub x: f32,
    pub y: f32,
    pub waiting: bool,
    pub selected: bool,
    pub error: bool,
}

pub fn floor_to_world(nx: f32, ny: f32, y: f32) -> Vec3 {
    let clamped_x = nx.clamp(0.0, 1.0);
    let clamped_y = ny.clamp(0.0, 1.0);
    let wx = (clamped_x - 0.5) * 13.6;
    let wz = (clamped_y - 0.55) * 10.6;
    Vec3::new(wx, y, wz)
}

#[derive(Debug)]
pub struct OfficeWorld {
    pub sky_phase: SkyPhase,
    pub show_ambient_life: bool,
    pub waiting_approvals: u32,
    pub active_agents: u32,
    pub whiteboard_metrics: Option<String>,
    pub desks: Vec<DeskEntity>,
    pub residents: Vec<ResidentInput>,
    pub elapsed: f32,
}

impl Default for OfficeWorld {
    fn default() -> Self {
        Self {
            sky_phase: SkyPhase::Day,
            show_ambient_life: true,
            waiting_approvals: 0,
            active_agents: 0,
            whiteboard_metrics: None,
            desks: Vec::new(),
            residents: Vec::new(),
            elapsed: 0.0,
        }
    }
}

impl OfficeWorld {
    pub fn apply_input(&mut self, input: OfficeSceneInput) {
        self.sky_phase = input.sky_phase;
        self.show_ambient_life = input.show_ambient_life;
        self.waiting_approvals = input.waiting_approvals;
        self.active_agents = input.active_agents;
        self.whiteboard_metrics = input.whiteboard_metrics;
        self.residents = input.residents;

        let mut next_desks = Vec::with_capacity(input.desks.len());
        for desk in input.desks {
            let desk_world = floor_to_world(desk.desk_x, desk.desk_y, 0.0);
            let target_worker_world = floor_to_world(desk.worker_x, desk.worker_y, 0.0);
            let prev_pos = self
                .desks
                .iter()
                .find(|existing| existing.data.session_id == desk.session_id)
                .map(|existing| existing.current_worker_world)
                .unwrap_or(target_worker_world);
            next_desks.push(DeskEntity {
                data: desk,
                desk_world,
                current_worker_world: prev_pos,
                target_worker_world,
            });
        }
        self.desks = next_desks;
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let clamped_dt = dt.clamp(0.0, 0.1);
        self.elapsed += clamped_dt;
        let alpha = (clamped_dt * 6.5).clamp(0.0, 1.0);
        let mut moved = false;
        for desk in &mut self.desks {
            if desk
                .current_worker_world
                .distance_squared(desk.target_worker_world)
                > 0.0002
            {
                desk.current_worker_world = desk
                    .current_worker_world
                    .lerp(desk.target_worker_world, alpha);
                moved = true;
            } else {
                desk.current_worker_world = desk.target_worker_world;
            }
        }
        moved
    }

    pub fn cat_world_position(&self) -> Vec3 {
        let phase = (self.elapsed * 0.42).sin() * 0.5 + 0.5;
        let x = -4.9 + phase * 2.1;
        let z = 3.2 + (self.elapsed * 0.85).cos() * 0.25;
        Vec3::new(x, 0.0, z)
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
}
