struct FrameUniforms {
    view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
    // x = camo_scale, y = camo_rot_rad, z = camo_wear, w = tank_camo_enabled (0 or 1)
    camo_params: vec4<f32>,
    // x = view_mode (0..6), y = light_yaw_rad, z = exposure, w = symmetry_guide (0 or 1)
    display_params: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u_frame: FrameUniforms;

@group(1) @binding(0) var t_albedo: texture_2d<f32>;
@group(1) @binding(1) var t_mr: texture_2d<f32>;
@group(1) @binding(2) var t_normal: texture_2d<f32>;
@group(1) @binding(3) var t_camo: texture_2d<f32>;
@group(1) @binding(4) var s_linear: sampler;

struct VertexIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) tangent: vec4<f32>,
    @location(3) uv: vec2<f32>,
};

struct VertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) world_tangent: vec4<f32>,
    @location(3) uv: vec2<f32>,
};

@vertex
fn vs_main(in: VertexIn) -> VertexOut {
    var out: VertexOut;
    out.clip_pos = u_frame.view_proj * vec4<f32>(in.position, 1.0);
    out.world_pos = in.position;
    out.world_normal = in.normal;
    out.world_tangent = in.tangent;
    out.uv = in.uv;
    return out;
}

const PI: f32 = 3.14159265359;

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    return pow(max(c, vec3<f32>(0.0)), vec3<f32>(2.2));
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    return pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.2));
}

fn aces_tonemap(x: vec3<f32>) -> vec3<f32> {
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    return clamp((x * (a * x + b)) / (x * (c * x + d) + e), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn distribution_ggx(n_dot_h: f32, roughness: f32) -> f32 {
    let a = roughness * roughness;
    let a2 = a * a;
    let denom = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    return a2 / max(PI * denom * denom, 0.0001);
}

fn geometry_schlick_ggx(n_dot_v: f32, roughness: f32) -> f32 {
    let r = roughness + 1.0;
    let k = (r * r) / 8.0;
    return n_dot_v / max(n_dot_v * (1.0 - k) + k, 0.0001);
}

fn geometry_smith(n_dot_v: f32, n_dot_l: f32, roughness: f32) -> f32 {
    return geometry_schlick_ggx(n_dot_v, roughness) * geometry_schlick_ggx(n_dot_l, roughness);
}

fn fresnel_schlick(cos_theta: f32, f0: vec3<f32>) -> vec3<f32> {
    return f0 + (vec3<f32>(1.0) - f0) * pow(clamp(1.0 - cos_theta, 0.0, 1.0), 5.0);
}

fn eval_dir_light(
    n: vec3<f32>,
    v: vec3<f32>,
    l: vec3<f32>,
    radiance: vec3<f32>,
    albedo: vec3<f32>,
    roughness: f32,
    metallic: f32,
    f0: vec3<f32>,
) -> vec3<f32> {
    let n_dot_l = max(dot(n, l), 0.0);
    if n_dot_l <= 0.0 {
        return vec3<f32>(0.0);
    }
    let h = normalize(v + l);
    let n_dot_v = max(dot(n, v), 0.001);
    let n_dot_h = max(dot(n, h), 0.0);
    let h_dot_v = max(dot(h, v), 0.0);

    let ndf = distribution_ggx(n_dot_h, roughness);
    let g = geometry_smith(n_dot_v, n_dot_l, roughness);
    let f = fresnel_schlick(h_dot_v, f0);

    let specular = (ndf * g * f) / max(4.0 * n_dot_v * n_dot_l, 0.001);
    let kd = (vec3<f32>(1.0) - f) * (1.0 - metallic);
    return (kd * albedo / PI + specular) * radiance * n_dot_l;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let albedo_sample = textureSample(t_albedo, s_linear, in.uv);
    let mr_sample = textureSample(t_mr, s_linear, in.uv);
    let nrm_sample = textureSample(t_normal, s_linear, in.uv);

    let camo_passthrough = albedo_sample.a;
    let roughness = clamp(mr_sample.g, 0.04, 1.0);
    let metallic = clamp(mr_sample.b, 0.0, 1.0);
    let mode = u32(u_frame.display_params.x + 0.5);

    // Punch transparent bullet-hole cutouts when previewing aircraft `_c_dmg` textures
    if u_frame.camera_pos.w > 0.5 && u_frame.camo_params.w < 0.5 && mode != 2u && mode != 6u && camo_passthrough < 0.12 {
        discard;
    }

    // Tank camo compositor: verified WT polarity (alpha=0 blocks camo -> custom paint, alpha=1 lets camo through)
    var base_srgb = albedo_sample.rgb;
    if u_frame.camo_params.w > 0.5 {
        let scale = max(u_frame.camo_params.x, 0.1) * 4.0;
        let rot = u_frame.camo_params.y;
        let c = cos(rot);
        let s = sin(rot);
        let centered = in.uv - vec2<f32>(0.5, 0.5);
        let camo_uv = vec2<f32>(
            centered.x * c - centered.y * s,
            centered.x * s + centered.y * c,
        ) * scale + vec2<f32>(0.5, 0.5);
        let camo_rgb = textureSample(t_camo, s_linear, camo_uv).rgb;
        let wear = clamp(u_frame.camo_params.z, 0.0, 1.0);
        // Modulate tileable camo slightly by base surface luminance & wear
        let base_luma = dot(base_srgb, vec3<f32>(0.299, 0.587, 0.114));
        let worn_camo = mix(camo_rgb * clamp(0.65 + base_luma * 0.7, 0.4, 1.25), base_srgb, wear * 0.35);
        base_srgb = mix(base_srgb, worn_camo, camo_passthrough);
    }

    // Channel solo debug modes (Hotkeys 2..7)
    if mode == 1u {
        return vec4<f32>(base_srgb, 1.0);
    }
    if mode == 2u {
        return vec4<f32>(vec3<f32>(camo_passthrough), 1.0);
    }
    if mode == 3u {
        return vec4<f32>(vec3<f32>(roughness), 1.0);
    }
    if mode == 4u {
        return vec4<f32>(vec3<f32>(metallic), 1.0);
    }
    if mode == 5u {
        return vec4<f32>(nrm_sample.rgb, 1.0);
    }
    if mode == 6u {
        let grid = floor(in.uv * 16.0);
        let checker = ((i32(grid.x) + i32(grid.y)) & 1) == 0;
        let col = select(vec3<f32>(0.18, 0.22, 0.28), vec3<f32>(0.78, 0.82, 0.86), checker);
        let uv_tint = vec3<f32>(fract(in.uv.x), fract(in.uv.y), 0.25);
        return vec4<f32>(mix(col, uv_tint, 0.35), 1.0);
    }

    // Reconstruct world-space normal via MikkTSpace TBN
    let ng = normalize(in.world_normal);
    let t_raw = in.world_tangent.xyz;
    let t_len = length(t_raw);
    var n = ng;
    if t_len > 0.001 {
        let t = normalize(t_raw - ng * dot(ng, t_raw));
        let b = cross(ng, t) * in.world_tangent.w;
        let tn = normalize(nrm_sample.rgb * 2.0 - vec3<f32>(1.0));
        n = normalize(t * tn.x + b * tn.y + ng * tn.z);
    }

    let v = normalize(u_frame.camera_pos.xyz - in.world_pos);
    let albedo = srgb_to_linear(base_srgb);
    let f0 = mix(vec3<f32>(0.04), albedo, metallic);

    // Hangar daylight lighting rig (rotatable sun key + cool sky fill + subtle rim)
    let yaw = u_frame.display_params.y;
    let key_dir = normalize(vec3<f32>(cos(yaw) * 0.75, 0.65, sin(yaw) * 0.75));
    let fill_dir = normalize(vec3<f32>(-key_dir.x, 0.45, -key_dir.z));
    let rim_dir = normalize(vec3<f32>(0.0, 0.3, -1.0));

    var color = vec3<f32>(0.0);
    color += eval_dir_light(n, v, key_dir, vec3<f32>(2.8, 2.65, 2.45), albedo, roughness, metallic, f0);
    color += eval_dir_light(n, v, fill_dir, vec3<f32>(0.65, 0.80, 1.05), albedo, roughness, metallic, f0);
    color += eval_dir_light(n, v, rim_dir, vec3<f32>(0.55, 0.60, 0.70), albedo, roughness, metallic, f0);

    // Hemisphere sky/ground ambient + metal environment approximation
    let hemi = n.y * 0.5 + 0.5;
    let env_diffuse = mix(vec3<f32>(0.16, 0.15, 0.13), vec3<f32>(0.36, 0.44, 0.58), hemi);
    let r_vec = reflect(-v, n);
    let r_hemi = r_vec.y * 0.5 + 0.5;
    let env_spec = mix(vec3<f32>(0.18, 0.17, 0.15), vec3<f32>(0.65, 0.78, 0.95), r_hemi);
    let f_env = fresnel_schlick(max(dot(n, v), 0.0), f0);
    let kd_env = (vec3<f32>(1.0) - f_env) * (1.0 - metallic);
    color += kd_env * albedo * env_diffuse + f_env * env_spec * (1.0 - roughness * 0.75);

    // Optional X = 0 longitudinal symmetry centerline guide
    if u_frame.display_params.w > 0.5 && abs(in.world_pos.x) < 0.015 {
        color = mix(color, vec3<f32>(0.2, 0.9, 1.0), 0.45);
    }

    let exposed = color * max(u_frame.display_params.z, 0.1);
    return vec4<f32>(linear_to_srgb(aces_tonemap(exposed)), 1.0);
}
