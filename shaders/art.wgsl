// Album art pane (left panel): the picture as src/art.rs drew it, one
// texel per canvas pixel, on the panel, with the panel's frame. Its caption
// is a text layer drawn after (card.wgsl).
// (common.wgsl is prepended: Theme + stroke / wash.)

struct ArtU {
    rect: vec4<f32>, // the pane in canvas px
    img: vec4<f32>,  // the picture in canvas px (x, y, w, h), its texture's size
    q: vec4<f32>,    // x: has a picture, y: line width
};
@group(0) @binding(0) var<uniform> u: ArtU;
@group(0) @binding(1) var pic: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;

@vertex
fn vs_full(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    return vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

fn cov(d: f32, hw: f32) -> f32 {
    return clamp(hw + 0.5 - abs(d), 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) fp: vec4<f32>) -> @location(0) vec4<f32> {
    let px = fp.xy;
    let r = u.rect;
    if (px.x < r.x || px.y < r.y || px.x >= r.x + r.z || px.y >= r.y + r.w) {
        return vec4<f32>(0.0);
    }
    var col = theme.panel.rgb;
    let lw = u.q.y * 0.5;
    let frame = 0.20 * (cov(px.x - r.x, lw) + cov(px.x - r.x - r.z, lw) + cov(px.y - r.y, lw) + cov(px.y - r.y - r.w, lw));
    col = wash(col, frame, theme.grid.rgb);
    let m = u.img;
    if (u.q.x > 0.5 && px.x >= m.x && px.y >= m.y && px.x < m.x + m.z && px.y < m.y + m.w) {
        // One texel per canvas pixel: exactly the pixels art.rs drew.
        let t = textureLoad(pic, vec2<i32>(floor(px - m.xy)), 0);
        var c = t.rgb;
        if (theme.mode.w > 0.5) {
            // A monochrome display: only the picture's brightness, in the
            // phosphor's light: the trace color up to its own luminance, then
            // whitening toward the hot color, as a bright beam does.
            let lw = vec3<f32>(0.2126, 0.7152, 0.0722);
            let y = dot(c, lw);
            let ty = dot(theme.trace.rgb, lw);
            c = select(
                mix(theme.trace.rgb, theme.hot.rgb, (y - ty) / (1.0 - ty)),
                theme.trace.rgb * (y / ty),
                y <= ty,
            );
        }
        col = mix(col, c, t.a);
    }
    return vec4<f32>(col, 1.0);
}
