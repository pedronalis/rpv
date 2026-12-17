const LINEAR:bool=false;
fn overlay_rgb(rgb:vec3<f32>)->vec3<f32> {
 if !LINEAR {return rgb;}
 let linear=select(pow((rgb+vec3(0.055))/1.055,vec3(2.4)),rgb/12.92,rgb<=vec3(0.04045))*203.0;
 if screen.primaries==9u {
  return mat3x3(vec3(0.6274039,0.0690973,0.0163914),vec3(0.3292830,0.9195404,0.0880133),vec3(0.0433131,0.0113623,0.8955953))*linear;
 }
 return linear;
}
// `kinds`: bit k set draws the items of kind k (see the fragment shader); the others collapse.
struct Screen { width: f32, height: f32, radius: f32, shadow: f32, primaries:u32, kinds:u32 }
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
    if ((screen.kinds >> min(words[q+7u] & 255u,31u)) & 1u) == 0u { out.position = vec4(-2.0,-2.0,0.0,1.0); }
    out.local = local; out.quad = q; return out;
}
// The item's RGBA word at `at` (for pictures, where word 5 is the atlas strip offset).
fn texel_rgba(q: u32, at: vec2<i32>) -> u32 {
    let atlas = 2u+words[1u]*8u;
    let strip = words[0u] >> 2u;
    return words[atlas+words[q+5u]*strip+u32(at.y)*words[0u]+words[q+4u]+u32(at.x)];
}
fn coverage(q: u32, at: vec2<i32>) -> f32 {
    let w = i32(words[q+2u]); let h = i32(words[q+3u]);
    if at.x < 0 || at.y < 0 || at.x >= w || at.y >= h { return 0.0; }
    let atlas = 2u+words[1u]*8u;
    let strip = words[0u] >> 2u;
    let ax = words[q+4u]+u32(at.x); let ay = words[q+5u]+u32(at.y);
    let word = words[atlas+ay*strip+(ax >> 2u)];
    return f32((word >> ((ax & 3u) * 8u)) & 255u)/255.0;
}
fn unpack(color: u32) -> vec4<f32> {
    return vec4(f32(color & 255u),f32((color >> 8u) & 255u),f32((color >> 16u) & 255u),f32(color >> 24u))/255.0;
}
// Coverage of a rounded rectangle at a pixel center, from its signed distance, with a one-pixel
// antialiased edge. `ui::draw::rounded_coverage` mirrors this for the unit tests.
fn rounded(local: vec2<f32>, size: vec2<f32>, radius: f32) -> f32 {
    let r = min(radius,min(size.x,size.y)*0.5);
    let d = abs(local-size*0.5)-(size*0.5-vec2(r));
    let distance = length(max(d,vec2(0.0)))+min(max(d.x,d.y),0.0)-r;
    return clamp(0.5-distance,0.0,1.0);
}
// Kind 2: rounded rectangle filled with a two-stop gradient (premultiplied, like CSS), times a
// second alpha ramp across the gradient. Word 4 holds the second color; word 5 the radius in
// 1/16 px and the direction (bit 16: horizontal); word 7 the two mask alphas.
fn shape(q: u32, local: vec2<f32>) -> vec4<f32> {
    let size = vec2(f32(words[q+2u]),f32(words[q+3u]));
    let a = unpack(words[q+6u]); let b = unpack(words[q+4u]);
    let horizontal = (words[q+5u] & 65536u) != 0u;
    let along = clamp(select(local.y/size.y,local.x/size.x,horizontal),0.0,1.0);
    let across = clamp(select(local.x/size.x,local.y/size.y,horizontal),0.0,1.0);
    let premultiplied = mix(vec4(a.rgb*a.a,a.a),vec4(b.rgb*b.a,b.a),along);
    let ramp = mix(f32((words[q+7u] >> 8u) & 255u),f32((words[q+7u] >> 16u) & 255u),across)/255.0;
    let alpha = premultiplied.a*ramp*rounded(local,size,f32(words[q+5u] & 65535u)/16.0);
    if premultiplied.a <= 0.0 { return vec4(0.0); }
    return vec4(overlay_rgb(premultiplied.rgb/premultiplied.a)*alpha,alpha);
}
@fragment
fn fragment(input: Vertex) -> @location(0) vec4<f32> {
    let q = input.quad; let color = words[q+6u];
    let ink = vec3(f32(color & 255u),f32((color >> 8u) & 255u),f32((color >> 16u) & 255u))/255.0;
    let opacity = f32(color >> 24u)/255.0;
    // Word 7, low byte: 0 subtitle glyph (outline and shadow), 1 solid quad, 2 shape,
    // 3 interface glyph or icon (coverage only), 4 picture (straight RGBA atlas words, its
    // corner radius in the second byte of word 7).
    let kind = words[q+7u] & 255u;
    if kind == 1u { return vec4(overlay_rgb(ink)*opacity,opacity); }
    if kind == 2u { return shape(q,input.local); }
    if kind == 4u {
        let size = vec2(f32(words[q+2u]),f32(words[q+3u]));
        let c = unpack(texel_rgba(q,vec2<i32>(input.local)));
        let a = c.a*opacity*rounded(input.local,size,f32((words[q+7u] >> 8u) & 255u));
        return vec4(overlay_rgb(c.rgb)*a,a);
    }
    let at = vec2<i32>(input.local);
    let alpha = coverage(q,at)*opacity;
    if kind == 3u { return vec4(overlay_rgb(ink)*alpha,alpha); }
    var outline = 0.0;
    let radius = i32(ceil(screen.radius));
    for (var y = -radius; y <= radius; y++) { for (var x = -radius; x <= radius; x++) {
        if f32(x*x+y*y) <= screen.radius*screen.radius+0.5 { outline = max(outline,coverage(q,at+vec2(x,y))); }
    } }
    let shadow = coverage(q,at-vec2(i32(round(screen.shadow))))*0.75;
    let total = max(alpha,max(outline*0.9,shadow));
    return vec4(overlay_rgb(ink)*alpha,total);
}
