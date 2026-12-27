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
    let sun_tint = vec3<f32>(u.time_and_flags.y, u.time_and_flags.z, u.time_and_flags.w);

    // Warm loft hemisphere bounce: warm oak floor bounce below, sky tint above.
    let hemi = n.y * 0.5 + 0.5;
    let ambient = mix(vec3<f32>(0.24, 0.19, 0.15), u.ambient_color.rgb, hemi) * u.ambient_color.a;

    // Directional window / key light tinted by time of day.
    let ndl = max(dot(n, key_dir), 0.0);
    let diffuse_key = sun_tint * (ndl * key_intensity);

    // Warm studio pendant overhead fill light.
    let ceiling_vec = vec3<f32>(0.8, 5.2, -0.4) - in.world_pos;
    let ceiling_dist = length(ceiling_vec) + 0.001;
    let ceiling_atten = 1.0 / (1.0 + 0.042 * ceiling_dist * ceiling_dist);
    let ceiling_ndl = max(dot(n, ceiling_vec / ceiling_dist), 0.0);
    let ceiling_light = vec3<f32>(1.0, 0.93, 0.82) * (ceiling_ndl * ceiling_atten * 1.25);

    // Cozy lounge arc-lamp / approval amber spotlight.
    let lounge_vec = u.lounge_light_pos.xyz - in.world_pos;
    let lounge_dist = length(lounge_vec) + 0.001;
    let lounge_atten = 1.0 / (1.0 + 0.14 * lounge_dist * lounge_dist);
    let lounge_ndl = max(dot(n, lounge_vec / lounge_dist), 0.0);
    let lounge_light = vec3<f32>(1.0, 0.82, 0.46) * (lounge_ndl * lounge_atten * u.lounge_light_pos.w);

    // Subtle matte specular rim.
    let view_dir = normalize(u.camera_pos.xyz - in.world_pos);
    let half_vec = normalize(key_dir + view_dir);
    let spec = pow(max(dot(n, half_vec), 0.0), 28.0) * 0.08;

    let lit = in.color.rgb * (ambient + diffuse_key + ceiling_light + lounge_light) + vec3<f32>(spec);
    let emissive_term = in.color.rgb * in.emissive;
    let final_rgb = clamp(lit + emissive_term, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(final_rgb, in.color.a);
}
