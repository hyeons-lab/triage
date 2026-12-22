struct PointLightGpu {
    pos_range: vec4<f32>,
    color_intensity: vec4<f32>,
}

struct SceneUniforms {
    view_proj: mat4x4<f32>,
    light_view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
    sun_dir_intensity: vec4<f32>,
    sun_color_bias: vec4<f32>,
    ambient_sky_intensity: vec4<f32>,
    ambient_ground_texel: vec4<f32>,
    counts: vec4<u32>,
    point_lights: array<PointLightGpu, 8>,
}

@group(0) @binding(0)
var<uniform> scene: SceneUniforms;

@group(0) @binding(1)
var shadow_map: texture_depth_2d;

@group(0) @binding(2)
var shadow_sampler: sampler_comparison;

@group(1) @binding(0)
var base_tex: texture_2d<f32>;

@group(1) @binding(1)
var base_sampler: sampler;

struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
}

struct InstanceInput {
    @location(4) model_col0: vec4<f32>,
    @location(5) model_col1: vec4<f32>,
    @location(6) model_col2: vec4<f32>,
    @location(7) model_col3: vec4<f32>,
    @location(8) base_color: vec4<f32>,
    @location(9) pbr_params: vec4<f32>,
    @location(10) emissive_flags: vec4<f32>,
}

struct VertexOutput {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) albedo: vec4<f32>,
    @location(4) pbr_params: vec4<f32>,
    @location(5) emissive_flags: vec4<f32>,
}

const PI: f32 = 3.14159265359;

@vertex
fn vs_main(in: VertexInput, inst: InstanceInput) -> VertexOutput {
    let model = mat4x4<f32>(
        inst.model_col0,
        inst.model_col1,
        inst.model_col2,
        inst.model_col3,
    );
    let world_pos4 = model * vec4<f32>(in.position, 1.0);

    // Analytic 3x3 cofactor normal matrix avoids extra vertex attributes for instancing.
    let m = mat3x3<f32>(
        inst.model_col0.xyz,
        inst.model_col1.xyz,
        inst.model_col2.xyz,
    );
    let c0 = cross(m[1], m[2]);
    let c1 = cross(m[2], m[0]);
    let c2 = cross(m[0], m[1]);
    let det = dot(m[0], c0);
    let safe_inv_det = select(1.0, 1.0 / det, abs(det) > 1e-6);
    let normal_mat = mat3x3<f32>(c0, c1, c2) * safe_inv_det;

    var out: VertexOutput;
    out.clip_pos = scene.view_proj * world_pos4;
    out.world_pos = world_pos4.xyz;
    out.world_normal = normalize(normal_mat * in.normal);
    out.uv = in.uv;
    out.albedo = in.color * inst.base_color;
    out.pbr_params = inst.pbr_params;
    out.emissive_flags = inst.emissive_flags;
    return out;
}

fn distribution_ggx(n_dot_h: f32, roughness: f32) -> f32 {
    let a = roughness * roughness;
    let a2 = a * a;
    let denom = (n_dot_h * n_dot_h) * (a2 - 1.0) + 1.0;
    return a2 / (PI * denom * denom + 1e-5);
}

fn geometry_schlick_ggx(n_dot_v: f32, roughness: f32) -> f32 {
    let r = roughness + 1.0;
    let k = (r * r) / 8.0;
    return n_dot_v / (n_dot_v * (1.0 - k) + k + 1e-5);
}

fn geometry_smith(n_dot_v: f32, n_dot_l: f32, roughness: f32) -> f32 {
    return geometry_schlick_ggx(n_dot_v, roughness) * geometry_schlick_ggx(n_dot_l, roughness);
}

fn fresnel_schlick(cos_theta: f32, f0: vec3<f32>) -> vec3<f32> {
    let m = clamp(1.0 - cos_theta, 0.0, 1.0);
    let m2 = m * m;
    return f0 + (vec3<f32>(1.0) - f0) * (m2 * m2 * m);
}

fn sample_shadow(world_pos: vec3<f32>, n_dot_l: f32, receive_shadow: f32) -> f32 {
    if scene.counts.y == 0u || receive_shadow < 0.5 {
        return 1.0;
    }
    let light_clip = scene.light_view_proj * vec4<f32>(world_pos, 1.0);
    let proj = light_clip.xyz / max(light_clip.w, 1e-5);
    let uv = vec2<f32>(proj.x * 0.5 + 0.5, 0.5 - proj.y * 0.5);
    let bias = max(scene.sun_color_bias.w * (1.0 - n_dot_l), 0.0012);
    let compare_depth = proj.z - bias;
    let texel = scene.ambient_ground_texel.w;

    // 4-tap rotated Poisson-like PCF kernel (fast on both desktop Metal and mobile Vulkan/GLES).
    var vis = 0.0;
    vis += textureSampleCompareLevel(shadow_map, shadow_sampler, uv + vec2<f32>(-0.6, -0.3) * texel, compare_depth);
    vis += textureSampleCompareLevel(shadow_map, shadow_sampler, uv + vec2<f32>(0.4, -0.6) * texel, compare_depth);
    vis += textureSampleCompareLevel(shadow_map, shadow_sampler, uv + vec2<f32>(-0.4, 0.6) * texel, compare_depth);
    vis += textureSampleCompareLevel(shadow_map, shadow_sampler, uv + vec2<f32>(0.6, 0.3) * texel, compare_depth);
    let pcf = vis * 0.25;

    let in_bounds = uv.x >= 0.0 && uv.x <= 1.0 && uv.y >= 0.0 && uv.y <= 1.0 && proj.z >= 0.0 && proj.z <= 1.0;
    return select(1.0, pcf, in_bounds);
}

fn eval_brdf(
    n: vec3<f32>,
    v: vec3<f32>,
    l: vec3<f32>,
    albedo: vec3<f32>,
    metallic: f32,
    roughness: f32,
    radiance: vec3<f32>,
) -> vec3<f32> {
    let n_dot_l = max(dot(n, l), 0.0);
    if n_dot_l <= 0.0 {
        return vec3<f32>(0.0);
    }
    let h = normalize(v + l);
    let n_dot_v = max(dot(n, v), 0.001);
    let n_dot_h = max(dot(n, h), 0.0);
    let h_dot_v = max(dot(h, v), 0.0);

    let f0 = mix(vec3<f32>(0.04), albedo, metallic);
    let ndf = distribution_ggx(n_dot_h, roughness);
    let g = geometry_smith(n_dot_v, n_dot_l, roughness);
    let f = fresnel_schlick(h_dot_v, f0);

    let spec = (ndf * g * f) / (4.0 * n_dot_v * n_dot_l + 0.001);
    let kd = (vec3<f32>(1.0) - f) * (1.0 - metallic);
    return (kd * albedo / PI + spec) * radiance * n_dot_l;
}

fn aces_tonemap(x: vec3<f32>) -> vec3<f32> {
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    return clamp((x * (a * x + b)) / (x * (c * x + d) + e), vec3<f32>(0.0), vec3<f32>(1.0));
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let tex_sample = textureSample(base_tex, base_sampler, in.uv);
    let albedo = in.albedo.rgb * tex_sample.rgb;
    let alpha = in.albedo.a * tex_sample.a;

    let metallic = clamp(in.pbr_params.x, 0.0, 1.0);
    let roughness = clamp(in.pbr_params.y, 0.06, 1.0);
    let hover = clamp(in.pbr_params.z, 0.0, 1.0);

    let n = normalize(in.world_normal);
    let v = normalize(scene.camera_pos.xyz - in.world_pos);
    let sun_dir = normalize(scene.sun_dir_intensity.xyz);
    let sun_radiance = scene.sun_color_bias.rgb * scene.sun_dir_intensity.w;
    let n_dot_l = max(dot(n, sun_dir), 0.0);

    let shadow_vis = sample_shadow(in.world_pos, n_dot_l, in.emissive_flags.w);
    var lo = eval_brdf(n, v, sun_dir, albedo, metallic, roughness, sun_radiance) * shadow_vis;

    let point_count = min(scene.counts.x, 8u);
    for (var i = 0u; i < point_count; i = i + 1u) {
        let pl = scene.point_lights[i];
        let to_light = pl.pos_range.xyz - in.world_pos;
        let dist = length(to_light);
        let range = max(pl.pos_range.w, 0.1);
        if dist < range {
            let l = to_light / max(dist, 1e-4);
            let falloff = clamp(1.0 - (dist / range) * (dist / range), 0.0, 1.0);
            let atten = (falloff * falloff) / (1.0 + 0.18 * dist * dist);
            let radiance = pl.color_intensity.rgb * pl.color_intensity.w * atten;
            lo += eval_brdf(n, v, l, albedo, metallic, roughness, radiance);
        }
    }

    let hemi = n.y * 0.5 + 0.5;
    let hemi_color = mix(scene.ambient_ground_texel.rgb, scene.ambient_sky_intensity.rgb, hemi);
    let ambient = hemi_color * scene.ambient_sky_intensity.w * albedo * (1.0 - 0.35 * metallic);

    let emissive = in.emissive_flags.rgb;
    let rim = pow(clamp(1.0 - max(dot(n, v), 0.0), 0.0, 1.0), 2.5);
    let hover_glow = vec3<f32>(0.36, 0.88, 0.82) * (hover * (0.28 + 0.95 * rim));

    let hdr = ambient + lo + emissive + hover_glow;
    let ldr = aces_tonemap(hdr);
    let out_rgb = select(ldr, pow(ldr, vec3<f32>(1.0 / 2.2)), scene.counts.z != 0u);
    return vec4<f32>(out_rgb, alpha);
}
