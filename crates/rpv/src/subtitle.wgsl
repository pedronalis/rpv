const LINEAR:bool=false;
fn overlay_rgb(rgb:vec3<f32>)->vec3<f32> {
 if !LINEAR {return rgb;}
 let linear=select(pow((rgb+vec3(0.055))/1.055,vec3(2.4)),rgb/12.92,rgb<=vec3(0.04045))*203.0;
 if p.primaries==9u {
  return mat3x3(vec3(0.6274039,0.0690973,0.0163914),vec3(0.3292830,0.9195404,0.0880133),vec3(0.0433131,0.0113623,0.8955953))*linear;
 }
 return linear;
}
struct Params { screen:vec2<f32>, origin:vec2<f32>, display:vec2<f32>, size:vec2<f32>, color:vec4<f32>, rgba:u32, offset:u32, primaries:u32, pad2:u32 }
var<immediate> p:Params;
@group(0) @binding(0) var<storage,read> bitmap:array<u32>;
struct Vertex { @builtin(position) position:vec4<f32>, @location(0) uv:vec2<f32> }
@vertex fn vertex(@builtin(vertex_index) index:u32)->Vertex {
    let corners=array(vec2(0.0,0.0),vec2(1.0,0.0),vec2(0.0,1.0),vec2(0.0,1.0),vec2(1.0,0.0),vec2(1.0,1.0));
    let uv=corners[index];let xy=p.origin+uv*p.display;
    var out:Vertex;out.position=vec4(xy.x/p.screen.x*2.0-1.0,1.0-xy.y/p.screen.y*2.0,0.0,1.0);out.uv=uv;return out;
}
@fragment fn fragment(v:Vertex)->@location(0) vec4<f32> {
    let at=clamp(vec2<i32>(v.uv*p.size),vec2(0),vec2<i32>(p.size)-vec2(1));
    let index=u32(at.y)*u32(p.size.x)+u32(at.x);
    if p.rgba!=0u {
        let pixel=unpack4x8unorm(bitmap[p.offset/4u+index]);
        return vec4(overlay_rgb(pixel.rgb)*pixel.a,pixel.a);
    }
    let byte=p.offset+index;
    let coverage=f32((bitmap[byte/4u] >> ((byte%4u)*8u)) & 255u)/255.0;
    let alpha=coverage*p.color.a;
    return vec4(overlay_rgb(p.color.rgb)*alpha,alpha);
}
