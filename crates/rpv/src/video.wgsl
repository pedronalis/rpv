struct Params { width: u32, height: u32, cw: u32, ch: u32, depth: u32, full: u32, matrix: u32, packed: u32, crop_x: u32, crop_y: u32, top: u32, rotation: u32, out_w: u32, out_h: u32, shift_x: f32, shift_y: f32 }
var<immediate> p: Params;
@group(0) @binding(0) var y_plane: texture_2d<f32>;
@group(0) @binding(1) var u_plane: texture_2d<f32>;
@group(0) @binding(2) var v_plane: texture_2d<f32>;
@group(0) @binding(3) var<storage, read_write> pixels: array<u32>;
@group(0) @binding(4) var<storage, read_write> scaled_pixels: array<u32>;
fn chroma(pos: vec2<u32>) -> vec2<f32> {
    let at = min(pos * vec2(p.cw,p.ch) / vec2(p.width,p.height),vec2(p.cw-1u,p.ch-1u)) + vec2(p.crop_x/2u,p.crop_y/2u);
    let scale = select(65535.0,255.0,p.depth==8u);
    var uv: vec2<f32>;
    if p.packed != 0u {
        uv = textureLoad(u_plane, vec2<i32>(at), 0).rg;
    } else {
        uv = vec2(textureLoad(u_plane, vec2<i32>(at), 0).r, textureLoad(v_plane, vec2<i32>(at), 0).r);
    }
    return round(uv*scale)/select(1.0,64.0,p.depth==10u && p.top!=0u);
}
@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= p.width || id.y >= p.height { return; }
    var at = id.y * p.width + id.x;
    if p.rotation == 90u {
        at = id.x * p.height + (p.height - 1u - id.y);
    } else if p.rotation == 180u {
        at = (p.height - 1u - id.y) * p.width + (p.width - 1u - id.x);
    } else if p.rotation == 270u {
        at = (p.width - 1u - id.x) * p.height + id.y;
    }
    let scale = f32(1u << (p.depth - 8u));
    let sample_scale=select(65535.0,255.0,p.depth==8u);
    var y=round(textureLoad(y_plane,vec2<i32>(id.xy+vec2(p.crop_x,p.crop_y)),0).r*sample_scale)/select(1.0,64.0,p.depth==10u && p.top!=0u);
    let uv=chroma(id.xy);
    var rgb: vec3<f32>;
    if p.matrix == 0u {
        let raw = vec3(y, uv.x, uv.y);
        if p.full == 0u {
            rgb = (raw - vec3(16.0 * scale)) / (219.0 * scale);
        } else {
            rgb = raw / f32((1u << p.depth) - 1u);
        }
    } else {
        var u=uv.x-128.0*scale;
        var v=uv.y-128.0*scale;
        if p.full == 0u { y = (y - 16.0*scale) / (219.0*scale); u /= 224.0*scale; v /= 224.0*scale; }
        else { let maximum = f32((1u << p.depth) - 1u); y /= maximum; u /= maximum; v /= maximum; }
        if p.matrix == 8u {
            let tmp = y - u;
            rgb = vec3(tmp + v, y + u, tmp - v);
        } else {
            var kr = 0.2126; var kb = 0.0722;
            if p.matrix == 4u { kr = 0.30; kb = 0.11; }
            else if p.matrix == 5u || p.matrix == 6u || (p.matrix == 2u && p.height <= 576u) { kr = 0.299; kb = 0.114; }
            else if p.matrix == 7u { kr = 0.212; kb = 0.087; }
            else if p.matrix == 9u || p.matrix == 10u { kr = 0.2627; kb = 0.0593; }
            let kg = 1.0 - kr - kb;
            rgb = vec3(y + 2.0*(1.0-kr)*v, y - 2.0*kb*(1.0-kb)/kg*u - 2.0*kr*(1.0-kr)/kg*v, y + 2.0*(1.0-kb)*u);
        }
    }
    rgb = clamp(rgb, vec3(0.0), vec3(1.0));
    let c = vec3<u32>(round(rgb * 255.0));
    pixels[at] = c.b | (c.g << 8u) | (c.r << 16u) | 0xff000000u;
}
fn rot_width() -> u32 { return select(p.width, p.height, p.rotation == 90u || p.rotation == 270u); }
fn rot_height() -> u32 { return select(p.height, p.width, p.rotation == 90u || p.rotation == 270u); }
fn texel(at: vec2<i32>) -> vec4<f32> { return unpack4x8unorm(pixels[u32(at.y) * rot_width() + u32(at.x)]); }
// The picture at the display rectangle `out`, sampled `shift` source pixels away (the camera
// lock): the blit's bilinear filter, edges repeated.
@compute @workgroup_size(8, 8)
fn scaled(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= p.out_w || id.y >= p.out_h { return; }
    let rw = rot_width();
    let rh = rot_height();
    let size = vec2(f32(rw), f32(rh));
    let at = (vec2<f32>(id.xy) + 0.5) * size / vec2(f32(p.out_w), f32(p.out_h)) - 0.5 + vec2(p.shift_x, p.shift_y);
    let base = floor(at);
    let f = at - base;
    let last = vec2<i32>(i32(rw) - 1, i32(rh) - 1);
    let a = clamp(vec2<i32>(base), vec2(0), last);
    let b = clamp(vec2<i32>(base) + 1, vec2(0), last);
    let top = mix(texel(a), texel(vec2(b.x, a.y)), f.x);
    let bottom = mix(texel(vec2(a.x, b.y)), texel(b), f.x);
    scaled_pixels[id.y * p.out_w + id.x] = pack4x8unorm(mix(top, bottom, f.y));
}
