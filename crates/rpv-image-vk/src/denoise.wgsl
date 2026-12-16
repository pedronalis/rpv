// Noise reducer stages, appended to the production shader only for modes 11 (noise
// reducer), 12 (contour cleanup that hands its picture to a later stage) and 17 (grain
// guard). The text of every other mode is untouched. Matches restore/denoise.rs and
// restore/guard.rs.
// Stage inputs: params[838] bit 3 cleanup region, bit 4 contour region, bit 5 contour ran,
// bit 6 noise reducer region, bit 7 noise reducer ran. Words 296..303 hold the guard floor.
fn denoise_source(plane:u32,x:u32,y:u32)->f32 {
 if (params[838u]&32u)!=0u {return compact_code(plane,x,y,region_base(16u));}
 if clean_active() {return clean_code(plane,x,y,region_base(8u));}
 if deblock_active() {return compact_code(plane,x,y,region_base(4096u));}
 return source_code(plane,x,y);
}
fn denoise_preload(gid:vec2<u32>,local:u32) {
 let high=vec2<i32>(i32(params[0u]),i32(params[1u]))-vec2(1);
 let ox=i32((gid.x/8u)*16u)-3;let oy=i32((gid.y/8u)*8u)-3;
 for(var i=local;i<308u;i+=64u) {
  let pos=vec2<u32>(clamp(vec2(ox+i32(i%22u),oy+i32(i/22u)),vec2(0),high));
  denoise_tile[i]=denoise_source(0u,pos.x,pos.y);
 }
 workgroupBarrier();
}
fn denoise_square(a:f32,b:f32)->f32 {return (a-b)*(a-b);}
fn restore_denoise(lx:u32,ly:u32)->f32 {
 let maximum=f32((1u<<params[8u])-1u);
 let scale=f32(1u<<(params[8u]-8u));
 let r0=(ly+2u)*22u+lx+2u;let r1=(ly+3u)*22u+lx+2u;let r2=(ly+4u)*22u+lx+2u;
 let c00=denoise_tile[r0];let c01=denoise_tile[r0+1u];let c02=denoise_tile[r0+2u];
 let c10=denoise_tile[r1];let c11=denoise_tile[r1+1u];let c12=denoise_tile[r1+2u];
 let c20=denoise_tile[r2];let c21=denoise_tile[r2+1u];let c22=denoise_tile[r2+2u];
 let inv_denom=-1.0/(9.0*scale*scale*4.0);
 var sum=0.0;var weights=0.0;
 for(var sy=0u;sy<=4u;sy++) {
  let s0=(ly+sy)*22u+lx;let s1=s0+22u;let s2=s1+22u;
  for(var sx=0u;sx<=4u;sx++) {
   let value=denoise_tile[s1+sx+1u];
   var d2=denoise_square(c00,denoise_tile[s0+sx]);
   d2+=denoise_square(c01,denoise_tile[s0+sx+1u]);
   d2+=denoise_square(c02,denoise_tile[s0+sx+2u]);
   d2+=denoise_square(c10,denoise_tile[s1+sx]);
   d2+=denoise_square(c11,value);
   d2+=denoise_square(c12,denoise_tile[s1+sx+2u]);
   d2+=denoise_square(c20,denoise_tile[s2+sx]);
   d2+=denoise_square(c21,denoise_tile[s2+sx+1u]);
   d2+=denoise_square(c22,denoise_tile[s2+sx+2u]);
   let weight=exp(d2*inv_denom);
   sum+=weight*value;weights+=weight;
  }
 }
 let limit=2.0*scale;
 let filtered=clamp(sum/weights,c11-limit,c11+limit);
 if gentle_sd_cleanup() {return (c11+0.75*(filtered-c11))/maximum;}
 return filtered/maximum;
}
// Grain guard, matching restore/guard.rs: the change the earlier stages made is split into a
// smooth part (Gaussian, sigma 1.5), always kept, and a fine part that passes only where the
// 5x5 local variance of the decoded luma lies above the file's own flat-area level.
fn guard_prev(plane:u32,x:u32,y:u32)->f32 {
 if (params[838u]&128u)!=0u {return compact_code(plane,x,y,region_base(64u));}
 return denoise_source(plane,x,y);
}
var<workgroup> denoise_tile:array<f32,308>;
var<workgroup> guard_diff:array<f32,308>;
var<workgroup> guard_h:array<f32,224>;
var<workgroup> guard_sum_h:array<vec2<u32>,192>;
const GUARD_W0:f32=1.0;
const GUARD_W1:f32=0.8007374029168081;
const GUARD_W2:f32=0.4111122905071873;
const GUARD_W3:f32=0.1353352832366127;
const GUARD_WSUM:f32=1.0+2.0*(0.8007374029168081+0.4111122905071873+0.1353352832366127);

fn guard_preload(gid:vec2<u32>,local:u32) {
 let high=vec2<i32>(i32(params[0u]),i32(params[1u]))-vec2(1);
 let ox=i32((gid.x/8u)*16u)-3;let oy=i32((gid.y/8u)*8u)-3;
 for(var i=local;i<308u;i+=64u) {
  let pos=vec2<u32>(clamp(vec2(ox+i32(i%22u),oy+i32(i/22u)),vec2(0),high));
  let s=source_code(0u,pos.x,pos.y);
  denoise_tile[i]=s;
  guard_diff[i]=guard_prev(0u,pos.x,pos.y)-s;
 }
 workgroupBarrier();
 for(var i=local;i<224u;i+=64u) {
  let hx=i%16u;let hy=i/16u;let b=hy*22u+hx;
  let acc=GUARD_W3*(guard_diff[b]+guard_diff[b+6u])
         +GUARD_W2*(guard_diff[b+1u]+guard_diff[b+5u])
         +GUARD_W1*(guard_diff[b+2u]+guard_diff[b+4u])
         +GUARD_W0*guard_diff[b+3u];
  guard_h[i]=acc/GUARD_WSUM;
 }
 for(var i=local;i<192u;i+=64u) {
  let hx=i%16u;let hy=i/16u;let b=(hy+1u)*22u+(hx+1u);
  let v0=u32(denoise_tile[b]);let v1=u32(denoise_tile[b+1u]);
  let v2=u32(denoise_tile[b+2u]);let v3=u32(denoise_tile[b+3u]);let v4=u32(denoise_tile[b+4u]);
  guard_sum_h[i]=vec2<u32>(v0+v1+v2+v3+v4,v0*v0+v1*v1+v2*v2+v3*v3+v4*v4);
 }
 workgroupBarrier();
}
fn guard_level(brightness:f32)->f32 {
 let at=clamp((brightness-16.0)/32.0,0.0,7.0);
 let low=min(u32(floor(at)),6u);
 let t=at-f32(low);
 return 1.5*(bitcast<f32>(params[296u+low])*(1.0-t)+bitcast<f32>(params[297u+low])*t);
}
fn restore_guard(lx:u32,ly:u32)->f32 {
 let maximum=f32((1u<<params[8u])-1u);
 let scale=f32(1u<<(params[8u]-8u));
 let cidx=(ly+3u)*22u+(lx+3u);
 let centre=denoise_tile[cidx];
 let col=ly*16u+lx;
 let low=(GUARD_W3*(guard_h[col]+guard_h[col+96u])
         +GUARD_W2*(guard_h[col+16u]+guard_h[col+80u])
         +GUARD_W1*(guard_h[col+32u]+guard_h[col+64u])
         +GUARD_W0*guard_h[col+48u])/GUARD_WSUM;
 let tot=guard_sum_h[col]+guard_sum_h[col+16u]+guard_sum_h[col+32u]+guard_sum_h[col+48u]+guard_sum_h[col+64u];
 let mean_code=f32(tot.x)/(25.0*scale);
 let energy=f32(25u*tot.y-tot.x*tot.x)/(625.0*scale*scale);
 let level=guard_level(mean_code);
 var weight=1.0;
 if level!=0.0 {
  if energy<=level*level {weight=0.0;} else {weight=(energy-level*level)/energy;}
 }
 let change=guard_diff[cidx];
 return clamp(centre+low+weight*(change-low),0.0,maximum)/maximum;
}
fn guard_prev_uv(x:u32,y:u32)->vec2<f32> {
 let maximum=f32((1u<<params[8u])-1u);
 if (params[838u]&128u)!=0u {return unpack2x16unorm(restored[region_base(64u)+params[41u]+y*params[40u]+x])*maximum;}
 if (params[838u]&32u)!=0u {return unpack2x16unorm(restored[region_base(16u)+params[41u]+y*params[40u]+x])*maximum;}
 if clean_active() {
  if deblock_active() {return unpack2x16unorm(restored[region_base(8u)+params[41u]+y*params[40u]+x])*maximum;}
  return vec2(clean_code(1u,x,y,region_base(8u)),clean_code(2u,x,y,region_base(8u)));
 }
 if deblock_active() {return unpack2x16unorm(restored[region_base(4096u)+params[41u]+y*params[40u]+x])*maximum;}
 return source_code_uv(x,y);
}
fn restore_extra_planes(at:vec2<u32>) {
 let size=vec2(params[0u],params[1u]);let x=at.x*2u;
 let second=vec2(min(x+1u,size.x-1u),at.y);
 let maximum=f32((1u<<params[8u])-1u);
 var base=0u;var a=0.0;var b=0.0;
 if dispatch.mode==17u {
  base=region_base(4u);
  let lx_a=(at.x%8u)*2u;
  let lx_b=select(lx_a+1u,lx_a,x+1u>=size.x);
  let ly=at.y%8u;
  a=restore_guard(lx_a,ly);
  b=restore_guard(lx_b,ly);
 } else if dispatch.mode==12u {
  base=region_base(16u);
  let lx_a=(at.x%8u)*2u;
  let lx_b=select(lx_a+1u,lx_a,x+1u>=size.x);
  let ly=at.y%8u;
  a=restore_dering(lx_a,ly);
  b=restore_dering(lx_b,ly);
 } else if dispatch.mode==11u {
  base=region_base(64u);
  let lx_a=(at.x%8u)*2u;
  let lx_b=select(lx_a+1u,lx_a,x+1u>=size.x);
  let ly=at.y%8u;
  a=restore_denoise(lx_a,ly);
  b=restore_denoise(lx_b,ly);
 }
 restored[base+at.y*params[40u]+at.x]=pack2x16unorm(vec2(a,b));
 let chroma=(size+vec2(1u))/2u;
 let skip_uv=(dispatch.mode==11u||dispatch.mode==17u)&&(params[838u]&16384u)!=0u;
 if all(at<chroma)&&!skip_uv&&!(dispatch.mode==17u&&anime_source_detail()) {
  var cb=0.0;var cr=0.0;
  if dispatch.mode==17u {let uv=guard_prev_uv(at.x,at.y)/maximum;cb=uv.x;cr=uv.y;}
  else if dispatch.mode==12u {let uv=restore_dering_chroma_pair(at,chroma);cb=uv.x;cr=uv.y;}
  else if dispatch.mode==11u {cb=denoise_source(1u,at.x,at.y)/maximum;cr=denoise_source(2u,at.x,at.y)/maximum;}
  restored[base+params[41u]+at.y*params[40u]+at.x]=pack2x16unorm(vec2(cb,cr));
 }
}
