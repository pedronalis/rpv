const LINEAR:bool=false;
struct Global { screen:vec2<f32>, primaries:u32, pad:u32 }
struct Quad { color:vec4<f32>, origin:vec2<f32>, display:vec2<f32>, size:vec2<f32>, rgba:u32, offset:u32 }
var<immediate> g:Global;
@group(0) @binding(0) var<storage,read> bitmap:array<u32>;
@group(0) @binding(1) var<storage,read> quads:array<Quad>;
fn overlay_rgb(rgb:vec3<f32>)->vec3<f32> {
 if !LINEAR {return rgb;}
 let linear=select(pow((rgb+vec3(0.055))/1.055,vec3(2.4)),rgb/12.92,rgb<=vec3(0.04045))*203.0;
 if g.primaries==9u {
  return mat3x3(vec3(0.6274039,0.0690973,0.0163914),vec3(0.3292830,0.9195404,0.0880133),vec3(0.0433131,0.0113623,0.8955953))*linear;
 }
 return linear;
}
struct Vertex { @builtin(position) position:vec4<f32>, @location(0) uv:vec2<f32>, @location(1) @interpolate(flat) quad:u32 }
@vertex fn vertex(@builtin(vertex_index) index:u32, @builtin(instance_index) instance:u32)->Vertex {
    let corners=array(vec2(0.0,0.0),vec2(1.0,0.0),vec2(0.0,1.0),vec2(0.0,1.0),vec2(1.0,0.0),vec2(1.0,1.0));
    let q=quads[instance];
    let uv=corners[index];let xy=q.origin+uv*q.display;
    var out:Vertex;out.position=vec4(xy.x/g.screen.x*2.0-1.0,1.0-xy.y/g.screen.y*2.0,0.0,1.0);out.uv=uv;out.quad=instance;return out;
}
@fragment fn fragment(v:Vertex)->@location(0) vec4<f32> {
    let q=quads[v.quad];
    let at=clamp(vec2<i32>(v.uv*q.size),vec2(0),vec2<i32>(q.size)-vec2(1));
    let index=u32(at.y)*u32(q.size.x)+u32(at.x);
    if q.rgba!=0u {
        let pixel=unpack4x8unorm(bitmap[q.offset/4u+index]);
        return vec4(overlay_rgb(pixel.rgb)*pixel.a,pixel.a);
    }
    let byte=q.offset+index;
    let coverage=f32((bitmap[byte/4u] >> ((byte%4u)*8u)) & 255u)/255.0;
    let alpha=coverage*q.color.a;
    return vec4(overlay_rgb(q.color.rgb)*alpha,alpha);
}
