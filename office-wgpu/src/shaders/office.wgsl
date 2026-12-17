struct Uniforms {
    view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
    ambient_color: vec4<f32>,
    key_dir_and_intensity: vec4<f32>,
    lounge_light_pos: vec4<f32>,
    time_and_flags: vec4<f32>,
}

@group(0) @binding(0)
var<uniform> u: Uniforms;

struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) emissive: f32,
}

struct VertexOutput {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) emissive: f32,
}

@vertex
fn vs_main(in: VertexInput) -> VertexOutput {
    var out: VertexOutput;
    out.clip_pos = u.view_proj * vec4<f32>(in.position, 1.0);
    out.world_pos = in.position;
    out.world_normal = normalize(in.normal);
    out.color = in.color;
    out.emissive = in.emissive;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let n = normalize(in.world_normal);
    let key_dir = normalize(u.key_dir_and_intensity.xyz);
    let key_intensity = u.key_dir_and_intensity.w;

    // Hemisphere ambient: sky tint above, warm slate bounce below.
    let hemi = n.y * 0.5 + 0.5;
    let ambient = mix(vec3<f32>(0.09, 0.12, 0.13), u.ambient_color.rgb, hemi) * u.ambient_color.a;

    // Directional key light.
    let ndl = max(dot(n, key_dir), 0.0);
    let diffuse_key = vec3<f32>(1.0, 0.96, 0.90) * (ndl * key_intensity);

    // Warm overhead center fill light.
    let ceiling_vec = vec3<f32>(1.2, 5.2, 0.2) - in.world_pos;
    let ceiling_dist = length(ceiling_vec) + 0.001;
    let ceiling_atten = 1.0 / (1.0 + 0.055 * ceiling_dist * ceiling_dist);
    let ceiling_ndl = max(dot(n, ceiling_vec / ceiling_dist), 0.0);
    let ceiling_light = vec3<f32>(0.92, 0.96, 1.0) * (ceiling_ndl * ceiling_atten * 1.15);

    // Lounge amber waiting spotlight.
    let lounge_vec = u.lounge_light_pos.xyz - in.world_pos;
    let lounge_dist = length(lounge_vec) + 0.001;
    let lounge_atten = 1.0 / (1.0 + 0.18 * lounge_dist * lounge_dist);
    let lounge_ndl = max(dot(n, lounge_vec / lounge_dist), 0.0);
    let lounge_light = vec3<f32>(1.0, 0.78, 0.34) * (lounge_ndl * lounge_atten * u.lounge_light_pos.w);

    // Subtle specular rim.
    let view_dir = normalize(u.camera_pos.xyz - in.world_pos);
    let half_vec = normalize(key_dir + view_dir);
    let spec = pow(max(dot(n, half_vec), 0.0), 24.0) * 0.10;

    let lit = in.color.rgb * (ambient + diffuse_key + ceiling_light + lounge_light) + vec3<f32>(spec);
    let emissive_term = in.color.rgb * in.emissive;
    let final_rgb = clamp(lit + emissive_term, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(final_rgb, in.color.a);
}
