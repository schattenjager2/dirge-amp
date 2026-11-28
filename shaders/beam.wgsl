// Goniometer beam. Each instance is one segment of the beam's path between two
// sub-samples. The fragment shader evaluates the exact time-integral of a
// Gaussian spot moving at constant speed along that segment, so brightness is
// proportional to how long the beam dwells at each point (like a real CRT), and
// consecutive segments join seamlessly with no bright dots at the joints.
//
// Output channels (all additive, each with its own persistence decay):
//   r: fast layer energy
//   g: slow layer energy (a long-afterglow phosphor's second layer)
//   b: energy weighted by stereo position, so hue can follow pan

struct BeamU {
    params: vec4<f32>, // x: target width (px), y: spot sigma (px), z: gain, w: target height (px)
};
@group(0) @binding(0) var<uniform> u: BeamU;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) p: vec2<f32>,
    @location(1) @interpolate(flat) a: vec2<f32>,
    @location(2) @interpolate(flat) b: vec2<f32>,
    @location(3) @interpolate(flat) e: f32,
    @location(4) @interpolate(flat) pan: f32,
};

@vertex
fn vs_beam(
    @builtin(vertex_index) vi: u32,
    @location(0) a: vec2<f32>,
    @location(1) b: vec2<f32>,
    @location(2) e: f32,
    @location(3) pan: f32,
) -> VOut {
    let r = 4.0 * u.params.y + 1.0;
    let d = b - a;
    let len = length(d);
    var dir = vec2<f32>(1.0, 0.0);
    if (len > 1e-4) {
        dir = d / len;
    }
    let nrm = vec2<f32>(-dir.y, dir.x);
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, -1.0), vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
    );
    let c = corners[vi];
    let p = a + dir * mix(-r, len + r, c.x) + nrm * (c.y * r);
    var o: VOut;
    o.pos = vec4<f32>(p.x / u.params.x * 2.0 - 1.0, 1.0 - p.y / u.params.w * 2.0, 0.0, 1.0);
    o.p = p;
    o.a = a;
    o.b = b;
    o.e = e;
    o.pan = pan;
    return o;
}

// Abramowitz & Stegun 7.1.26, max error 1.5e-7.
fn erf(x: f32) -> f32 {
    let ax = abs(x);
    let t = 1.0 / (1.0 + 0.3275911 * ax);
    let y = 1.0 - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t
        + 0.254829592) * t * exp(-ax * ax);
    return sign(x) * y;
}

@fragment
fn fs_beam(i: VOut) -> @location(0) vec4<f32> {
    let sigma = u.params.y;
    let d = i.b - i.a;
    let len = length(d);
    let q = i.p - i.a;
    let g0 = 1.0 / (6.2831853 * sigma * sigma);
    var v: f32;
    if (len < 1e-3) {
        v = g0 * exp(-dot(q, q) / (2.0 * sigma * sigma));
    } else {
        let dir = d / len;
        let along = dot(q, dir);
        let perp = q.x * dir.y - q.y * dir.x;
        let k = 0.70710678 / sigma;
        v = g0 * exp(-perp * perp / (2.0 * sigma * sigma))
            * sigma * 1.2533141 * (erf(along * k) - erf((along - len) * k)) / len;
    }
    let x = v * i.e * u.params.z;
    return vec4<f32>(x, x, x * i.pan, 1.0);
}

// Persistence: a fullscreen pass whose blend state multiplies the existing
// contents by a constant (set per frame from the persistence time).
@vertex
fn vs_full(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    return vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs_decay() -> @location(0) vec4<f32> {
    return vec4<f32>(0.0);
}
