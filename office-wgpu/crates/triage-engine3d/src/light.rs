use glam::{Mat4, Vec3, Vec4};

use crate::camera::look_at_rh;

#[derive(Debug, Clone)]
pub struct DirectionalLight {
    /// Direction pointing toward the light source (normalized inside uniform preparation).
    pub direction: Vec3,
    /// Linear RGB color.
    pub color: [f32; 3],
    pub intensity: f32,
    pub shadow_ortho_half: f32,
    pub shadow_distance: f32,
    pub cast_shadows: bool,
}

impl Default for DirectionalLight {
    fn default() -> Self {
        Self {
            direction: Vec3::new(-0.35, 0.85, 0.48).normalize(),
            color: [1.0, 0.94, 0.85],
            intensity: 2.2,
            shadow_ortho_half: 11.5,
            shadow_distance: 24.0,
            cast_shadows: true,
        }
    }
}

impl DirectionalLight {
    /// Builds a right-handed orthographic `[0, 1]` WGPU clip-space matrix for directional shadows.
    pub fn light_view_proj(&self, focus: Vec3) -> Mat4 {
        let dir = if self.direction.length_squared() > 1e-6 {
            self.direction.normalize()
        } else {
            Vec3::Y
        };
        let eye = focus + dir * self.shadow_distance;
        let up = if dir.y.abs() > 0.98 { Vec3::Z } else { Vec3::Y };
        let view = look_at_rh(eye, focus, up);
        let h = self.shadow_ortho_half.max(2.0);
        let proj = orthographic_rh(-h, h, -h, h, 1.0, self.shadow_distance * 2.4);
        proj * view
    }
}

fn orthographic_rh(left: f32, right: f32, bottom: f32, top: f32, near: f32, far: f32) -> Mat4 {
    let inv_w = 1.0 / (right - left);
    let inv_h = 1.0 / (top - bottom);
    let inv_d = 1.0 / (far - near);
    Mat4::from_cols(
        Vec4::new(2.0 * inv_w, 0.0, 0.0, 0.0),
        Vec4::new(0.0, 2.0 * inv_h, 0.0, 0.0),
        Vec4::new(0.0, 0.0, -inv_d, 0.0),
        Vec4::new(
            -(right + left) * inv_w,
            -(top + bottom) * inv_h,
            -near * inv_d,
            1.0,
        ),
    )
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointLight {
    /// Linear RGB color.
    pub color: [f32; 3],
    pub intensity: f32,
    pub range: f32,
    pub enabled: bool,
}

impl Default for PointLight {
    fn default() -> Self {
        Self {
            color: [1.0, 0.88, 0.65],
            intensity: 1.5,
            range: 6.0,
            enabled: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct HemisphereAmbient {
    pub sky_color: [f32; 3],
    pub ground_color: [f32; 3],
    pub intensity: f32,
}

impl Default for HemisphereAmbient {
    fn default() -> Self {
        Self {
            sky_color: [0.48, 0.56, 0.68],
            ground_color: [0.14, 0.10, 0.07],
            intensity: 0.42,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LightingRig {
    pub sun: DirectionalLight,
    pub ambient: HemisphereAmbient,
    /// Linear RGB clear color for backdrop.
    pub clear_color: [f32; 3],
    pub shadow_focus: Vec3,
}

impl Default for LightingRig {
    fn default() -> Self {
        Self {
            sun: DirectionalLight::default(),
            ambient: HemisphereAmbient::default(),
            clear_color: [0.028, 0.032, 0.038],
            shadow_focus: Vec3::new(0.0, 0.6, -0.5),
        }
    }
}
