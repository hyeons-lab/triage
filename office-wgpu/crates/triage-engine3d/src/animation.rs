use glam::{Quat, Vec3};

use crate::transform::LocalTransform;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interpolation {
    Step,
    Linear,
}

#[derive(Debug, Clone)]
pub enum TrackOutput {
    Translation(Vec<Vec3>),
    Rotation(Vec<Quat>),
    Scale(Vec<Vec3>),
}

#[derive(Debug, Clone)]
pub struct KeyframeChannel {
    pub target: hecs::Entity,
    pub times: Vec<f32>,
    pub interpolation: Interpolation,
    pub output: TrackOutput,
}

#[derive(Debug, Clone)]
pub struct AnimationClip {
    pub name: String,
    pub duration: f32,
    pub channels: Vec<KeyframeChannel>,
}

#[derive(Debug, Clone)]
pub struct AnimationPlayer {
    pub clip: AnimationClip,
    pub elapsed: f32,
    pub speed: f32,
    pub looping: bool,
    pub playing: bool,
}

impl AnimationPlayer {
    pub fn new(clip: AnimationClip, looping: bool) -> Self {
        Self {
            clip,
            elapsed: 0.0,
            speed: 1.0,
            looping,
            playing: true,
        }
    }
}

fn find_keyframe_span(times: &[f32], t: f32) -> (usize, usize, f32) {
    if times.len() <= 1 || t <= times[0] {
        return (0, 0, 0.0);
    }
    let last = times.len() - 1;
    if t >= times[last] {
        return (last, last, 0.0);
    }
    let idx = times.partition_point(|&kt| kt <= t).saturating_sub(1);
    let next = (idx + 1).min(last);
    let span = times[next] - times[idx];
    let alpha = if span > 1e-6 {
        ((t - times[idx]) / span).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (idx, next, alpha)
}

fn sample_vec3(values: &[Vec3], times: &[f32], interp: Interpolation, t: f32) -> Option<Vec3> {
    if values.is_empty() || times.is_empty() {
        return None;
    }
    let (i0, i1, alpha) = find_keyframe_span(times, t);
    let v0 = values[i0.min(values.len() - 1)];
    if interp == Interpolation::Step || i0 == i1 {
        return Some(v0);
    }
    let v1 = values[i1.min(values.len() - 1)];
    Some(v0.lerp(v1, alpha))
}

fn sample_quat(values: &[Quat], times: &[f32], interp: Interpolation, t: f32) -> Option<Quat> {
    if values.is_empty() || times.is_empty() {
        return None;
    }
    let (i0, i1, alpha) = find_keyframe_span(times, t);
    let q0 = values[i0.min(values.len() - 1)].normalize();
    if interp == Interpolation::Step || i0 == i1 {
        return Some(q0);
    }
    let mut q1 = values[i1.min(values.len() - 1)].normalize();
    if q0.dot(q1) < 0.0 {
        q1 = -q1;
    }
    Some(q0.slerp(q1, alpha))
}

struct TransformUpdate {
    target: hecs::Entity,
    translation: Option<Vec3>,
    rotation: Option<Quat>,
    scale: Option<Vec3>,
}

pub fn step_animations(world: &mut hecs::World, dt: f32) -> bool {
    if !dt.is_finite() {
        return false;
    }
    let clamped_dt = dt.clamp(0.0, 0.1);
    let mut updates: Vec<TransformUpdate> = Vec::new();
    let mut any_playing = false;

    for (_entity, player) in world.query::<&mut AnimationPlayer>().iter() {
        if !player.playing || player.clip.duration <= 0.0 {
            continue;
        }
        any_playing = true;
        player.elapsed += clamped_dt * player.speed;
        if player.looping {
            player.elapsed = player.elapsed.rem_euclid(player.clip.duration);
        } else if player.elapsed >= player.clip.duration {
            player.elapsed = player.clip.duration;
            player.playing = false;
        }

        let t = player.elapsed;
        for ch in &player.clip.channels {
            match &ch.output {
                TrackOutput::Translation(vals) => {
                    if let Some(v) = sample_vec3(vals, &ch.times, ch.interpolation, t) {
                        updates.push(TransformUpdate {
                            target: ch.target,
                            translation: Some(v),
                            rotation: None,
                            scale: None,
                        });
                    }
                }
                TrackOutput::Rotation(vals) => {
                    if let Some(q) = sample_quat(vals, &ch.times, ch.interpolation, t) {
                        updates.push(TransformUpdate {
                            target: ch.target,
                            translation: None,
                            rotation: Some(q),
                            scale: None,
                        });
                    }
                }
                TrackOutput::Scale(vals) => {
                    if let Some(s) = sample_vec3(vals, &ch.times, ch.interpolation, t) {
                        updates.push(TransformUpdate {
                            target: ch.target,
                            translation: None,
                            rotation: None,
                            scale: Some(s),
                        });
                    }
                }
            }
        }
    }

    for upd in updates {
        if let Ok(mut local) = world.get::<&mut LocalTransform>(upd.target) {
            if let Some(v) = upd.translation {
                local.translation = v;
            }
            if let Some(q) = upd.rotation {
                local.rotation = q;
            }
            if let Some(s) = upd.scale {
                local.scale = s;
            }
        }
    }

    any_playing
}
