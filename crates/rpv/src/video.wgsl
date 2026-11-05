struct Params { width: u32, height: u32, cw: u32, ch: u32, depth: u32, full: u32, matrix: u32, uv_offset: u32 }
var<immediate> p: Params;
@group(0) @binding(0) var<storage, read> samples: array<u32>;
@group(0) @binding(1) var<storage, read_write> pixels: array<u32>;
fn chroma(plane: u32, pos: vec2<u32>) -> f32 {
    let at = min(pos * vec2(p.cw, p.ch) / vec2(p.width, p.height), vec2(p.cw - 1u, p.ch - 1u));
    return f32(samples[p.width*p.height + plane*p.cw*p.ch + at.y*p.cw + at.x]);
}
@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= p.width || id.y >= p.height { return; }
    let at = id.y * p.width + id.x;
    let scale = f32(1u << (p.depth - 8u));
    var y = f32(samples[at]);
    var u = chroma(0u, id.xy) - 128.0*scale;
    var v = chroma(1u, id.xy) - 128.0*scale;
    if p.full == 0u { y = (y - 16.0*scale) / (219.0*scale); u /= 224.0*scale; v /= 224.0*scale; }
    else { let maximum = f32((1u << p.depth) - 1u); y /= maximum; u /= maximum; v /= maximum; }
    var kr = 0.2126; var kb = 0.0722;
    if p.matrix == 5u || p.matrix == 6u || (p.matrix == 2u && p.height <= 576u) { kr = 0.299; kb = 0.114; }
    if p.matrix == 9u || p.matrix == 10u { kr = 0.2627; kb = 0.0593; }
    let kg = 1.0 - kr - kb;
    var rgb = clamp(vec3(y + 2.0*(1.0-kr)*v, y - 2.0*kb*(1.0-kb)/kg*u - 2.0*kr*(1.0-kr)/kg*v, y + 2.0*(1.0-kb)*u), vec3(0.0), vec3(1.0));
    if p.uv_offset != 0u {
        let base = p.uv_offset;
        let aw = samples[base]; let count = samples[base+1u];
        let atlas = base+2u+count*8u;
        for (var i = 0u; i < count; i++) {
            let q = base+2u+i*8u;
            let x = i32(id.x)-bitcast<i32>(samples[q]); let y = i32(id.y)-bitcast<i32>(samples[q+1u]);
            let w = samples[q+2u]; let h = samples[q+3u];
            if x < 0 || y < 0 || x >= i32(w) || y >= i32(h) { continue; }
            let color = samples[q+6u];
            let ink = vec3(f32(color & 255u), f32((color >> 8u) & 255u), f32((color >> 16u) & 255u))/255.0;
            var alpha = 1.0;
            if samples[q+7u] == 0u {
                let ax = samples[q+4u]; let ay = samples[q+5u];
                alpha = f32(samples[atlas+(ay+u32(y))*aw+ax+u32(x)])/255.0;
                var outline = 0.0;
                for (var dy = -2; dy <= 2; dy++) { for (var dx = -2; dx <= 2; dx++) {
                    if p.height < 720u && (abs(dx) > 1 || abs(dy) > 1) { continue; }
                    let px = x+dx; let py = y+dy;
                    if px >= 0 && py >= 0 && px < i32(w) && py < i32(h) {
                        outline = max(outline, f32(samples[atlas+(ay+u32(py))*aw+ax+u32(px)])/255.0);
                    }
                } }
                var shadow = 0.0;
                if x >= 2 && y >= 2 { shadow = f32(samples[atlas+(ay+u32(y-2))*aw+ax+u32(x-2)])/255.0; }
                rgb *= 1.0-max(outline*0.9, shadow*0.7);
            }
            rgb = mix(rgb, ink, alpha*f32(color >> 24u)/255.0);
        }
    }
    let c = vec3<u32>(round(rgb * 255.0));
    pixels[at] = c.b | (c.g << 8u) | (c.r << 16u) | 0xff000000u;
}
