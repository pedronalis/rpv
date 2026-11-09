const LINEAR:bool=false;
fn overlay_rgb(rgb:vec3<f32>)->vec3<f32> {
 if !LINEAR {return rgb;}
 let linear=select(pow((rgb+vec3(0.055))/1.055,vec3(2.4)),rgb/12.92,rgb<=vec3(0.04045))*203.0;
 if screen.primaries==9u {
  return mat3x3(vec3(0.6274039,0.0690973,0.0163914),vec3(0.3292830,0.9195404,0.0880133),vec3(0.0433131,0.0113623,0.8955953))*linear;
 }
 return linear;
}
struct Screen { width: f32, height: f32, radius: f32, shadow: f32, primaries:u32 }
var<immediate> screen: Screen;
@group(0) @binding(0) var<storage, read> words: array<u32>;
struct Vertex { @builtin(position) position: vec4<f32>, @location(0) local: vec2<f32>, @location(1) @interpolate(flat) quad: u32 }
@vertex
fn vertex(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> Vertex {
    let corners = array(vec2(0.0,0.0),vec2(1.0,0.0),vec2(0.0,1.0),vec2(0.0,1.0),vec2(1.0,0.0),vec2(1.0,1.0));
    let q = 2u+instance*8u;
    let size = vec2(f32(words[q+2u]),f32(words[q+3u]));
    let local = corners[vertex]*size;
    let pixel = vec2(f32(bitcast<i32>(words[q])),f32(bitcast<i32>(words[q+1u])))+local;
    var out: Vertex;
    out.position = vec4(pixel.x/screen.width*2.0-1.0,1.0-pixel.y/screen.height*2.0,0.0,1.0);
    out.local = local; out.quad = q; return out;
}
fn coverage(q: u32, at: vec2<i32>) -> f32 {
    let w = i32(words[q+2u]); let h = i32(words[q+3u]);
    if at.x < 0 || at.y < 0 || at.x >= w || at.y >= h { return 0.0; }
    let atlas = 2u+words[1u]*8u;
    let ax = words[q+4u]+u32(at.x); let ay = words[q+5u]+u32(at.y);
    return f32(words[atlas+ay*words[0u]+ax])/255.0;
}
@fragment
fn fragment(input: Vertex) -> @location(0) vec4<f32> {
    let q = input.quad; let color = words[q+6u];
    let ink = vec3(f32(color & 255u),f32((color >> 8u) & 255u),f32((color >> 16u) & 255u))/255.0;
    let opacity = f32(color >> 24u)/255.0;
    if words[q+7u] != 0u { return vec4(overlay_rgb(ink)*opacity,opacity); }
    let at = vec2<i32>(input.local);
    let alpha = coverage(q,at)*opacity;
    var outline = 0.0;
    let radius = i32(ceil(screen.radius));
    for (var y = -radius; y <= radius; y++) { for (var x = -radius; x <= radius; x++) {
        if f32(x*x+y*y) <= screen.radius*screen.radius+0.5 { outline = max(outline,coverage(q,at+vec2(x,y))); }
    } }
    let shadow = coverage(q,at-vec2(i32(round(screen.shadow))))*0.75;
    let total = max(alpha,max(outline*0.9,shadow));
    return vec4(overlay_rgb(ink)*alpha,total);
}
