// Linear work per fragment, no storage or access to neighbouring page pixels.
fn lens(c: vec3<f32>, p: vec2<f32>, pointer: vec2<f32>, mode: f32) -> vec3<f32> {
    let delta = p - pointer;
    let coverage = 1.0 - dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
    if mode == 1.0 {
        let shift = dot(c, vec3<f32>(0.55, -0.49, -0.06));
        return clamp(c + vec3<f32>(0.0, 0.35, 0.7) * shift, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if mode == 2.0 {
        let shade = smoothstep(23.0, 26.0, abs(delta.y));
        return mix(c, c * vec3<f32>(0.63, 0.68, 0.72), shade);
    }
    if mode == 3.0 {
        let heat = mix(vec3<f32>(0.05, 0.51, 0.68), vec3<f32>(0.88, 0.19, 0.05), smoothstep(0.15, 0.88, coverage));
        return mix(c, heat, smoothstep(0.01, 0.16, coverage));
    }
    let d = length(delta);
    let blue = mix(vec3<f32>(0.04, 0.19, 0.36), vec3<f32>(0.76, 0.96, 1.0), coverage);
    let ring = mix(blue, vec3<f32>(0.09, 0.62, 0.74), smoothstep(114.0, 115.0, d));
    return mix(ring, c, smoothstep(117.0, 118.0, d));
}
