// A saturated slit nib. Capillary sizing pins the outline, while the
// dissolving dye moves along the long grain before it oxidises.
fn fountain(p: vec2f, f: vec4f, color: vec3f) -> vec4f {
    let px=pixel();
    let dry=1.-f.z;
    let edge=1.-smoothstep(0.02,0.42,f.y);
    let pull=noise(p*vec2f(0.95,3.0)+vec2f(3.,11.));
    let fibres=pull*0.70+0.30*noise(p*vec2f(3.5,1.1));
    let blot=noise(p*0.165+fibres*0.18);
    let pool=smoothstep(0.22,0.64,f.x)*(0.68+0.32*blot);
    let thickness=0.64+0.55*pool+0.18*edge+0.20*dry+0.21*(fibres-0.5);
    let dye=exp(log(max(color,vec3f(0.004)))*thickness);
    let r=max(0.36,px);
    let g=vec2f(field(p-vec2f(r,0.)).x-field(p+vec2f(r,0.)).x,
                field(p-vec2f(0.,r)).x-field(p+vec2f(0.,r)).x);
    let n=normalize(vec3f(g*2.8/r,1.));
    let spec=pow(max(dot(n,normalize(vec3f(-0.43,-0.34,0.85))),0.),21.);
    let sheen=(0.07+0.24*f.z)*spec*(0.36+0.64*blot);
    let oxide=vec3f(0.085,0.042,0.029)*dry*pool*pool*pull;
    let a=f.w*clamp(0.90+0.12*pool+edge*(fibres-0.5)*0.32,0.,1.);
    return vec4f(mix(dye+oxide,vec3f(0.92,0.94,1.),sheen),a);
}
