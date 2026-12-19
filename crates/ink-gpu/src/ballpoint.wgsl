// Rolling paste catches paper peaks first, then fills the fibres under
// pressure. The ball rides on a thinner centre rail with dark shoulders.
fn ballpoint(p: vec2f, f: vec4f, color: vec3f) -> vec4f {
    let pressure = smoothstep(0.17,0.45,f.x);
    let rail = 1.-smoothstep(0.02,0.38,abs(f.y-0.39));
    let fibres = noise(p*vec2f(1.24,3.7))*0.50 + noise(p*vec2f(2.8,0.96))*0.50;
    let grit = mix(0.50,hash(floor(p*3.8)),1.-0.52*smoothstep(0.23,0.7,pixel()));
    let tooth = 0.60*fibres+0.40*grit;
    let bite = smoothstep(0.05,0.52,tooth+0.19*pressure);
    let track = noise(p*0.61+vec2f(3.,8.));
    let goop = pressure*pressure*smoothstep(0.37,0.73,track);
    let skip = smoothstep(0.69,0.85,track)*(1.-pressure)*(1.-bite);
    let oil = 0.76 + 0.19*rail + 0.30*goop + 0.08*pressure;
    let paste = color*clamp(1.64-0.77*oil,0.56,1.07);
    let wax = (0.025+0.14*f.z)*tooth*smoothstep(0.44,0.86,f.y)*(0.6+goop);
    let opacity=clamp(0.52+0.29*bite+0.13*rail+0.26*goop+0.08*pressure-0.43*skip,0.,1.);
    return vec4f(mix(paste,vec3f(0.9,0.91,1.),wax),f.w*opacity);
}
