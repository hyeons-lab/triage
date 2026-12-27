struct ShadowUniforms {
    light_view_proj: mat4x4<f32>,
}

@group(0) @binding(0)
var<uniform> u: ShadowUniforms;

struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) _normal: vec3<f32>,
    @location(2) _uv: vec2<f32>,
    @location(3) _color: vec4<f32>,
}

struct InstanceInput {
    @location(4) model_col0: vec4<f32>,
    @location(5) model_col1: vec4<f32>,
    @location(6) model_col2: vec4<f32>,
    @location(7) model_col3: vec4<f32>,
    @location(8) _base_color: vec4<f32>,
    @location(9) _pbr_params: vec4<f32>,
    @location(10) _emissive_flags: vec4<f32>,
}

@vertex
fn vs_shadow(in: VertexInput, inst: InstanceInput) -> @builtin(position) vec4<f32> {
    let model = mat4x4<f32>(
        inst.model_col0,
        inst.model_col1,
        inst.model_col2,
        inst.model_col3,
    );
    let world_pos = model * vec4<f32>(in.position, 1.0);
    return u.light_view_proj * world_pos;
}
