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
