use glam::{Mat4, Vec3, Vec4};

use crate::picking::Ray;

#[derive(Debug, Clone)]
pub struct OrbitCameraController {
    pub yaw: f32,
    pub pitch: f32,
    pub distance: f32,
    pub min_distance: f32,
    pub max_distance: f32,
    pub target: Vec3,
    pub fov_y_deg: f32,
    pub z_near: f32,
    pub z_far: f32,
    focus_goal: Option<(Vec3, f32)>,
}

impl Default for OrbitCameraController {
    fn default() -> Self {
        Self {
            yaw: 0.78,
            pitch: 0.56,
            distance: 14.8,
            min_distance: 5.5,
            max_distance: 32.0,
            target: Vec3::new(0.0, 0.75, 0.15),
            fov_y_deg: 42.0,
            z_near: 1.0,
            z_far: 60.0,
            focus_goal: None,
        }
    }
}

impl OrbitCameraController {
    pub fn orbit(&mut self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        self.focus_goal = None;
        self.yaw = (self.yaw + dx * 0.0075).rem_euclid(std::f32::consts::TAU);
        self.pitch = (self.pitch + dy * 0.0065).clamp(0.24, 1.18);
    }

    pub fn zoom(&mut self, delta: f32) {
        if !delta.is_finite() {
            return;
        }
        self.focus_goal = None;
        self.distance = (self.distance + delta).clamp(self.min_distance, self.max_distance);
    }

    pub fn reset(&mut self) {
        let min_d = self.min_distance;
        let max_d = self.max_distance;
        *self = Self {
            min_distance: min_d,
            max_distance: max_d,
            ..Self::default()
        };
    }

    pub fn set_focus(&mut self, target: Vec3, distance: f32) {
        if !target.is_finite() || !distance.is_finite() {
            return;
        }
        self.focus_goal = Some((target, distance.clamp(self.min_distance, self.max_distance)));
    }

    pub fn clear_focus(&mut self) {
        self.focus_goal = None;
    }

    pub fn focus_goal(&self) -> Option<(Vec3, f32)> {
        self.focus_goal
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let Some((goal_target, goal_dist)) = self.focus_goal else {
            return false;
        };
        if !dt.is_finite() {
            return true;
        }
        let clamped_dt = dt.clamp(0.0, 0.1);
        let alpha = 1.0 - (-8.5 * clamped_dt).exp();
        self.target = self.target.lerp(goal_target, alpha);
        self.distance += (goal_dist - self.distance) * alpha;
        if self.target.distance(goal_target) < 0.01 && (self.distance - goal_dist).abs() < 0.02 {
            self.target = goal_target;
            self.distance = goal_dist;
            self.focus_goal = None;
            return false;
        }
        true
    }

    pub fn eye_position(&self) -> Vec3 {
        let cos_pitch = self.pitch.cos();
        let x = self.distance * cos_pitch * self.yaw.cos();
        let y = self.distance * self.pitch.sin();
        let z = self.distance * cos_pitch * self.yaw.sin();
        self.target + Vec3::new(x, y, z)
    }

    pub fn view_proj(&self, aspect: f32) -> Mat4 {
        let safe_aspect = if aspect.is_finite() {
            aspect.max(0.25)
        } else {
            1.0
        };
        let base_fov_y = self.fov_y_deg.to_radians();
        let fov_y = if safe_aspect < 1.0 {
            let desired_half_tan_x = (base_fov_y * 0.5).tan() * 1.20;
            let adaptive_y = 2.0 * (desired_half_tan_x / safe_aspect).atan();
            adaptive_y.clamp(base_fov_y, 73.0_f32.to_radians())
        } else {
            base_fov_y
        };
        let proj = perspective_rh(fov_y, safe_aspect, self.z_near, self.z_far);
        let view = look_at_rh(self.eye_position(), self.target, Vec3::Y);
        proj * view
    }

    pub fn project_point(&self, world_pos: Vec3, width: f32, height: f32) -> Option<(f32, f32)> {
        if !world_pos.is_finite()
            || !width.is_finite()
            || !height.is_finite()
            || width <= 1.0
            || height <= 1.0
        {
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
        (sx.is_finite() && sy.is_finite()).then_some((sx, sy))
    }

    /// Generates a normalized world-space ray from viewport pixel coordinates (`top-left` origin).
    pub fn screen_to_ray(
        &self,
        screen_x: f32,
        screen_y: f32,
        width: f32,
        height: f32,
    ) -> Option<Ray> {
        if !screen_x.is_finite()
            || !screen_y.is_finite()
            || !width.is_finite()
            || !height.is_finite()
            || width <= 1.0
            || height <= 1.0
        {
            return None;
        }
        let ndc_x = (screen_x / width) * 2.0 - 1.0;
        let ndc_y = 1.0 - (screen_y / height) * 2.0;
        let inv_vp = self.view_proj(width / height).inverse();
        let near_clip = inv_vp * Vec4::new(ndc_x, ndc_y, 0.0, 1.0);
        let far_clip = inv_vp * Vec4::new(ndc_x, ndc_y, 1.0, 1.0);
        if near_clip.w.abs() < 1e-6 || far_clip.w.abs() < 1e-6 {
            return None;
        }
        let near_world = near_clip.truncate() / near_clip.w;
        let far_world = far_clip.truncate() / far_clip.w;
        let dir = (far_world - near_world).normalize_or_zero();
        if !near_world.is_finite() || !dir.is_finite() || dir.length_squared() < 1e-6 {
            return None;
        }
        Some(Ray {
            origin: near_world,
            dir,
        })
    }
}

pub(crate) fn perspective_rh(fov_y_rad: f32, aspect: f32, z_near: f32, z_far: f32) -> Mat4 {
    let f = 1.0 / (fov_y_rad * 0.5).tan();
    let nf = 1.0 / (z_near - z_far);
    Mat4::from_cols(
        Vec4::new(f / aspect, 0.0, 0.0, 0.0),
        Vec4::new(0.0, f, 0.0, 0.0),
        Vec4::new(0.0, 0.0, z_far * nf, -1.0),
        Vec4::new(0.0, 0.0, (z_far * z_near) * nf, 0.0),
    )
}

pub(crate) fn look_at_rh(eye: Vec3, center: Vec3, up: Vec3) -> Mat4 {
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
