// Shared sampling and noise helpers for the ink material functions.
// p is in logical 448 x 160 pad points, y down, the same space as frame segments.

struct InkView {
    pixel_size: vec4f,
    color: vec4f,
};

@group(0) @binding(0) var<uniform> ink_view: InkView;
@group(0) @binding(1) var ink_field_tex: texture_2d<f32>;
@group(0) @binding(2) var ink_field_sampler: sampler;

// Logical size of one output pixel.
fn pixel() -> f32 {
    return ink_view.pixel_size.x;
}

// Bilinear heightfield sample: x height, y depth, z freshness, w coverage.
fn field(p: vec2f) -> vec4f {
    let uv = clamp(p, vec2f(0.0), vec2f(448.0, 160.0)) / vec2f(448.0, 160.0);
    return textureSampleLevel(ink_field_tex, ink_field_sampler, uv, 0.0);
}

fn hash(cell: vec2f) -> f32 {
    let p = cell + ink_view.pixel_size.yz;
    var q = fract(vec3f(p.x, p.y, p.x) * vec3f(0.1031, 0.1030, 0.0973));
    q += vec3f(dot(q, q.yzx + vec3f(33.33)));
    return fract((q.x + q.y) * q.z);
}

fn noise(p: vec2f) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    let a = hash(i);
    let b = hash(i + vec2f(1.0, 0.0));
    let c = hash(i + vec2f(0.0, 1.0));
    let d = hash(i + vec2f(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

// Filter the normal across the union, never the coverage. The two pairs of
// diagonal samples soften a crease without inflating hairlines or counters.
fn surface_gradient(p: vec2f, d: f32, axial: vec4f) -> vec2f {
    let a = vec2f(d, d);
    let b = vec2f(d, -d);
    let nw = field(p-a).r;
    let se = field(p+a).r;
    let sw = field(p-b).r;
    let ne = field(p+b).r;
    return 0.5*(axial.xz-axial.yw) + 0.25*vec2f(nw+sw-ne-se, nw+ne-sw-se);
}

// Air / fluid / paper. The free surface is a pinned cap, not a bevel:
// reconstruct its normal in pad units so the light stays put at print DPI.
fn blood(p: vec2f, f: vec4f, color: vec3f) -> vec4f {
    let px = pixel();
    let under = p - vec2f(0.38, 0.96);
    let shadow = 0.27 * field(under).r + 0.17 * field(under - vec2f(0.14,0.88)).r;
    let occlusion = vec3f(0.20,0.036,0.05);
    if f.a < 0.001 { return vec4f(occlusion,shadow); }

    let d = max(px, 0.52);
    let ex = vec2f(d,0.);
    let ey = ex.yx;
    let adj = vec4f(field(p-ex).r,field(p+ex).r,field(p-ey).r,field(p+ey).r);
    let dome = 0.58*f.x + 0.105*dot(adj,vec4f(1.));
    let edge = f.g;
    let radius = clamp(10.*f.x*f.x / max(0.035,edge*(2.-edge)),0.55,11.);
    let wet = f.b;
    let slope = surface_gradient(p, d, adj) * (3.7 / d);
    let outward = slope / max(length(slope),0.0001);
    let key = dot(outward,vec2f(-0.63,-0.7766));
    let ripple = noise(p * 0.22)-0.5;
    let pool = smoothstep(0.42,0.80,dome);
    let rim = 1. - smoothstep(0.03,0.55+px*0.55,edge*radius);
    let gloss_side = smoothstep(-0.3,0.87,key);

    // Double-pass Beer–Lambert absorption over paper. The thin backlit
    // shoulder transmits ruby light; the longest path is just off the crest.
    let path = clamp(0.09 + 0.62*dome + 0.13*edge + 0.055*key + 0.14*ripple,0.,1.);
    let dye = clamp(color,vec3f(0.002),vec3f(0.995));
    let optical = 0.87 + 5.0 * path*path + 1.5*rim;
    let trans = exp(log(dye)*optical);
    let arterial = smoothstep(0.25,0.64,dye.r-max(dye.b,dye.g));
    let bounce = (1.-gloss_side) * (1.-rim) * (1.-smoothstep(0.35,0.86,edge));
    let scattering = vec3f(0.055,0.002,0.064)*arterial + 0.02*dye;
    var body = trans * (1.-0.48*rim) + scattering*(0.28 + 1.50*bounce + 0.28*wet);
    body += arterial * vec3f(0.096,0.006,0.024)*bounce;

    // The rectangular softbox throws a narrow ribbon, not a line of
    // highlights at the joints. Integrate the lobe over the pixel footprint.
    let n = normalize(vec3f(slope,1.0));
    let refl = reflect(vec3f(0.,0.,-1.),n);
    let fresnel = 0.022 + 0.978*pow(1.-n.z,5.);
    let aperture = px / radius;
    let spread = 0.052 + 0.49*aperture;
    let moving = 0.18 + 0.065*key + (0.10 + 0.09*wet)*ripple;
    let band = (edge-moving)/spread;
    let breakup = 0.31 + 0.88*noise(p*0.084) + 0.09*noise(p*0.73);
    let ribbon = exp(-band*band)*gloss_side*breakup*(0.105/spread);
    let card = pow(max(0.,dot(refl,normalize(vec3f(-0.62,-0.75,0.24)))),38.);
    let return_light = pow(max(0.,dot(refl,normalize(vec3f(0.80,0.57,0.16)))),50.);
    let grazing = fresnel*gloss_side*0.48;
    let soft = gloss_side * (1.-edge) * 0.13;
    var light = (0.91 + 0.09*wet)*(soft + grazing + 0.78*ribbon + 0.68*card + 0.31*return_light);

    // A sparse, trapped inclusion has a dark lip with a reflected crescent.
    if dome > 0.58 && edge > 0.50 {
        let cell = floor(p/5.2);
        let center = 5.2*(cell+0.30+0.40*vec2f(hash(cell+7.),hash(cell-11.)));
        let delta = p-center;
        let dist = length(delta);
        let rad = 0.25 + 0.48*hash(cell+12.);
        let lip = 1.-smoothstep(0.04,0.18+0.45*px,abs(dist-rad));
        let film = smoothstep(0.60,0.74,dome)*smoothstep(0.82,0.93,hash(cell))*lip;
        body *= 1.-0.44*film;
        light += 0.62*film*max(0.,dot(delta,vec2f(-0.6,-0.8))/max(dist,0.01));
    }
    let rgb = mix(body,vec3f(1.,0.98,0.98),clamp(light*(1.-0.4*rim),0.,0.98));
    let a = f.a + (1.-f.a)*shadow;
    return vec4f((rgb*f.a+occlusion*shadow*(1.-f.a))/max(a,0.001),a);
}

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
    let ex=vec2f(r,0.);
    let g=surface_gradient(p,r,vec4f(field(p-ex).r,field(p+ex).r,field(p-ex.yx).r,field(p+ex.yx).r));
    let n=normalize(vec3f(g*2.8/r,1.));
    let spec=pow(max(dot(n,normalize(vec3f(-0.43,-0.34,0.85))),0.),21.);
    let sheen=(0.07+0.24*f.z)*spec*(0.36+0.64*blot);
    let oxide=vec3f(0.085,0.042,0.029)*dry*pool*pool*pull;
    let a=f.w*clamp(0.90+0.12*pool+edge*(fibres-0.5)*0.32,0.,1.);
    return vec4f(mix(dye+oxide,vec3f(0.92,0.94,1.),sheen),a);
}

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

// Fullscreen material pass: straight RGBA sRGB to the Rgba8Unorm output texture.

// Browser swapchains require premultiplied alpha. Readback textures and
// WebGL2 (premultipliedAlpha: false) retain the original straight colour.
fn present(c: vec4f) -> vec4f {
    return vec4f(c.rgb * mix(1., c.a, ink_view.pixel_size.w), c.a);
}

fn ink_color() -> vec3f {
    return ink_view.color.rgb;
}

@vertex
fn vs_present(@builtin(vertex_index) vertex: u32) -> @builtin(position) vec4f {
    let x = f32((vertex << 1u) & 2u);
    let y = f32(vertex & 2u);
    return vec4f(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs_blood(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let p = pos.xy * pixel();
    let f = field(p);
    return present(blood(p, f, ink_color()));
}

@fragment
fn fs_watercolor(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let p = pos.xy * pixel();
    let f = field(p);
    return present(watercolor(p, f, ink_color()));
}

@fragment
fn fs_fountain(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let p = pos.xy * pixel();
    let f = field(p);
    if f.a <= 0.0 {
        return vec4f(0.0);
    }
    return present(fountain(p, f, ink_color()));
}

@fragment
fn fs_ballpoint(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let p = pos.xy * pixel();
    let f = field(p);
    if f.a <= 0.0 {
        return vec4f(0.0);
    }
    return present(ballpoint(p, f, ink_color()));
}
