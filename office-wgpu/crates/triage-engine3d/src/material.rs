use crate::assets::TextureHandle;

/// Converts a single sRGB channel [0, 1] into linear RGB space.
pub fn srgb_to_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

pub fn rgb_srgb_to_linear(rgb: [f32; 3]) -> [f32; 3] {
    [
        srgb_to_linear(rgb[0]),
        srgb_to_linear(rgb[1]),
        srgb_to_linear(rgb[2]),
    ]
}

pub fn rgba_srgb_to_linear(rgba: [f32; 4]) -> [f32; 4] {
    [
        srgb_to_linear(rgba[0]),
        srgb_to_linear(rgba[1]),
        srgb_to_linear(rgba[2]),
        rgba[3].clamp(0.0, 1.0),
    ]
}

#[derive(Debug, Clone, PartialEq)]
pub struct PbrMaterial {
    /// Base albedo color in linear RGB + alpha.
    pub base_color: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
    /// Emissive color in linear RGB.
    pub emissive: [f32; 3],
    pub emissive_strength: f32,
    pub base_color_texture: Option<TextureHandle>,
    pub cast_shadows: bool,
    pub receive_shadows: bool,
}

impl Default for PbrMaterial {
    fn default() -> Self {
        Self {
            base_color: [1.0, 1.0, 1.0, 1.0],
            metallic: 0.0,
            roughness: 0.72,
            emissive: [0.0, 0.0, 0.0],
            emissive_strength: 0.0,
            base_color_texture: None,
            cast_shadows: true,
            receive_shadows: true,
        }
    }
}

impl PbrMaterial {
    pub fn matte_srgb(rgba: [f32; 4]) -> Self {
        Self {
            base_color: rgba_srgb_to_linear(rgba),
            metallic: 0.0,
            roughness: 0.82,
            ..Default::default()
        }
    }

    pub fn satin_srgb(rgba: [f32; 4], roughness: f32) -> Self {
        Self {
            base_color: rgba_srgb_to_linear(rgba),
            metallic: 0.04,
            roughness: roughness.clamp(0.06, 1.0),
            ..Default::default()
        }
    }

    pub fn metal_srgb(rgba: [f32; 4], roughness: f32) -> Self {
        Self {
            base_color: rgba_srgb_to_linear(rgba),
            metallic: 0.92,
            roughness: roughness.clamp(0.06, 1.0),
            ..Default::default()
        }
    }

    pub fn emissive_srgb(rgba: [f32; 4], strength: f32) -> Self {
        let lin = rgba_srgb_to_linear(rgba);
        Self {
            base_color: lin,
            metallic: 0.0,
            roughness: 0.45,
            emissive: [lin[0], lin[1], lin[2]],
            emissive_strength: strength.max(0.0),
            cast_shadows: false,
            ..Default::default()
        }
    }
}
