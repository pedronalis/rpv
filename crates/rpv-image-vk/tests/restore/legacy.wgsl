// SDR oracle only. deband_rgb is frozen from 9390150 production.wgsl.
// The three capture sources target SDR BT.1886; no HDR approximation is used.
@group(0) @binding(0) var<storage,read> params:array<u32>;
@group(0) @binding(1) var rgb_input:texture_2d<f32>;
@group(0) @binding(2) var destination:texture_storage_2d<rgba8unorm,write>;
fn pcg(input:u32)->u32 {
 let state=input*747796405u+2891336453u;
 let word=((state>>((state>>28u)+4u))^state)*277803737u;
 return (word>>22u)^word;
}
fn output_rgb(at:vec2<u32>)->vec3<f32> {
 let rgb=textureLoad(rgb_input,vec2<i32>(at),0).rgb;
 let low=pow(bitcast<f32>(params[4u]),1.0/2.4);
 let span=pow(bitcast<f32>(params[5u]),1.0/2.4)-low;
 return clamp((pow(max(rgb,vec3(0.0)),vec3(1.0/2.4))-vec3(low))/span,vec3(0.0),vec3(1.0));
}
fn deband_rgb(at:vec2<u32>)->vec3<f32> {
 let c=output_rgb(at);let r=params[40u];
 if params[39u]==0u||at.x<r||at.y<r||at.x+r>=params[43u]||at.y+r>=params[44u] {return c;}
 let l=output_rgb(at-vec2(r,0u));let right=output_rgb(at+vec2(r,0u));let t=output_rgb(at-vec2(0u,r));let b=output_rgb(at+vec2(0u,r));
 let low=min(c,min(l,min(right,min(t,b))));let high=max(c,max(l,max(right,max(t,b))));
 if any(high-low>vec3(bitcast<f32>(params[41u])))||any(c<min(l,right))||any(c>max(l,right))||any(c<min(t,b))||any(c>max(t,b)) {return c;}
 return c+bitcast<f32>(params[42u])*((c+l+right+t+b)/5.0-c);
}
@compute @workgroup_size(8,8)
fn main(@builtin(global_invocation_id) gid:vec3<u32>) {
 if gid.x>=params[43u]||gid.y>=params[44u] {return;}
 let at=gid.xy;
 let result=deband_rgb(at);
 var noise=0.0;
 if params[6u]!=0u {
  let hash=pcg(pcg(pcg(at.x^(at.y*0x9e3779b9u))^params[2u])^(params[3u]*0x85ebca6bu));
  // Same open-interval rectangular dither as the production encode pass.
  noise=(f32(hash>>9u)+0.5)/8388608.0-0.5;
 }
 let encoded=clamp(floor(clamp(result,vec3(0.0),vec3(1.0))*255.0+noise+0.5),vec3(0.0),vec3(255.0))/255.0;
 textureStore(destination,vec2<i32>(at),vec4(encoded,1.0));
}
