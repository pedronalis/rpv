struct Params { width: u32, height: u32, cw: u32, ch: u32, depth: u32, full: u32, matrix: u32, packed: u32, crop_x: u32, crop_y: u32, top: u32, reserved: u32 }
var<immediate> p: Params;
@group(0) @binding(0) var y_plane: texture_2d<f32>;
@group(0) @binding(1) var u_plane: texture_2d<f32>;
@group(0) @binding(2) var v_plane: texture_2d<f32>;
@group(0) @binding(3) var<storage, read_write> pixels: array<u32>;
fn chroma(pos: vec2<u32>) -> vec2<f32> {
    let at = min(pos * vec2(p.cw,p.ch) / vec2(p.width,p.height),vec2(p.cw-1u,p.ch-1u)) + vec2(p.crop_x/2u,p.crop_y/2u);
    let scale = select(65535.0,255.0,p.depth==8u);
    var uv=vec2(textureLoad(u_plane,vec2<i32>(at),0).r,textureLoad(v_plane,vec2<i32>(at),0).r);
    if p.packed!=0u { uv=textureLoad(u_plane,vec2<i32>(at),0).rg; }
    return round(uv*scale)/select(1.0,64.0,p.depth==10u && p.top!=0u);
}
@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= p.width || id.y >= p.height { return; }
    let at = id.y * p.width + id.x;
    let scale = f32(1u << (p.depth - 8u));
    let sample_scale=select(65535.0,255.0,p.depth==8u);
    var y=round(textureLoad(y_plane,vec2<i32>(id.xy+vec2(p.crop_x,p.crop_y)),0).r*sample_scale)/select(1.0,64.0,p.depth==10u && p.top!=0u);
    let uv=chroma(id.xy);
    var u=uv.x-128.0*scale;
    var v=uv.y-128.0*scale;
    if p.full == 0u { y = (y - 16.0*scale) / (219.0*scale); u /= 224.0*scale; v /= 224.0*scale; }
    else { let maximum = f32((1u << p.depth) - 1u); y /= maximum; u /= maximum; v /= maximum; }
    var kr = 0.2126; var kb = 0.0722;
    if p.matrix == 5u || p.matrix == 6u || (p.matrix == 2u && p.height <= 576u) { kr = 0.299; kb = 0.114; }
    if p.matrix == 9u || p.matrix == 10u { kr = 0.2627; kb = 0.0593; }
    let kg = 1.0 - kr - kb;
    var rgb = clamp(vec3(y + 2.0*(1.0-kr)*v, y - 2.0*kb*(1.0-kb)/kg*u - 2.0*kr*(1.0-kr)/kg*v, y + 2.0*(1.0-kb)*u), vec3(0.0), vec3(1.0));
    let c = vec3<u32>(round(rgb * 255.0));
    pixels[at] = c.b | (c.g << 8u) | (c.r << 16u) | 0xff000000u;
}
