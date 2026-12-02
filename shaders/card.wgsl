// File card in the bottom-right margin: pre-rasterized text (src/card.rs;
// R = title and values, G = captions) and a hairline rule under the title.
// Also used as a plain text layer over a panel (rule width 0), e.g. the
// return map's axis labels. Output is premultiplied, so text composites over
// whatever is below it.
// (common.wgsl is prepended: Theme.)

struct CardU {
    rect: vec4<f32>, // image placement on the canvas (x, y, w, h)
    rule: vec4<f32>, // x, y, width in canvas px; w: line width (0 = no rule)
    tape: vec4<f32>, // x: tape played (0-1); y: drag glow; z: its pad (px); w: drop latch
};
@group(0) @binding(0) var<uniform> u: CardU;
@group(0) @binding(1) var text: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;

@vertex
fn vs_full(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    return vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

// Premultiplied "over".
fn over(acc: vec4<f32>, color: vec3<f32>, a: f32) -> vec4<f32> {
    return vec4<f32>(color * a + acc.rgb * (1.0 - a), a + acc.a * (1.0 - a));
}

@fragment
fn fs(@builtin(position) fp: vec4<f32>) -> Out {
    let px = fp.xy;
    let r = u.rect;
    // While a file is dragged over the window (tape.y: 0-1), the card's
    // border lights a pad (tape.z px) outside its text: a hairline frame
    // and the faintest wash, the tape's label ready to be replaced.
    let g = u.tape.y;
    // A drop's latch (tape.w): the frame blinks bright (lit, dark, lit),
    // the label's wash with it, then falls.
    let latch = u.tape.w;
    let pad = select(0.0, u.tape.z, g > 0.002 || latch > 0.002);
    let e = vec4<f32>(r.x - pad, r.y - pad, r.z + 2.0 * pad, r.w + 2.0 * pad);
    if (px.x < e.x || px.y < e.y || px.x >= e.x + e.z || px.y >= e.y + e.w) {
        return out(vec4<f32>(0.0));
    }
    var acc = vec4<f32>(0.0);
    if (pad > 0.0) {
        let lw = max(u.rule.w, 1.0);
        let d = min(min(px.x - e.x, e.x + e.z - px.x), min(px.y - e.y, e.y + e.w - px.y));
        acc = over(acc, theme.trace.rgb, 0.035 * g + 0.045 * latch);
        let frame = clamp(lw * 0.5 + 0.5 - abs(d - lw * 0.5), 0.0, 1.0);
        let ink = mix(theme.grid.rgb, theme.trace.rgb, latch);
        acc = over(acc, ink, frame * max(0.7 * g, 0.85 * latch));
    }

    let rl = u.rule;
    if (rl.w > 0.0) {
        let in_x = clamp(px.x - rl.x + 0.5, 0.0, 1.0) * clamp(rl.x + rl.z - px.x + 0.5, 0.0, 1.0);
        let dy = abs(px.y - rl.y);
        let rule = in_x * clamp(rl.w * 0.5 + 0.5 - dy, 0.0, 1.0);
        // The played part of the tape, wound onto the left: a shade
        // brighter and three hairlines thick (odd, so it stays crisp on the
        // rule's pixel row), centered on the rule; its end anti-aliased.
        let wound = clamp(rl.x + rl.z * u.tape.x - px.x + 0.5, 0.0, 1.0);
        let thick = in_x * clamp(rl.w * 1.5 + 0.5 - dy, 0.0, 1.0);
        let ink = mix(theme.grid.rgb, theme.trace.rgb, 0.3 * wound);
        acc = over(acc, ink, mix(rule * 0.55, thick * 0.85, wound));
    }

    let size = vec2<i32>(textureDimensions(text));
    let tp = vec2<i32>(floor(px - r.xy));
    if (tp.x >= 0 && tp.y >= 0 && tp.x < size.x && tp.y < size.y) {
        let t = textureLoad(text, tp, 0).rg;
        smooth_cov = max(t.x, t.y);
        acc = over(acc, theme.grid.rgb * 0.9, t.y);
        acc = over(acc, theme.trace.rgb, t.x * 0.85);
    }
    return out(acc);
}
