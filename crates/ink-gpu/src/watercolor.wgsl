// A thin two-flux glaze: solve the Kubelka–Munk layer over white,
// then remove paper white from the RGB so the PDF supplies its own.
fn watercolor(p: vec2f, f: vec4f, color: vec3f) -> vec4f {
    let x = vec2f(1.42,0.0);
    let y = x.yx;
    let ring = vec4f(field(p-x).w,field(p+x).w,field(p-y).w,field(p+y).w);
    if f.w+dot(ring,vec4f(1.)) < 0.001 { return vec4f(0.); }
    let grain = noise(p*vec2f(1.73,2.36));
    let tooth = 0.46*grain + 0.34*noise(p*vec2f(0.85,0.39)) + 0.20*hash(floor(p*3.));
    let warp = vec2f(noise(p*0.38),noise(p*0.36+8.)) - 0.5;
    let cloud = noise(p*0.11+warp*0.38);
    let wet = max(f.z,field(p+warp).z);
    let dry = 1. - wet;
    let offset = warp * (0.46 + 0.92*dry);
    let stain = field(p+offset);
    let contact = dot(ring,vec4f(0.25));
    let paper = clamp(0.66*stain.w + 0.23*f.w + 0.11*contact,0.,1.);
    let rim = (1.-smoothstep(0.0,0.30,abs(contact-0.47))) * (0.35+0.65*dry);

    // Fine fingers along the boundary of a spreading puddle; pigment
    // collects at the front and the washed-out interior stays lighter.
    let front = noise(p*0.147+warp*0.43+cloud*0.31) - mix(0.37,0.63,wet);
    let ring_stain = exp(-front*front*310.) - 0.37*smoothstep(0.,0.15,front);
    let thickness = clamp(0.31+0.53*cloud+0.33*(tooth-0.5)+0.36*rim+0.24*ring_stain*dry,0.12,1.40);
    let absorption = -0.54*log(clamp(color,vec3f(0.015),vec3f(0.998)));
    let a = 1.+absorption/0.055;
    let b = sqrt(max(a*a-1.,vec3f(0.00001)));
    let e = exp(-0.055*thickness*b);
    let den = a*(1.-e*e)+b*(1.+e*e);
    let reflectance = (1.-e*e)/den;
    let transmission = 2.*b*e/den;
    let coat = reflectance + transmission*transmission/(1.-reflectance);
    let white = min(coat.x,min(coat.y,coat.z));
    return vec4f(max(coat-white,vec3f(0.))/max(1.-white,0.001), (1.-white)*paper);
}
