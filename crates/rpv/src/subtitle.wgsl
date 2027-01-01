const LINEAR:bool=false;
struct Global { screen:vec2<f32>, primaries:u32, hdr_nits:f32 }
struct Quad { color:vec4<f32>, origin:vec2<f32>, display:vec2<f32>, size:vec2<f32>, rgba:u32, offset:u32 }
var<immediate> g:Global;
@group(0) @binding(0) var<storage,read> bitmap:array<u32>;
@group(0) @binding(1) var<storage,read> quads:array<Quad>;
fn overlay_rgb(rgb:vec3<f32>)->vec3<f32> {
 if !LINEAR {return rgb;}
 let nits=select(203.0,g.hdr_nits,g.hdr_nits>0.0);
 let linear=select(pow((rgb+vec3(0.055))/1.055,vec3(2.4)),rgb/12.92,rgb<=vec3(0.04045))*nits;
 if g.primaries==9u {
  return mat3x3(vec3(0.6274039,0.0690973,0.0163914),vec3(0.3292830,0.9195404,0.0880133),vec3(0.0433131,0.0113623,0.8955953))*linear;
 }
 return linear;
}
fn mitchell(x_in:f32)->f32 {
 let x=abs(x_in);
 if x<1.0 {return (7.0*x*x*x-12.0*x*x+5.3333335)/6.0;}
 if x<2.0 {return (-2.3333333*x*x*x+12.0*x*x-20.0*x+10.666667)/6.0;}
 return 0.0;
}
fn fetch_rgba(q:Quad,at:vec2<i32>,hi:vec2<i32>)->vec4<f32> {
 let c=clamp(at,vec2(0),hi);
 let idx=u32(c.y)*u32(q.size.x)+u32(c.x);
 return unpack4x8unorm(bitmap[q.offset/4u+idx]);
}
fn fetch_r8(q:Quad,at:vec2<i32>,hi:vec2<i32>)->f32 {
 let c=clamp(at,vec2(0),hi);
 let idx=u32(c.y)*u32(q.size.x)+u32(c.x);
 let byte=q.offset+idx;
 return f32((bitmap[byte/4u]>>((byte%4u)*8u))&255u)/255.0;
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
    let hi=max(vec2<i32>(q.size)-vec2(1),vec2(0));
    let unscaled=abs(q.display.x-q.size.x)<=0.5 && abs(q.display.y-q.size.y)<=0.5;
    if q.rgba!=0u {
        if unscaled {
            let pixel=fetch_rgba(q,vec2<i32>(v.uv*q.size),hi);
            return vec4(overlay_rgb(pixel.rgb)*pixel.a,pixel.a);
        }
        let src=v.uv*q.size-vec2(0.5);
        let base=vec2<i32>(floor(src));
        let f=src-vec2<f32>(base);
        var sum=vec4(0.0);
        var wsum=0.0;
        for (var dy=-1; dy<=2; dy++) {
            let wy=mitchell(f32(dy)-f.y);
            for (var dx=-1; dx<=2; dx++) {
                let w=mitchell(f32(dx)-f.x)*wy;
                let p=fetch_rgba(q,base+vec2(dx,dy),hi);
                sum+=vec4(p.rgb*p.a,p.a)*w;
                wsum+=w;
            }
        }
        let accum=max(sum/max(wsum,1e-5),vec4(0.0));
        let alpha=clamp(accum.a,0.0,1.0);
        let rgb=select(vec3(0.0),clamp(accum.rgb/max(alpha,1e-5),vec3(0.0),vec3(1.0)),alpha>1e-5);
        return vec4(overlay_rgb(rgb)*alpha,alpha);
    }
    var coverage:f32;
    if unscaled {
        coverage=fetch_r8(q,vec2<i32>(v.uv*q.size),hi);
    } else {
        let src=v.uv*q.size-vec2(0.5);
        let base=vec2<i32>(floor(src));
        let f=src-vec2<f32>(base);
        let c00=fetch_r8(q,base,hi);
        let c10=fetch_r8(q,base+vec2(1,0),hi);
        let c01=fetch_r8(q,base+vec2(0,1),hi);
        let c11=fetch_r8(q,base+vec2(1,1),hi);
        coverage=mix(mix(c00,c10,f.x),mix(c01,c11,f.x),f.y);
    }
    let alpha=coverage*q.color.a;
    return vec4(overlay_rgb(q.color.rgb)*alpha,alpha);
}
