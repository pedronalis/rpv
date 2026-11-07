struct Params { screen:vec2<f32>, origin:vec2<f32>, display:vec2<f32>, size:vec2<f32>, color:vec4<f32>, rgba:u32, pad0:u32, pad1:u32, pad2:u32 }
var<immediate> p:Params;
@group(0) @binding(0) var bitmap:texture_2d<f32>;
struct Vertex { @builtin(position) position:vec4<f32>, @location(0) uv:vec2<f32> }
@vertex fn vertex(@builtin(vertex_index) index:u32)->Vertex {
    let corners=array(vec2(0.0,0.0),vec2(1.0,0.0),vec2(0.0,1.0),vec2(0.0,1.0),vec2(1.0,0.0),vec2(1.0,1.0));
    let uv=corners[index];let xy=p.origin+uv*p.display;
    var out:Vertex;out.position=vec4(xy.x/p.screen.x*2.0-1.0,1.0-xy.y/p.screen.y*2.0,0.0,1.0);out.uv=uv;return out;
}
@fragment fn fragment(v:Vertex)->@location(0) vec4<f32> {
    let at=clamp(vec2<i32>(v.uv*p.size),vec2(0),vec2<i32>(p.size)-vec2(1));
    let pixel=textureLoad(bitmap,at,0);
    if p.rgba!=0u { return vec4(pixel.rgb*pixel.a,pixel.a); }
    let alpha=pixel.r*p.color.a;
    return vec4(p.color.rgb*alpha,alpha);
}
