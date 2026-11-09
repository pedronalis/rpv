// The scalar color/tone/noise functions below are extracted from kernels.wgsl.
@group(0) @binding(0) var<storage,read> params:array<u32>;
@group(0) @binding(1) var plane_y:texture_2d<f32>;
@group(0) @binding(2) var plane_u:texture_2d<f32>;
@group(0) @binding(3) var plane_v:texture_2d<f32>;
@group(0) @binding(4) var rgb_input:texture_2d<f32>;
@group(0) @binding(5) var destination:texture_storage_2d<FORMAT,write>;
@group(0) @binding(6) var<storage,read> tables:array<u32>;
@group(0) @binding(7) var<storage,read> raw:array<u32>;
@group(0) @binding(9) var<storage,read_write> peak_state:array<u32>;
@group(0) @binding(8) var<storage,read_write> histogram:array<atomic<u32>>;
var<workgroup> local_histogram:array<atomic<u32>,256>;
struct Push {mode:u32,width:u32,height:u32,pad:u32}
var<immediate> dispatch:Push;
var<private> parameter_base:u32;
var<private> current:vec3<f32>;
fn value(i:u32)->f32 {return current[i%3u];}
COMMON_MATH
fn byte_at(address:u32)->u32{return (raw[address/4u]>>((address%4u)*8u))&255u;}
fn sample_code(plane:u32,x:u32,y:u32)->f32 {
 if params[10u]!=0u {
  let address=params[20u+plane]+y*params[23u+plane]+x*params[26u+plane];var v=byte_at(address);
  if params[8u]>8u {v|=byte_at(address+1u)<<8u;}
  return f32(v>>params[29u]);
 }
 var sampled=0.0;
 if plane==0u {sampled=textureLoad(plane_y,vec2<i32>(i32(x),i32(y)),0).r;}
 else if params[9u]==1u||params[9u]==2u {sampled=textureLoad(plane_u,vec2<i32>(i32(x),i32(y)),0)[plane-1u];}
 else if plane==1u {sampled=textureLoad(plane_u,vec2<i32>(i32(x),i32(y)),0).r;}
 else {sampled=textureLoad(plane_v,vec2<i32>(i32(x),i32(y)),0).r;}
 let multiplier=select(65535.0,255.0,params[8u]==8u);
 let shift=select(1.0,64.0,params[9u]==2u);
 return floor(sampled*multiplier/shift+0.5);
}
fn uv_horizontal(plane:u32,x:u32,y:u32)->f32 {
 let table=params[30u];let row=table+8u+4u*x;let start=table+tables[row];var sum=0.0;
 for(var k=0u;k<tables[row+1u];k++){let t=start+2u*k;sum+=sample_code(plane,tables[t],y)*bitcast<f32>(tables[t+1u]);}
 let a=sample_code(plane,tables[row+2u],y);let b=sample_code(plane,tables[row+3u],y);let strength=bitcast<f32>(tables[table+6u]);
 return mix(sum,clamp(sum,min(a,b),max(a,b)),strength);
}
fn uv(plane:u32,x:u32,y:u32)->f32 {
 let table=params[31u];let row=table+8u+4u*y;let start=table+tables[row];var sum=0.0;
 for(var k=0u;k<tables[row+1u];k++){let t=start+2u*k;sum+=uv_horizontal(plane,x,tables[t])*bitcast<f32>(tables[t+1u]);}
 let a=uv_horizontal(plane,x,tables[row+2u]);let b=uv_horizontal(plane,x,tables[row+3u]);let strength=bitcast<f32>(tables[table+6u]);
 return mix(sum,clamp(sum,min(a,b),max(a,b)),strength);
}
fn scaled(at:vec2<u32>,vertical:bool)->vec3<f32> {
 let table=params[select(32u,33u,vertical)];let row=table+8u+4u*select(at.x,at.y,vertical);let start=table+tables[row];var sum=vec3<f32>(0.0);
 for(var k=0u;k<tables[row+1u];k++) {let t=start+k*2u;let xy=select(vec2<u32>(tables[t],at.y),vec2<u32>(at.x,tables[t]),vertical);sum+=textureLoad(rgb_input,vec2<i32>(xy),0).rgb*bitcast<f32>(tables[t+1u]);}
 let ia=tables[row+2u];let ib=tables[row+3u];
 let a=textureLoad(rgb_input,vec2<i32>(select(vec2<u32>(ia,at.y),vec2<u32>(at.x,ia),vertical)),0).rgb;
 let b=textureLoad(rgb_input,vec2<i32>(select(vec2<u32>(ib,at.y),vec2<u32>(at.x,ib),vertical)),0).rgb;
 return mix(sum,clamp(sum,min(a,b),max(a,b)),bitcast<f32>(tables[table+6u]));
}
fn endpoint(h0:f32,h1:f32,d0:f32,d1:f32)->f32 {return clamp(((2.0*h0+h1)*d0-h0*d1)/(h0+h1),0.0,3.0*d0);}
fn update_peak() {
 if peak_state[0u]!=0u&&peak_state[1u]==params[11u]&&peak_state[2u]==params[12u]&&params[51u]==0u {return;}
 if peak_state[0u]!=0u&&params[51u]==0u&&bitcast<f32>(params[52u])==0.0 {peak_state[1u]=params[11u];peak_state[2u]=params[12u];return;}
 var total=0u;for(var i=0u;i<256u;i++){total+=atomicLoad(&histogram[i]);}
 let rank=(total/1000u)*998u+((total%1000u)*998u+999u)/1000u;var count=0u;var chosen=255u;
 for(var i=0u;i<256u;i++){count+=atomicLoad(&histogram[i]);if count>=rank {chosen=i;break;}}
 let measured=clamp(bitcast<f32>(params[576u+chosen]),1.0,10000.0);var source=measured;
 let previous=bitcast<f32>(peak_state[3u]);let previous_measured=bitcast<f32>(peak_state[4u]);
 if peak_state[0u]!=0u&&params[51u]==0u {
  let ratio=max(measured/previous_measured,previous_measured/measured);
  if ratio<bitcast<f32>(params[55u]) {let tau=select(bitcast<f32>(params[54u]),bitcast<f32>(params[53u]),measured>previous);source=measured+(previous-measured)*exp(-bitcast<f32>(params[52u])/tau);}
 }
 peak_state[0u]=1u;peak_state[1u]=params[11u];peak_state[2u]=params[12u];peak_state[3u]=bitcast<u32>(source);peak_state[4u]=bitcast<u32>(measured);
 for(var i=0u;i<21u;i++){peak_state[16u+i]=params[192u+i];}
 let black=bitcast<f32>(params[196u]);let white=min(source,bitcast<f32>(params[279u]));
 peak_state[19u]=bitcast<u32>(source);peak_state[21u]=bitcast<u32>(white);
 let h0=0.75*white;let h1=source-h0;let v0=black;let v1=black+0.75*(white-black);let v2=white;
 let d0=(v1-v0)/h0;let d1=(v2-v1)/h1;
 let slopes=vec3(endpoint(h0,h1,d0,d1),3.0*(h0+h1)/((2.0*h1+h0)/d0+(h1+2.0*h0)/d1),endpoint(h1,h0,d1,d0));
 peak_state[22u]=bitcast<u32>(0.0);peak_state[23u]=bitcast<u32>(h0);peak_state[24u]=bitcast<u32>(source);
 peak_state[25u]=bitcast<u32>(v0);peak_state[26u]=bitcast<u32>(v1);peak_state[27u]=bitcast<u32>(v2);
 peak_state[28u]=bitcast<u32>(slopes.x);peak_state[29u]=bitcast<u32>(slopes.y);peak_state[30u]=bitcast<u32>(slopes.z);
 let lo=pq_encode(0.0);let span=pq_encode(source)-lo;let minimum=(pq_encode(black)-lo)/span;let maximum=(pq_encode(white)-lo)/span;
 peak_state[31u]=bitcast<u32>(lo);peak_state[32u]=bitcast<u32>(span);peak_state[33u]=bitcast<u32>(minimum);peak_state[34u]=bitcast<u32>(maximum);peak_state[35u]=bitcast<u32>(1.5*maximum-0.5);peak_state[36u]=bitcast<u32>(select(4.0,min(4.0,1.0/minimum),minimum>0.0));
}
fn output_rgb(at:vec2<u32>)->vec3<f32> {
 current=textureLoad(rgb_input,vec2<i32>(at),0).rgb;parameter_base=256u;
 return clamp(vec3<f32>(color_sample(0u,true),color_sample(1u,true),color_sample(2u,true)),vec3(0.0),vec3(1.0));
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
fn main(@builtin(global_invocation_id) gid:vec3<u32>,@builtin(local_invocation_index) local:u32) {
 if dispatch.mode==7u {if all(gid==vec3(0u)){update_peak();}return;}
 if dispatch.mode==6u {
  for(var bin=local;bin<256u;bin+=64u){atomicStore(&local_histogram[bin],0u);}workgroupBarrier();
  if gid.x<dispatch.width&&gid.y<dispatch.height {
   let n=clamp(dot(textureLoad(rgb_input,vec2<i32>(gid.xy+vec2(params[45u],params[46u])),0).rgb,vec3(bitcast<f32>(params[47u]),bitcast<f32>(params[48u]),bitcast<f32>(params[49u]))),0.0,10000.0);
   var low=0u;var high=255u;
   while low<high {let mid=(low+high)/2u;if n>=bitcast<f32>(params[320u+mid]){low=mid+1u;}else{high=mid;}}
   atomicAdd(&local_histogram[low],1u);
  }
  workgroupBarrier();for(var bin=local;bin<256u;bin+=64u){let n=atomicLoad(&local_histogram[bin]);if n>0u{atomicAdd(&histogram[bin],n);}}return;
 }
 let at=gid.xy;if at.x>=dispatch.width||at.y>=dispatch.height{return;}
 var result=vec3<f32>(0.0);var destination_at=at;
 let origin=vec2<u32>(params[45u],params[46u]);
 let horizontal=params[4u]!=params[6u];let vertical=params[5u]!=params[7u];
 if (dispatch.mode==0u&&!horizontal&&!vertical)||(dispatch.mode==1u&&!vertical)||dispatch.mode==2u||dispatch.mode==3u {destination_at+=origin;}
 switch dispatch.mode {
  case 0u:{
   let pos=at+vec2<u32>(params[2u],params[3u]);
   if params[9u]==3u {current=vec3<f32>(sample_code(2u,pos.x,pos.y),sample_code(0u,pos.x,pos.y),sample_code(1u,pos.x,pos.y));}
   else {current=vec3<f32>(sample_code(0u,pos.x,pos.y),uv(1u,pos.x,pos.y),uv(2u,pos.x,pos.y));}
   parameter_base=64u;current=vec3<f32>(matrix_sample(0u),matrix_sample(1u),matrix_sample(2u));
   parameter_base=128u;result=vec3<f32>(color_sample(0u,false),color_sample(1u,false),color_sample(2u,false));
  }
  case 1u:{result=scaled(at,false);}
  case 2u:{result=scaled(at,true);}
  case 3u:{current=textureLoad(rgb_input,vec2<i32>(at+origin),0).rgb;parameter_base=192u;result=vec3<f32>(tone_sample(0u),tone_sample(1u),tone_sample(2u));}
  case 4u:{
   result=deband_rgb(at);
   let levels=f32((1u<<params[15u])-1u);var noise=0.0;if params[14u]!=0u{noise=noise_lsb(noise_hash(at.x,at.y,params[11u],params[12u]));}
   result=clamp(floor(clamp(result,vec3(0.0),vec3(1.0))*levels+noise+0.5),vec3(0.0),vec3(levels))/levels;
  }
  case 5u:{let overlay=vec3<f32>(bitcast<f32>(params[35u]),bitcast<f32>(params[36u]),bitcast<f32>(params[37u]));result=mix(textureLoad(rgb_input,vec2<i32>(at),0).rgb,overlay,bitcast<f32>(params[38u]));}
  default:{return;}
 }
 textureStore(destination,vec2<i32>(destination_at),vec4<f32>(result,1.0));
}
