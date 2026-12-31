// The scalar color/tone/noise functions below are extracted from kernels.wgsl.
@group(0) @binding(0) var<storage,read> params:array<u32>;
@group(0) @binding(1) var plane_y:texture_2d<f32>;
@group(0) @binding(2) var plane_u:texture_2d<f32>;
@group(0) @binding(3) var plane_v:texture_2d<f32>;
@group(0) @binding(4) var rgb_input:texture_2d<f32>;
@group(0) @binding(5) var destination:texture_storage_2d<FORMAT,write>;
@group(0) @binding(6) var<storage,read> tables:array<u32>;
@group(0) @binding(7) var<storage,read> raw:array<u32>;
@group(0) @binding(10) var<storage,read_write> restored:array<u32>;
@group(0) @binding(9) var<storage,read_write> peak_state:array<u32>;
@group(0) @binding(8) var<storage,read_write> histogram:array<atomic<u32>>;
var<workgroup> local_histogram:array<atomic<u32>,256>;
var<workgroup> tile_u:array<vec2<f32>,128>;
var<workgroup> tile_v:array<vec2<f32>,128>;
var<workgroup> tile_bounds:vec2<u32>;
var<workgroup> scale_tile:array<vec4<f32>,384>;
var<workgroup> dering_tile:array<f32,540>;
var<workgroup> dering_grad:array<vec2<f32>,308>;
var<workgroup> dering_cedge:array<u32,100>;
var<private> tile_row_base:u32;
var<private> deband_chf_a:vec2<f32>;
var<private> deband_chf_b:vec2<f32>;
struct Push {mode:u32,width:u32,height:u32,pad:u32,dither_lo:u32,dither_hi:u32}
var<immediate> dispatch:Push;
var<private> parameter_base:u32;
var<private> current:vec3<f32>;
fn value(i:u32)->f32 {return current[i%3u];}
COMMON_MATH
fn grain_param(i:i32)->i32 {return bitcast<i32>(params[840u+u32(i)]);}
fn grain_scratch(i:u32)->i32 {return bitcast<i32>(params[1020u+i]);}
GRAIN_MATH
// Only called after the pre-grain chroma reconstruction has completed.
fn measured_grain(plane:i32,pos:vec2<u32>,original:f32)->f32 {
 if grain_param(12+plane)==0 && (plane==0 || grain_param(10)==0) {return 0.0;}
 let shift=grain_param(2)-8;let maximum=(256<<u32(shift))-1;
 let factor=f32(1u<<(12u-params[8u]));let orig=i32(round(original*factor));var merged=orig;
 let xy=select(pos/2u,pos,plane==0);
 if plane>0 {
  let lx=xy.x*2u;let ly=xy.y*2u;
  let avg=grain_round2(i32(round(sample_code(0u,lx,ly)*factor))+i32(round(sample_code(0u,min(lx+1u,params[0u]-1u),ly)*factor)),1);
  if grain_param(10)!=0 {merged=avg;}
  else {let at=select(18,15,plane==1);let combined=avg*(grain_param(at+1)-128)+orig*(grain_param(at)-128);merged=clamp((combined>>6)+((grain_param(at+2)-256)<<u32(shift)),0,maximum);}
 }
 var lo=0;var hi=maximum;
 if grain_param(9)!=0 {lo=16<<u32(shift);hi=select(240,235,plane==0 || grain_param(11)==0)<<u32(shift);}
 let delta=grain_round2(grain_scale(plane,clamp(merged,0,maximum))*grain_noise(plane,i32(xy.x),i32(xy.y)),grain_param(7));
 let value=original+f32(clamp(orig+delta,lo,hi)-orig)/factor;
 return clamp(value,0.0,f32((1u<<params[8u])-1u))-original;
}
fn byte_at(address:u32)->u32{return (raw[address/4u]>>((address%4u)*8u))&255u;}
fn source_code(plane:u32,x:u32,y:u32)->f32 {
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
fn source_code_uv(x:u32,y:u32)->vec2<f32> {
 if params[10u]==0u&&(params[9u]==1u||params[9u]==2u) {
  let sampled=textureLoad(plane_u,vec2<i32>(i32(x),i32(y)),0).rg;
  let multiplier=select(65535.0,255.0,params[8u]==8u);
  let shift=select(1.0,64.0,params[9u]==2u);
  return floor(sampled*multiplier/shift+vec2(0.5));
 }
 return vec2(source_code(1u,x,y),source_code(2u,x,y));
}
fn clean_active()->bool {
 return (params[835u]&2u)!=0u&&(params[310u]!=0u||(bitcast<f32>(params[832u])>0.0&&bitcast<f32>(params[833u])>0.0&&params[834u]!=0u));
}
fn block_qp_read(base:u32,cols:u32,x:u32,y:u32)->vec2<f32> {
 let idx=y*cols+x;
 let word=params[base+idx/2u];
 let entry=(word>>((idx&1u)*16u))&0xffffu;
 return vec2(f32(entry&255u)*0.25,f32((entry>>8u)&255u)/255.0);
}
// Returns vec2(step_8bit, strength) for `plane` at sample `at`, bilinearly interpolated from the
// 16x16 SW-decoder BlockQpMap when present (params[310] != 0), or scalar params[833]/params[832].
fn clean_qp_params(plane:u32,at:vec2<u32>)->vec2<f32> {
 let base=params[310u];
 if base==0u {return vec2(bitcast<f32>(params[833u]),bitcast<f32>(params[832u]));}
 let cols=params[311u];let rows=params[312u];
 let blk=select(vec2(f32(16u>>chroma_sub_x()),f32(16u>>chroma_sub_y())),vec2(16.0),plane==0u);
 let u=clamp((vec2<f32>(at)+vec2(0.5))/blk-vec2(0.5),vec2(0.0),vec2<f32>(f32(cols-1u),f32(rows-1u)));
 let i=vec2<u32>(floor(u));let f=u-vec2<f32>(i);
 let j=min(i+vec2(1u),vec2(cols-1u,rows-1u));
 let q00=block_qp_read(base,cols,i.x,i.y);let q10=block_qp_read(base,cols,j.x,i.y);
 let q01=block_qp_read(base,cols,i.x,j.y);let q11=block_qp_read(base,cols,j.x,j.y);
 return mix(mix(q00,q10,f.x),mix(q01,q11,f.x),f.y);
}
fn chroma_sub_x()->u32 {return params[239u]&1u;}
fn chroma_sub_y()->u32 {return (params[239u]>>1u)&1u;}
fn chroma_size()->vec2<u32> {let sx=chroma_sub_x();let sy=chroma_sub_y();return vec2((params[0u]+sx)>>sx,(params[1u]+sy)>>sy);}
fn chroma_row()->u32 {return chroma_size().x;}
fn compact_words()->u32 {let c=chroma_size();return params[41u]+c.x*c.y;}
fn compact_code(plane:u32,x:u32,y:u32,base:u32)->f32 {
 var word=0u;var lane=0u;
 if plane==0u {word=restored[base+y*params[40u]+x/2u];lane=x%2u;}
 else {word=restored[base+params[41u]+y*chroma_row()+x];lane=plane-1u;}
 return unpack2x16unorm(word)[lane]*f32((1u<<params[8u])-1u);
}
fn clean_source(plane:u32,x:u32,y:u32)->f32 {
 if deblock_active() {return compact_code(plane,x,y,region_base(4096u));}
 return source_code(plane,x,y);
}
fn clean_source_uv(x:u32,y:u32)->vec2<f32> {
 if deblock_active() {
  return unpack2x16unorm(restored[region_base(4096u)+params[41u]+y*chroma_row()+x])*f32((1u<<params[8u])-1u);
 }
 return source_code_uv(x,y);
}
fn clean_code(plane:u32,x:u32,y:u32,base:u32)->f32 {
 // When deblock preceded clean, the stage after clean reuses deblock's region as its output,
 // so re-reading deblock's region here would race with concurrent workgroups writing it.
 if deblock_active() {return compact_code(plane,x,y,base);}
 // Reapply the cap after UNORM16 rounding, including tiny steps after a scene cut.
 let center=source_code(plane,x,y);
 let qp=clean_qp_params(plane,vec2(x,y));
 let limit=qp.x*0.25*f32(1u<<(params[8u]-8u))*qp.y;
 return clamp(compact_code(plane,x,y,base),center-limit,center+limit);
}
fn dering_active()->bool {return (params[838u]&1u)!=0u;}
fn deblock_active()->bool {return (params[838u]&2048u)!=0u;}
fn anime_source_detail()->bool {return (params[838u]&256u)!=0u;}
fn gentle_sd_cleanup()->bool {return (params[838u]&512u)!=0u;}
// Output region of a restore stage (params[838]: bit 2 contour/last, bit 3 cleanup, bit 12 deblock).
fn region_base(bit:u32)->u32 {return select(0u,compact_words(),(params[838u]&bit)!=0u);}
fn sample_code(plane:u32,x:u32,y:u32)->f32 {
 if plane>0u&&anime_source_detail() {return source_code(plane,x,y);}
 if params[39u]==0u||((params[835u]&4u)==0u&&!clean_active()) {return source_code(plane,x,y);}
 if plane>0u&&(params[838u]&16384u)!=0u&&(params[835u]&1u)==0u {
  let m=(params[838u]>>15u)&3u;
  if m==0u {return source_code(plane,x,y);}
  if m==1u {return compact_code(plane,x,y,0u);}
  if m==2u {return compact_code(plane,x,y,compact_words());}
  return clean_code(plane,x,y,region_base(8u));
 }
 if (params[835u]&4u)==0u {return clean_code(plane,x,y,0u);}
 return compact_code(plane,x,y,0u);
}
fn sample_code_uv(x:u32,y:u32)->vec2<f32> {
 if params[39u]==0u||((params[835u]&4u)==0u&&!clean_active())||anime_source_detail() {return source_code_uv(x,y);}
 let maximum=f32((1u<<params[8u])-1u);
 let crow=chroma_row();
 if (params[838u]&16384u)!=0u&&(params[835u]&1u)==0u {
  let m=(params[838u]>>15u)&3u;
  if m==0u {return source_code_uv(x,y);}
  if m==1u {return unpack2x16unorm(restored[params[41u]+y*crow+x])*maximum;}
  if m==2u {return unpack2x16unorm(restored[compact_words()+params[41u]+y*crow+x])*maximum;}
  let cb=region_base(8u);return vec2(clean_code(1u,x,y,cb),clean_code(2u,x,y,cb));
 }
 if (params[835u]&4u)!=0u {return unpack2x16unorm(restored[params[41u]+y*crow+x])*maximum;}
 return vec2(clean_code(1u,x,y,0u),clean_code(2u,x,y,0u));
}
fn dering_source(plane:u32,x:u32,y:u32)->f32 {
 if clean_active() {return clean_code(plane,x,y,region_base(8u));}
 if deblock_active() {return compact_code(plane,x,y,region_base(4096u));}
 return source_code(plane,x,y);
}
fn dering_source_uv(x:u32,y:u32)->vec2<f32> {
 let crow=chroma_row();
 if clean_active() {
  if deblock_active() {
   return unpack2x16unorm(restored[region_base(8u)+params[41u]+y*crow+x])*f32((1u<<params[8u])-1u);
  }
  let base=region_base(8u);
  return vec2(clean_code(1u,x,y,base),clean_code(2u,x,y,base));
 }
 if deblock_active() {
  return unpack2x16unorm(restored[region_base(4096u)+params[41u]+y*crow+x])*f32((1u<<params[8u])-1u);
 }
 return source_code_uv(x,y);
}
fn deband_source(plane:u32,x:u32,y:u32)->f32 {
 if dering_active() {return compact_code(plane,x,y,region_base(4u));}
 return dering_source(plane,x,y);
}
// Preloads luma 18x10 + chroma Cb/Cr (10x10 for sub_x=1, 18x10 for sub_x=0) into dering_tile[0..540] for mode 9.
fn clean_preload(gid:vec2<u32>,local:u32) {
 let size=vec2(params[0u],params[1u]);
 let lhigh=vec2<i32>(size)-vec2(1);
 let chroma=chroma_size();
 let chigh=vec2<i32>(chroma)-vec2(1);
 let sx=chroma_sub_x();
 let wg_x=(gid.x/8u)*8u;
 let wg_y=(gid.y/8u)*8u;
 let lox=i32(wg_x*2u)-1;
 let loy=i32(wg_y)-1;
 for(var i=local;i<180u;i+=64u) {
  let pos=vec2<u32>(clamp(vec2(lox+i32(i%18u),loy+i32(i/18u)),vec2(0),lhigh));
  dering_tile[i]=clean_source(0u,pos.x,pos.y);
 }
 let cx_wg=select(wg_x*2u,wg_x,sx!=0u);
 let cw_tile=select(18u,10u,sx!=0u);
 let ccount=cw_tile*10u;
 if cx_wg<chroma.x&&wg_y<chroma.y {
  let cox=i32(cx_wg)-1;
  let coy=i32(wg_y)-1;
  for(var i=local;i<ccount;i+=64u) {
   let pos=vec2<u32>(clamp(vec2(cox+i32(i%cw_tile),coy+i32(i/cw_tile)),vec2(0),chigh));
   let uv=clean_source_uv(pos.x,pos.y);
   dering_tile[180u+i]=uv.x;
   dering_tile[180u+ccount+i]=uv.y;
  }
 }
 workgroupBarrier();
}
// Radius-one bilateral in native code units, matching clean/clean_qp FP64 CPU oracles.
fn restore_clean(plane:u32,at:vec2<u32>,base:u32,stride:u32,lx:u32,ly:u32)->f32 {
 let center=dering_tile[base+(ly+1u)*stride+(lx+1u)];
 let maximum=f32((1u<<params[8u])-1u);
 let qp=clean_qp_params(plane,at);
 if qp.x<=0.0||qp.y<=0.0 {return center/maximum;}
 let sigma=qp.x*0.25*f32(1u<<(params[8u]-8u));
 let strength=qp.y;
 var sum=0.0;var weights=0.0;
 for(var dy=-1;dy<=1;dy++) {
  let row=base+u32(i32(ly)+1+dy)*stride;
  for(var dx=-1;dx<=1;dx++) {
   let neighbor=dering_tile[row+u32(i32(lx)+1+dx)];let distance=(neighbor-center)/sigma;
   if abs(distance)>=3.0 {continue;}
   let spatial=select(0.5,1.0,dx==0)*select(0.5,1.0,dy==0);
   let weight=spatial*exp(-0.5*distance*distance);
   sum+=weight*(neighbor-center);weights+=weight;
  }
 }
 let limit=sigma*strength;
 let delta=clamp(strength*sum/weights,-limit,limit);
 return clamp((center+delta)/maximum,0.0,1.0);
}
// Stroke-contour cleanup, matching restore/dering.rs: Prewitt edges (60 codes), weighted 3 px
// normal-aligned ring for luma (1.0 at 1 px, 0.70 at 2 px, 0.40 at 3 px, bit-exact on edges and
// >= 4 px away) and 1-sample luma-steered chroma deringing, edge-excluding 3x3 MinBlur of median
// and neighbor mean, elastic cap. Workgroup-shared preloading avoids redundant reads across 9x9
// luma neighborhoods and computes the 2x2-luma chroma edge mask once for both Cb and Cr.
fn dering_preload(gid:vec2<u32>,local:u32) {
 let size=vec2(params[0u],params[1u]);
 let lhigh=vec2<i32>(size)-vec2(1);
 let chroma=chroma_size();
 let chigh=vec2<i32>(chroma)-vec2(1);
 let sx=chroma_sub_x();
 let sy=chroma_sub_y();
 let scale=f32(1u<<(params[8u]-8u));
 let limit=3600.0*scale*scale;
 let wg_x=(gid.x/8u)*8u;
 let wg_y=(gid.y/8u)*8u;
 if sx!=0u&&wg_y<chroma.y {
  let cox=i32(wg_x*2u)-3;
  let coy=select(i32(wg_y)-2,i32(wg_y*2u)-3,sy!=0u);
  let tile_h=select(12u,22u,sy!=0u);
  let count=22u*tile_h;
  for(var i=local;i<count;i+=64u) {
   let pos=vec2<u32>(clamp(vec2(cox+i32(i%22u),coy+i32(i/22u)),vec2(0),lhigh));
   dering_tile[i]=dering_source(0u,pos.x,pos.y);
  }
 }
 workgroupBarrier();
 if sx!=0u&&wg_y<chroma.y {
  let fy=i32(1u+sy);
  for(var k=local;k<100u;k+=64u) {
   let ix=i32(k%10u);let iy=i32(k/10u);
   let cx=i32(wg_x)-1+ix;let cy=i32(wg_y)-1+iy;
   var hit=0u;
   if cx>=0&&cx<=chigh.x&&cy>=0&&cy<=chigh.y {
    for(var j=0;j<fy;j++) {
     for(var i=0;i<2;i++) {
      let lx=2*cx+i;let ly=fy*cy+j;
      if lx<=lhigh.x&&ly<=lhigh.y {
       let tx=u32(2*ix+1+i);let ty=u32(fy*iy+1+j);
       let r0=(ty-1u)*22u+(tx-1u);let r1=r0+22u;let r2=r1+22u;
       let a=dering_tile[r0];let b=dering_tile[r0+1u];let c=dering_tile[r0+2u];
       let d=dering_tile[r1];let f=dering_tile[r1+2u];
       let g=dering_tile[r2];let h=dering_tile[r2+1u];let ii=dering_tile[r2+2u];
       let gx=(a+d+g)-(c+f+ii);let gy=(a+b+c)-(g+h+ii);
       if gx*gx+gy*gy>limit {hit=1u;}
      }
     }
    }
   }
   dering_cedge[k]=hit;
  }
 }
 workgroupBarrier();
 let lox=i32(wg_x*2u)-4;
 let loy=i32(wg_y)-4;
 for(var i=local;i<384u;i+=64u) {
  let pos=vec2<u32>(clamp(vec2(lox+i32(i%24u),loy+i32(i/24u)),vec2(0),lhigh));
  dering_tile[i]=dering_source(0u,pos.x,pos.y);
 }
 workgroupBarrier();
 for(var i=local;i<308u;i+=64u) {
  let gx_i=i%22u;let gy_i=i/22u;
  let px=lox+1+i32(gx_i);let py=loy+1+i32(gy_i);
  if px<0||px>lhigh.x||py<0||py>lhigh.y {
   dering_grad[i]=vec2(0.0);
  } else {
   let r0=gy_i*24u+gx_i;let r1=r0+24u;let r2=r1+24u;
   let a=dering_tile[r0];let b=dering_tile[r0+1u];let c=dering_tile[r0+2u];
   let d=dering_tile[r1];let f=dering_tile[r1+2u];
   let g=dering_tile[r2];let h=dering_tile[r2+1u];let ii=dering_tile[r2+2u];
   let grad=vec2((a+d+g)-(c+f+ii),(a+b+c)-(g+h+ii));
   dering_grad[i]=select(vec2(0.0),grad,dot(grad,grad)>limit);
  }
 }
 workgroupBarrier();
}
fn dering_ring_cached(g:vec2<f32>,dx:f32,dy:f32,cos2_min:f32)->bool {
 let g2=dot(g,g);
 if g2==0.0 {return false;}
 let proj=g.x*dx+g.y*dy;
 return proj*proj>=cos2_min*g2*(dx*dx+dy*dy);
}
fn dering_median9(m0_0:f32,m0_1:f32,m0_2:f32,m0_3:f32,m0_4:f32,m0_5:f32,m0_6:f32,m0_7:f32,m0_8:f32)->f32 {
 let lo1=min(m0_1,m0_2);let hi1=max(m0_1,m0_2);
 let lo2=min(m0_4,m0_5);let hi2=max(m0_4,m0_5);
 let lo3=min(m0_7,m0_8);let hi3=max(m0_7,m0_8);
 let lo4=min(m0_0,lo1);let hi4=max(m0_0,lo1);
 let lo5=min(m0_3,lo2);let hi5=max(m0_3,lo2);
 let lo6=min(m0_6,lo3);let hi6=max(m0_6,lo3);
 let lo7=min(hi4,hi1);let hi7=max(hi4,hi1);
 let lo8=min(hi5,hi2);let hi8=max(hi5,hi2);
 let lo9=min(hi6,hi3);let hi9=max(hi6,hi3);
 let lo10=min(lo4,lo5);let hi10=max(lo4,lo5);
 let lo11=min(hi8,hi9);let hi11=max(hi8,hi9);
 let lo12=min(lo8,lo9);let hi12=max(lo8,lo9);
 let lo13=min(hi10,lo6);let hi13=max(hi10,lo6);
 let lo14=min(lo7,lo12);let hi14=max(lo7,lo12);
 let lo15=min(hi7,lo11);let hi15=max(hi7,lo11);
 let lo16=min(hi14,hi12);let hi16=max(hi14,hi12);
 let lo17=min(lo16,lo15);let hi17=max(lo16,lo15);
 let lo18=min(hi13,lo17);let hi18=max(hi13,lo17);
 return min(hi18,hi17);
}
// Exact 25-comparator 9-element register sort for masked median (invalid lanes padded with 1e9).
fn dering_masked_median9(v0:f32,v1:f32,v2:f32,v3:f32,v4:f32,v5:f32,v6:f32,v7:f32,v8:f32,val_cnt:u32)->f32 {
 var a0=v0;var a1=v1;var a2=v2;var a3=v3;var a4=v4;var a5=v5;var a6=v6;var a7=v7;var a8=v8;
 var lo=0.0;var hi=0.0;
 lo=min(a0,a1);hi=max(a0,a1);a0=lo;a1=hi; lo=min(a3,a4);hi=max(a3,a4);a3=lo;a4=hi; lo=min(a6,a7);hi=max(a6,a7);a6=lo;a7=hi;
 lo=min(a1,a2);hi=max(a1,a2);a1=lo;a2=hi; lo=min(a4,a5);hi=max(a4,a5);a4=lo;a5=hi; lo=min(a7,a8);hi=max(a7,a8);a7=lo;a8=hi;
 lo=min(a0,a1);hi=max(a0,a1);a0=lo;a1=hi; lo=min(a3,a4);hi=max(a3,a4);a3=lo;a4=hi; lo=min(a6,a7);hi=max(a6,a7);a6=lo;a7=hi;
 lo=min(a0,a3);hi=max(a0,a3);a0=lo;a3=hi; lo=min(a3,a6);hi=max(a3,a6);a3=lo;a6=hi; lo=min(a0,a3);hi=max(a0,a3);a0=lo;a3=hi;
 lo=min(a1,a4);hi=max(a1,a4);a1=lo;a4=hi; lo=min(a4,a7);hi=max(a4,a7);a4=lo;a7=hi; lo=min(a1,a4);hi=max(a1,a4);a1=lo;a4=hi;
 lo=min(a2,a5);hi=max(a2,a5);a2=lo;a5=hi; lo=min(a5,a8);hi=max(a5,a8);a5=lo;a8=hi; lo=min(a2,a5);hi=max(a2,a5);a2=lo;a5=hi;
 lo=min(a1,a3);hi=max(a1,a3);a1=lo;a3=hi; lo=min(a5,a7);hi=max(a5,a7);a5=lo;a7=hi; lo=min(a2,a6);hi=max(a2,a6);a2=lo;a6=hi;
 lo=min(a4,a6);hi=max(a4,a6);a4=lo;a6=hi; lo=min(a2,a4);hi=max(a2,a4);a2=lo;a4=hi; lo=min(a2,a3);hi=max(a2,a3);a2=lo;a3=hi;
 lo=min(a5,a6);hi=max(a5,a6);a5=lo;a6=hi;
 switch val_cnt {
  case 3u:{return a1;}
  case 4u:{return 0.5*(a1+a2);}
  case 5u:{return a2;}
  case 6u:{return 0.5*(a2+a3);}
  case 7u:{return a3;}
  case 8u:{return 0.5*(a3+a4);}
  default:{return a4;}
 }
}
fn dering_edge_minblur(
 w0:f32,w1:f32,w2:f32,w3:f32,centre:f32,w5:f32,w6:f32,w7:f32,w8:f32,valid_mask:u32,
)->f32 {
 let dm_full=dering_median9(w0,w1,w2,w3,centre,w5,w6,w7,w8)-centre;
 if dm_full==0.0 {return 0.0;}
 let nb_cnt=countOneBits(valid_mask);
 if nb_cnt>=2u {
  let ok0=(valid_mask&1u)!=0u;let ok1=(valid_mask&2u)!=0u;let ok2=(valid_mask&4u)!=0u;
  let ok3=(valid_mask&8u)!=0u;let ok4=(valid_mask&16u)!=0u;let ok5=(valid_mask&32u)!=0u;
  let ok6=(valid_mask&64u)!=0u;let ok7=(valid_mask&128u)!=0u;
  let nb_sum=select(0.0,w0,ok0)+select(0.0,w1,ok1)+select(0.0,w2,ok2)+select(0.0,w3,ok3)
   +select(0.0,w5,ok4)+select(0.0,w6,ok5)+select(0.0,w7,ok6)+select(0.0,w8,ok7);
  let med=dering_masked_median9(
   select(1e9,w0,ok0),select(1e9,w1,ok1),select(1e9,w2,ok2),select(1e9,w3,ok3),centre,
   select(1e9,w5,ok4),select(1e9,w6,ok5),select(1e9,w7,ok6),select(1e9,w8,ok7),nb_cnt+1u,
  );
  let dm=med-centre;let db=nb_sum/f32(nb_cnt)-centre;
  if dm_full*db>0.0&&dm*db>0.0 {
   let mag=min(abs(dm_full),min(abs(dm),abs(db)));
   return select(mag,-mag,db<0.0);
  }
  return 0.0;
 }
 let sum=w0+w1+w2+w3+centre+w5+w6+w7+w8;
 let db=(sum-9.0*centre)/9.0;
 if dm_full*db>0.0 {return select(db,dm_full,abs(dm_full)<abs(db));}
 return 0.0;
}
fn restore_dering(lx:u32,ly:u32)->f32 {
 let maximum=f32((1u<<params[8u])-1u);
 let scale=f32(1u<<(params[8u]-8u));
 let t0=(ly+3u)*24u+(lx+3u);let t1=t0+24u;let t2=t1+24u;
 let centre=dering_tile[t1+1u];
 let r0=(ly+2u)*22u+(lx+2u);let r1=r0+22u;let r2=r1+22u;
 if any(dering_grad[r1+1u]!=vec2(0.0)) {return centre/maximum;}
 let e00=any(dering_grad[r0]!=vec2(0.0));
 let e01=any(dering_grad[r0+1u]!=vec2(0.0));
 let e02=any(dering_grad[r0+2u]!=vec2(0.0));
 let e10=any(dering_grad[r1]!=vec2(0.0));
 let e12=any(dering_grad[r1+2u]!=vec2(0.0));
 let e20=any(dering_grad[r2]!=vec2(0.0));
 let e21=any(dering_grad[r2+1u]!=vec2(0.0));
 let e22=any(dering_grad[r2+2u]!=vec2(0.0));
 let band1=e00||e01||e02||e10||e12||e20||e21||e22;
 var ring_w=1.0;
 if !band1 {
  let m2=(ly+1u)*22u+(lx+1u);let m1=m2+22u;let m0=m1+22u;let p1=m0+22u;let p2=p1+22u;
  let band2=dering_ring_cached(dering_grad[m0],-2.0,0.0,0.25)
   ||dering_ring_cached(dering_grad[m0+4u],2.0,0.0,0.25)
   ||dering_ring_cached(dering_grad[m2+2u],0.0,-2.0,0.25)
   ||dering_ring_cached(dering_grad[p2+2u],0.0,2.0,0.25)
   ||dering_ring_cached(dering_grad[m2],-2.0,-2.0,0.25)
   ||dering_ring_cached(dering_grad[m2+4u],2.0,-2.0,0.25)
   ||dering_ring_cached(dering_grad[p2],-2.0,2.0,0.25)
   ||dering_ring_cached(dering_grad[p2+4u],2.0,2.0,0.25)
   ||dering_ring_cached(dering_grad[m1],-2.0,-1.0,0.25)
   ||dering_ring_cached(dering_grad[p1],-2.0,1.0,0.25)
   ||dering_ring_cached(dering_grad[m1+4u],2.0,-1.0,0.25)
   ||dering_ring_cached(dering_grad[p1+4u],2.0,1.0,0.25)
   ||dering_ring_cached(dering_grad[m2+1u],-1.0,-2.0,0.25)
   ||dering_ring_cached(dering_grad[m2+3u],1.0,-2.0,0.25)
   ||dering_ring_cached(dering_grad[p2+1u],-1.0,2.0,0.25)
   ||dering_ring_cached(dering_grad[p2+3u],1.0,2.0,0.25);
  if band2 {
   ring_w=0.70;
  } else {
   let n3=ly*22u+lx;let n1=(ly+2u)*22u+lx;let z0=n1+22u;let q1=z0+22u;let q3=(ly+6u)*22u+lx;
   let band3=dering_ring_cached(dering_grad[z0],-3.0,0.0,0.50)
    ||dering_ring_cached(dering_grad[z0+6u],3.0,0.0,0.50)
    ||dering_ring_cached(dering_grad[n3+3u],0.0,-3.0,0.50)
    ||dering_ring_cached(dering_grad[q3+3u],0.0,3.0,0.50)
    ||dering_ring_cached(dering_grad[n3],-3.0,-3.0,0.50)
    ||dering_ring_cached(dering_grad[n3+6u],3.0,-3.0,0.50)
    ||dering_ring_cached(dering_grad[q3],-3.0,3.0,0.50)
    ||dering_ring_cached(dering_grad[q3+6u],3.0,3.0,0.50)
    ||dering_ring_cached(dering_grad[n1],-3.0,-1.0,0.50)
    ||dering_ring_cached(dering_grad[q1],-3.0,1.0,0.50)
    ||dering_ring_cached(dering_grad[n1+6u],3.0,-1.0,0.50)
    ||dering_ring_cached(dering_grad[q1+6u],3.0,1.0,0.50)
    ||dering_ring_cached(dering_grad[n3+2u],-1.0,-3.0,0.50)
    ||dering_ring_cached(dering_grad[n3+4u],1.0,-3.0,0.50)
    ||dering_ring_cached(dering_grad[q3+2u],-1.0,3.0,0.50)
    ||dering_ring_cached(dering_grad[q3+4u],1.0,3.0,0.50);
   if !band3 {return centre/maximum;}
   ring_w=0.40;
  }
 }
 let w11=dering_tile[t0];let w12=dering_tile[t0+1u];let w13=dering_tile[t0+2u];
 let w21=dering_tile[t1];let w23=dering_tile[t1+2u];
 let w31=dering_tile[t2];let w32=dering_tile[t2+1u];let w33=dering_tile[t2+2u];
 let same_side=48.0*scale;
 let valid_mask=u32(!e00&&abs(w11-centre)<=same_side)
  |(u32(!e01&&abs(w12-centre)<=same_side)<<1u)
  |(u32(!e02&&abs(w13-centre)<=same_side)<<2u)
  |(u32(!e10&&abs(w21-centre)<=same_side)<<3u)
  |(u32(!e12&&abs(w23-centre)<=same_side)<<4u)
  |(u32(!e20&&abs(w31-centre)<=same_side)<<5u)
  |(u32(!e21&&abs(w32-centre)<=same_side)<<6u)
  |(u32(!e22&&abs(w33-centre)<=same_side)<<7u);
 let d=dering_edge_minblur(w11,w12,w13,w21,centre,w23,w31,w32,w33,valid_mask);
 var dark=12.0;var light=10.0;
 if ((params[838u]>>1u)&1u)!=0u {dark=8.0;light=6.0;}
 let t=select(light,dark,d<0.0)*scale;
 let f=clamp((2.0*t-abs(d))/t,0.0,1.0);
 let step_scale=select(ring_w,0.5*ring_w,gentle_sd_cleanup());
 return clamp(centre+step_scale*d*f,0.0,maximum)/maximum;
}
fn dering_chroma_filter(
 c00:f32,c01:f32,c02:f32,c10:f32,centre:f32,c12:f32,c20:f32,c21:f32,c22:f32,
 maximum:f32,cap:f32,same_side:f32,edge_mask:u32,step_scale:f32,
)->f32 {
 let valid_mask=u32((edge_mask&1u)==0u&&abs(c00-centre)<=same_side)
  |(u32((edge_mask&2u)==0u&&abs(c01-centre)<=same_side)<<1u)
  |(u32((edge_mask&4u)==0u&&abs(c02-centre)<=same_side)<<2u)
  |(u32((edge_mask&8u)==0u&&abs(c10-centre)<=same_side)<<3u)
  |(u32((edge_mask&16u)==0u&&abs(c12-centre)<=same_side)<<4u)
  |(u32((edge_mask&32u)==0u&&abs(c20-centre)<=same_side)<<5u)
  |(u32((edge_mask&64u)==0u&&abs(c21-centre)<=same_side)<<6u)
  |(u32((edge_mask&128u)==0u&&abs(c22-centre)<=same_side)<<7u);
 let d=dering_edge_minblur(c00,c01,c02,c10,centre,c12,c20,c21,c22,valid_mask);
 let f=clamp((2.0*cap-abs(d))/cap,0.0,1.0);
 return clamp(centre+step_scale*d*f,0.0,maximum)/maximum;
}
fn dering_chroma_tap_uv(p:vec2<i32>,chigh:vec2<i32>)->vec2<f32> {
 let q=vec2<u32>(clamp(p,vec2(0),chigh));
 return dering_source_uv(q.x,q.y);
}
fn restore_dering_chroma_pair(at:vec2<u32>,csize:vec2<u32>)->vec2<f32> {
 let maximum=f32((1u<<params[8u])-1u);
 let cx=(at.x%8u)+1u;let cy=(at.y%8u)+1u;
 let cr0=(cy-1u)*10u+(cx-1u);let cr1=cr0+10u;let cr2=cr1+10u;
 let own=dering_cedge[cr1+1u]!=0u;
 let edge_mask=dering_cedge[cr0]
  |(dering_cedge[cr0+1u]<<1u)
  |(dering_cedge[cr0+2u]<<2u)
  |(dering_cedge[cr1]<<3u)
  |(dering_cedge[cr1+2u]<<4u)
  |(dering_cedge[cr2]<<5u)
  |(dering_cedge[cr2+1u]<<6u)
  |(dering_cedge[cr2+2u]<<7u);
 if own||edge_mask==0u {
  return dering_source_uv(at.x,at.y)/maximum;
 }
 let scale=f32(1u<<(params[8u]-8u));
 let chigh=vec2<i32>(csize)-vec2(1);
 let origin=vec2<i32>(at);
 let cap=select(12.0,6.0,((params[838u]>>1u)&1u)!=0u)*scale;
 let same_side=36.0*scale;
 let step_scale=select(1.0,0.5,gentle_sd_cleanup());
 let centre=dering_chroma_tap_uv(origin,chigh);
 let c00=dering_chroma_tap_uv(origin+vec2(-1,-1),chigh);
 let c01=dering_chroma_tap_uv(origin+vec2(0,-1),chigh);
 let c02=dering_chroma_tap_uv(origin+vec2(1,-1),chigh);
 let c10=dering_chroma_tap_uv(origin+vec2(-1,0),chigh);
 let c12=dering_chroma_tap_uv(origin+vec2(1,0),chigh);
 let c20=dering_chroma_tap_uv(origin+vec2(-1,1),chigh);
 let c21=dering_chroma_tap_uv(origin+vec2(0,1),chigh);
 let c22=dering_chroma_tap_uv(origin+vec2(1,1),chigh);
 return vec2(
  dering_chroma_filter(c00.x,c01.x,c02.x,c10.x,centre.x,c12.x,c20.x,c21.x,c22.x,maximum,cap,same_side,edge_mask,step_scale),
  dering_chroma_filter(c00.y,c01.y,c02.y,c10.y,centre.y,c12.y,c20.y,c21.y,c22.y,maximum,cap,same_side,edge_mask,step_scale),
 );
}
fn restore_dering_chroma_pair_444(at:vec2<u32>,lx:u32,ly:u32,csize:vec2<u32>)->vec2<f32> {
 let maximum=f32((1u<<params[8u])-1u);
 let r0=(ly+2u)*22u+(lx+2u);let r1=r0+22u;let r2=r1+22u;
 let own=any(dering_grad[r1+1u]!=vec2(0.0));
 let edge_mask=u32(any(dering_grad[r0]!=vec2(0.0)))
  |(u32(any(dering_grad[r0+1u]!=vec2(0.0)))<<1u)
  |(u32(any(dering_grad[r0+2u]!=vec2(0.0)))<<2u)
  |(u32(any(dering_grad[r1]!=vec2(0.0)))<<3u)
  |(u32(any(dering_grad[r1+2u]!=vec2(0.0)))<<4u)
  |(u32(any(dering_grad[r2]!=vec2(0.0)))<<5u)
  |(u32(any(dering_grad[r2+1u]!=vec2(0.0)))<<6u)
  |(u32(any(dering_grad[r2+2u]!=vec2(0.0)))<<7u);
 if own||edge_mask==0u {
  return dering_source_uv(at.x,at.y)/maximum;
 }
 let scale=f32(1u<<(params[8u]-8u));
 let chigh=vec2<i32>(csize)-vec2(1);
 let origin=vec2<i32>(at);
 let cap=select(12.0,6.0,((params[838u]>>1u)&1u)!=0u)*scale;
 let same_side=36.0*scale;
 let step_scale=select(1.0,0.5,gentle_sd_cleanup());
 let centre=dering_chroma_tap_uv(origin,chigh);
 let c00=dering_chroma_tap_uv(origin+vec2(-1,-1),chigh);
 let c01=dering_chroma_tap_uv(origin+vec2(0,-1),chigh);
 let c02=dering_chroma_tap_uv(origin+vec2(1,-1),chigh);
 let c10=dering_chroma_tap_uv(origin+vec2(-1,0),chigh);
 let c12=dering_chroma_tap_uv(origin+vec2(1,0),chigh);
 let c20=dering_chroma_tap_uv(origin+vec2(-1,1),chigh);
 let c21=dering_chroma_tap_uv(origin+vec2(0,1),chigh);
 let c22=dering_chroma_tap_uv(origin+vec2(1,1),chigh);
 return vec2(
  dering_chroma_filter(c00.x,c01.x,c02.x,c10.x,centre.x,c12.x,c20.x,c21.x,c22.x,maximum,cap,same_side,edge_mask,step_scale),
  dering_chroma_filter(c00.y,c01.y,c02.y,c10.y,centre.y,c12.y,c20.y,c21.y,c22.y,maximum,cap,same_side,edge_mask,step_scale),
 );
}

// libplacebo v7.360.0 pl_shader_deband: nearest samples, threshold/1000,
// four mirrored offsets, original input at each iteration, grain/1000 at end.
// Integer PCG, Q14 directions and Q8 radius match restore.rs exactly.
fn restore_direction(index:u32)->vec2<u32> {
 switch index {
  case 0u:{return vec2(16364u,804u);}
  case 1u:{return vec2(16207u,2404u);}
  case 2u:{return vec2(15893u,3981u);}
  case 3u:{return vec2(15426u,5520u);}
  case 4u:{return vec2(14811u,7005u);}
  case 5u:{return vec2(14053u,8423u);}
  case 6u:{return vec2(13160u,9760u);}
  case 7u:{return vec2(12140u,11003u);}
  case 8u:{return vec2(11003u,12140u);}
  case 9u:{return vec2(9760u,13160u);}
  case 10u:{return vec2(8423u,14053u);}
  case 11u:{return vec2(7005u,14811u);}
  case 12u:{return vec2(5520u,15426u);}
  case 13u:{return vec2(3981u,15893u);}
  case 14u:{return vec2(2404u,16207u);}
  default:{return vec2(804u,16364u);}
 }
}
fn restore_random(state:ptr<function,u32>)->u32 {
 *state=(*state)*747796405u+2891336453u;
 let word=(((*state)>>(((*state)>>28u)+4u))^(*state))*277803737u;
 return (word>>22u)^word;
}
fn deband_raw_floor(brightness:f32)->f32 {
 if (params[838u]&1024u)==0u {return 0.0;}
 let at=clamp((brightness-16.0)/32.0,0.0,7.0);
 let low=min(u32(floor(at)),6u);
 let t=at-f32(low);
 return bitcast<f32>(params[296u+low])*(1.0-t)+bitcast<f32>(params[297u+low])*t;
}
fn deband_source_uv(x:u32,y:u32)->vec2<f32> {
 let maximum=f32((1u<<params[8u])-1u);
 let crow=chroma_row();
 if (params[838u]&16384u)!=0u {
  let m=(params[838u]>>17u)&3u;
  if m==0u {return source_code_uv(x,y);}
  if m==1u {return unpack2x16unorm(restored[compact_words()+params[41u]+y*crow+x])*maximum;}
  let cb=region_base(8u);return vec2(clean_code(1u,x,y,cb),clean_code(2u,x,y,cb));
 }
 if dering_active() {
  return unpack2x16unorm(restored[region_base(4u)+params[41u]+y*crow+x])*maximum;
 }
 if clean_active() {
  if deblock_active() {
   return unpack2x16unorm(restored[region_base(8u)+params[41u]+y*crow+x])*maximum;
  }
  return vec2(clean_code(1u,x,y,region_base(8u)),clean_code(2u,x,y,region_base(8u)));
 }
 if deblock_active() {
  return unpack2x16unorm(restored[region_base(4096u)+params[41u]+y*crow+x])*maximum;
 }
 return source_code_uv(x,y);
}
// Shared-memory preload for mode 8: computes local |x - median3x3(x)| over 5x5 neighborhoods
// once per tile so grain detection costs ~5 reads/thread instead of 225.
// Reuses dering_tile and dering_grad; per-thread chroma hf5 sits in private deband_chf_a/b.
fn deband_preload(gid:vec2<u32>,local:u32) {
 let size=vec2(params[0u],params[1u]);
 let lhigh=vec2<i32>(size)-vec2(1);
 let chroma=chroma_size();
 let chigh=vec2<i32>(chroma)-vec2(1);
 let scale=f32(1u<<(params[8u]-8u));
 let wg_x=(gid.x/8u)*8u;
 let wg_y=(gid.y/8u)*8u;
 deband_chf_a=vec2(0.0);
 deband_chf_b=vec2(0.0);
 if local==0u {tile_bounds=vec2(u32(wg_y<chroma.y&&!anime_source_detail()),chroma_sub_x());}
 let tb=workgroupUniformLoad(&tile_bounds);
 let do_chroma=tb.x!=0u;
 let is_sub_x=tb.y!=0u;
 if do_chroma {
  if is_sub_x {
   let cox=i32(wg_x)-3;let coy=i32(wg_y)-3;
   for(var i=local;i<196u;i+=64u) {
    let pos=vec2<u32>(clamp(vec2(cox+i32(i%14u),coy+i32(i/14u)),vec2(0),chigh));
    let uv=deband_source_uv(pos.x,pos.y);
    dering_tile[i]=uv.x;
    dering_tile[196u+i]=uv.y;
   }
   workgroupBarrier();
   for(var i=local;i<144u;i+=64u) {
    let hx=i%12u;let hy=i/12u;
    let r0=hy*14u+hx;let r1=r0+14u;let r2=r1+14u;
    let cb=dering_tile[r1+1u];
    let mb=dering_median9(
     dering_tile[r0],dering_tile[r0+1u],dering_tile[r0+2u],
     dering_tile[r1],cb,dering_tile[r1+2u],
     dering_tile[r2],dering_tile[r2+1u],dering_tile[r2+2u],
    );
    let s0=196u+r0;let s1=s0+14u;let s2=s1+14u;
    let cr=dering_tile[s1+1u];
    let mr=dering_median9(
     dering_tile[s0],dering_tile[s0+1u],dering_tile[s0+2u],
     dering_tile[s1],cr,dering_tile[s1+2u],
     dering_tile[s2],dering_tile[s2+1u],dering_tile[s2+2u],
    );
    dering_grad[i]=vec2(abs(cb-mb),abs(cr-mr))/scale;
   }
   workgroupBarrier();
   let cx=i32(gid.x);let cy=i32(gid.y);
   var chf=vec2(0.0);
   if cx<=chigh.x&&cy<=chigh.y {
    let base_x=i32(wg_x)-2;let base_y=i32(wg_y)-2;
    var sum=vec2(0.0);
    for(var oy=-2;oy<=2;oy++) {
     let hy=u32(clamp(cy+oy,0,chigh.y)-base_y);
     for(var ox=-2;ox<=2;ox++) {
      let hx=u32(clamp(cx+ox,0,chigh.x)-base_x);
      sum+=dering_grad[hy*12u+hx];
     }
    }
    chf=sum/25.0;
   }
   deband_chf_a=chf;
   workgroupBarrier();
  } else {
   let cox=i32(wg_x*2u)-3;let coy=i32(wg_y)-3;
   for(var i=local;i<308u;i+=64u) {
    let pos=vec2<u32>(clamp(vec2(cox+i32(i%22u),coy+i32(i/22u)),vec2(0),chigh));
    dering_tile[i]=deband_source_uv(pos.x,pos.y).x;
   }
   workgroupBarrier();
   for(var i=local;i<240u;i+=64u) {
    let hx=i%20u;let hy=i/20u;
    let r0=hy*22u+hx;let r1=r0+22u;let r2=r1+22u;
    let c=dering_tile[r1+1u];
    let m=dering_median9(
     dering_tile[r0],dering_tile[r0+1u],dering_tile[r0+2u],
     dering_tile[r1],c,dering_tile[r1+2u],
     dering_tile[r2],dering_tile[r2+1u],dering_tile[r2+2u],
    );
    dering_grad[i]=vec2(abs(c-m)/scale,0.0);
   }
   workgroupBarrier();
   for(var i=local;i<308u;i+=64u) {
    let pos=vec2<u32>(clamp(vec2(cox+i32(i%22u),coy+i32(i/22u)),vec2(0),chigh));
    dering_tile[i]=deband_source_uv(pos.x,pos.y).y;
   }
   workgroupBarrier();
   for(var i=local;i<240u;i+=64u) {
    let hx=i%20u;let hy=i/20u;
    let r0=hy*22u+hx;let r1=r0+22u;let r2=r1+22u;
    let c=dering_tile[r1+1u];
    let m=dering_median9(
     dering_tile[r0],dering_tile[r0+1u],dering_tile[r0+2u],
     dering_tile[r1],c,dering_tile[r1+2u],
     dering_tile[r2],dering_tile[r2+1u],dering_tile[r2+2u],
    );
    dering_grad[i].y=abs(c-m)/scale;
   }
   workgroupBarrier();
   let base_x=i32(wg_x*2u)-2;let base_y=i32(wg_y)-2;
   let cy=i32(gid.y);
   if cy<=chigh.y {
    let cx0=i32(gid.x*2u);
    if cx0<=chigh.x {
     var sum=vec2(0.0);
     for(var oy=-2;oy<=2;oy++) {
      let hy=u32(clamp(cy+oy,0,chigh.y)-base_y);
      for(var ox=-2;ox<=2;ox++) {
       let hx=u32(clamp(cx0+ox,0,chigh.x)-base_x);
       sum+=dering_grad[hy*20u+hx];
      }
     }
     deband_chf_a=sum/25.0;
    }
    let cx1=min(cx0+1,chigh.x);
    if cx0+1<=chigh.x {
     var sum=vec2(0.0);
     for(var oy=-2;oy<=2;oy++) {
      let hy=u32(clamp(cy+oy,0,chigh.y)-base_y);
      for(var ox=-2;ox<=2;ox++) {
       let hx=u32(clamp(cx1+ox,0,chigh.x)-base_x);
       sum+=dering_grad[hy*20u+hx];
      }
     }
     deband_chf_b=sum/25.0;
    }
   }
   workgroupBarrier();
  }
 }
 let lox=i32(wg_x*2u)-3;let loy=i32(wg_y)-3;
 for(var i=local;i<308u;i+=64u) {
  let pos=vec2<u32>(clamp(vec2(lox+i32(i%22u),loy+i32(i/22u)),vec2(0),lhigh));
  dering_tile[i]=deband_source(0u,pos.x,pos.y);
 }
 workgroupBarrier();
 for(var i=local;i<240u;i+=64u) {
  let hx=i%20u;let hy=i/20u;
  let r0=hy*22u+hx;let r1=r0+22u;let r2=r1+22u;
  let c=dering_tile[r1+1u];
  let m=dering_median9(
   dering_tile[r0],dering_tile[r0+1u],dering_tile[r0+2u],
   dering_tile[r1],c,dering_tile[r1+2u],
   dering_tile[r2],dering_tile[r2+1u],dering_tile[r2+2u],
  );
  dering_grad[i]=vec2(abs(c-m)/scale,0.0);
 }
 workgroupBarrier();
 let base_x=i32(wg_x*2u)-2;
 for(var i=local;i<192u;i+=64u) {
  let hx_out=i%16u;let hy=i/16u;
  let px_c=i32(wg_x*2u+hx_out);
  var hsum=0.0;
  for(var ox=-2;ox<=2;ox++) {
   let hx=u32(clamp(px_c+ox,0,lhigh.x)-base_x);
   hsum+=dering_grad[hy*20u+hx].x;
  }
  dering_grad[hy*16u+hx_out].y=hsum;
 }
 workgroupBarrier();
}
fn deband_luma_pass(
 cur:f32,origin:vec2<i32>,high:vec2<i32>,dist:u32,dir_idx:u32,t:f32,w_mask:f32,use_mid:bool,
)->f32 {
 let direction=restore_direction(dir_idx);
 let delta=vec2<i32>((dist*direction+vec2(2097152u))>>vec2(22u));
 var sum=0.0;var max_d=0.0;
 for(var k=0u;k<4u;k++) {
  let sign=vec2<i32>(select(1,-1,k==1u||k==2u),select(1,-1,k>=2u));
  let pos=vec2<u32>(clamp(origin+delta*sign,vec2(0),high));
  let s=deband_source(0u,pos.x,pos.y);
  sum+=s;max_d=max(max_d,abs(s-cur));
 }
 if max_d>=1.50*t {return cur;}
 var avg=sum*0.25;
 var w_mid=1.0;
 if use_mid {
  let hdelta=vec2<i32>(delta.x/2,delta.y/2);
  var mid_d=0.0;
  for(var k=0u;k<4u;k++) {
   let sign=vec2<i32>(select(1,-1,k==1u||k==2u),select(1,-1,k>=2u));
   let pos=vec2<u32>(clamp(origin+hdelta*sign,vec2(0),high));
   let m=deband_source(0u,pos.x,pos.y);
   sum+=m;mid_d=max(mid_d,abs(m-cur));
  }
  if mid_d>=1.50*t {return cur;}
  avg=sum*0.125;
  w_mid=clamp((1.50*t-mid_d)/(0.6*t),0.0,1.0);
 }
 let diff=abs(cur-avg);
 if diff>=1.25*t {return cur;}
 let w_diff=clamp((1.25*t-diff)/(0.5*t),0.0,1.0);
 let w_edge=clamp((1.50*t-max_d)/(0.6*t),0.0,1.0);
 return mix(cur,avg,w_diff*w_edge*w_mid*w_mask);
}
fn restore_deband_luma(lx:u32,ly:u32,at:vec2<u32>,size:vec2<u32>)->f32 {
 let source_detail=anime_source_detail();
 let position=at.x^(at.y*0x9e3779b9u);
 let frame=params[11u]^(params[12u]*0x85ebca6bu);
 // Stable taps avoid introducing motion in an otherwise stationary flat area.
 var state=position^select(frame,0u,source_detail);
 let maximum=f32((1u<<params[8u])-1u);
 let high=vec2<i32>(size)-vec2(1);
 let origin=vec2<i32>(at);
 let centre=dering_tile[(ly+3u)*22u+(lx+3u)];
 let own_hf=dering_grad[(ly+2u)*20u+(lx+2u)].x;
 var res=centre;
 var w_mask=0.0;
 if !(own_hf>=1.1) {
  let scale=f32(1u<<(params[8u]-8u));
  var vsum=0.0;var vsq=0.0;
  for(var oy=1u;oy<=5u;oy++) {
   let row=(ly+oy)*22u+lx;
   for(var ox=1u;ox<=5u;ox++) {
    let d=(dering_tile[row+ox]-centre)/scale;
    vsum+=d;vsq+=d*d;
   }
  }
  let mean=vsum/25.0;
  let var5=max(vsq/25.0-mean*mean,0.0);
  let base_y=i32((at.y/8u)*8u)-2;
  var hf_sum=0.0;
  for(var oy=-2;oy<=2;oy++) {
   let hy=u32(clamp(origin.y+oy,0,high.y)-base_y);
   hf_sum+=dering_grad[hy*16u+lx].y;
  }
  let hf5=hf_sum/25.0;
  let fl=deband_raw_floor(centre/scale+mean);
  let hf_hi=clamp(0.28-0.10*max(fl-0.4,0.0),0.14,0.28);
  let hf_lo=0.45*hf_hi;
  let w_grain=clamp((hf_hi-hf5)/(hf_hi-hf_lo),0.0,1.0);
  let w_var=clamp((3.5-var5)/1.5,0.0,1.0);
  let w_iso=clamp((1.1-own_hf)/0.6,0.0,1.0);
  w_mask=w_grain*w_var*w_iso*select(1.0,0.25,source_detail);
 }
 // Always advance pass-1 PRNG twice so synthetic grain matches deferred_deband_grain.
 let r1a=restore_random(&state);
 let r1b=restore_random(&state);
 if w_mask>0.0 {
  let t1=3.0*maximum/1000.0;
  let t2=12.5*maximum/1000.0;
  let dist1=1024u+(((r1a>>16u)*3072u)>>16u);
  res=deband_luma_pass(res,origin,high,dist1,r1b&15u,t1,w_mask,false);
  var state2=state^0x6a09e667u;
  let dist2=(1024u+(((restore_random(&state2)>>16u)*3072u)>>16u))*2u;
  let dir2=restore_random(&state2)&15u;
  res=deband_luma_pass(res,origin,high,dist2,dir2,t2,w_mask,true);
 }
 let grain=bitcast<f32>(params[42u]);
 if grain>0.0&&params[837u]==0u {
  if source_detail {
   state=position^frame;
   let distance_seed=restore_random(&state);let direction_seed=restore_random(&state);
  }
  let noise=f32(restore_random(&state)>>8u)/16777216.0-0.5;
  res+=min(abs(res),grain*maximum/1000.0)*noise;
 }
 return clamp(res/maximum,0.0,1.0);
}
fn deband_luma_block(p:vec2<i32>,chigh:vec2<i32>,lhigh:vec2<i32>)->f32 {
 let q=clamp(p,vec2(0),chigh);
 let sx=chroma_sub_x();let sy=chroma_sub_y();
 if sx==0u {return deband_source(0u,u32(q.x),u32(q.y));}
 let lx0=u32(q.x*2);let lx1=u32(min(q.x*2+1,lhigh.x));
 if sy==0u {
  let ly=u32(q.y);
  return 0.5*(deband_source(0u,lx0,ly)+deband_source(0u,lx1,ly));
 }
 let ly0=u32(q.y*2);let ly1=u32(min(q.y*2+1,lhigh.y));
 return 0.25*(deband_source(0u,lx0,ly0)+deband_source(0u,lx1,ly0)
  +deband_source(0u,lx0,ly1)+deband_source(0u,lx1,ly1));
}
fn deband_chroma_pass_pair(
 cur:vec2<f32>,origin:vec2<i32>,chigh:vec2<i32>,lhigh:vec2<i32>,
 dist:u32,dir_idx:u32,th_c:f32,th_y:f32,w_cg:vec2<f32>,yc0:ptr<function,f32>,
)->vec2<f32> {
 let direction=restore_direction(dir_idx);
 let delta=vec2<i32>((dist*direction+vec2(2097152u))>>vec2(22u));
 var cavg=vec2(0.0);var cmax_d=vec2(0.0);
 for(var k=0u;k<4u;k++) {
  let sign=vec2<i32>(select(1,-1,k==1u||k==2u),select(1,-1,k>=2u));
  let pos=vec2<u32>(clamp(origin+delta*sign,vec2(0),chigh));
  let s=deband_source_uv(pos.x,pos.y);
  cavg+=s;cmax_d=max(cmax_d,abs(s-cur));
 }
 cavg*=0.25;
 let cdiff=abs(cur-cavg);
 let keep=(w_cg>vec2(0.0))&(cdiff<vec2(1.25*th_c))&(cmax_d<vec2(1.50*th_c));
 if !any(keep) {return cur;}
 if *yc0<0.0 {*yc0=deband_luma_block(origin,chigh,lhigh);}
 let y0=*yc0;
 var ymax_d=0.0;
 for(var k=0u;k<4u;k++) {
  let sign=vec2<i32>(select(1,-1,k==1u||k==2u),select(1,-1,k>=2u));
  ymax_d=max(ymax_d,abs(deband_luma_block(origin+delta*sign,chigh,lhigh)-y0));
 }
 let wy=clamp((1.50*th_y-ymax_d)/(0.6*th_y),0.0,1.0);
 if wy<=0.0 {return cur;}
 let wd=clamp((vec2(1.25*th_c)-cdiff)/(0.5*th_c),vec2(0.0),vec2(1.0));
 let we=clamp((vec2(1.50*th_c)-cmax_d)/(0.6*th_c),vec2(0.0),vec2(1.0));
 let w=select(vec2(0.0),wd*we*wy*w_cg,keep);
 return mix(cur,cavg,w);
}
fn restore_deband_chroma_pair(at:vec2<u32>,csize:vec2<u32>,lsize:vec2<u32>,chf:vec2<f32>)->vec2<f32> {
 let maximum=f32((1u<<params[8u])-1u);
 var res=deband_source_uv(at.x,at.y);
 let w_cg=clamp((vec2(0.28)-chf)/0.16,vec2(0.0),vec2(1.0));
 if !any(w_cg>vec2(0.0)) {return clamp(res/maximum,vec2(0.0),vec2(1.0));}
 let frame=params[11u]^(params[12u]*0x85ebca6bu);
 var state=at.x^(at.y*0x9e3779b9u)^frame;
 let chigh=vec2<i32>(csize)-vec2(1);
 let lhigh=vec2<i32>(lsize)-vec2(1);
 let origin=vec2<i32>(at);
 let th_y=16.0*maximum/1000.0;
 var yc0=-1.0;
 let dist1=640u+(((restore_random(&state)>>16u)*1920u)>>16u);
 let dir1=restore_random(&state)&15u;
 res=deband_chroma_pass_pair(res,origin,chigh,lhigh,dist1,dir1,6.0*maximum/1000.0,th_y,w_cg,&yc0);
 var state2=state^0x6a09e667u;
 let dist2=1280u+(((restore_random(&state2)>>16u)*3840u)>>16u);
 let dir2=restore_random(&state2)&15u;
 res=deband_chroma_pass_pair(res,origin,chigh,lhigh,dist2,dir2,7.8*maximum/1000.0,th_y,w_cg,&yc0);
 return clamp(res/maximum,vec2(0.0),vec2(1.0));
}
// The same deband PCG sequence, deferred only for the guided path.
fn deferred_deband_grain(at:vec2<u32>,value:f32)->f32 {
 var state=at.x^(at.y*0x9e3779b9u)^params[11u]^(params[12u]*0x85ebca6bu);
 let distance=restore_random(&state);let direction=restore_random(&state);
 let noise=f32(restore_random(&state)>>8u)/16777216.0-0.5;
 let maximum=f32((1u<<params[8u])-1u);let grain=bitcast<f32>(params[42u])*maximum/1000.0;
 return clamp(value+min(abs(value),grain)*noise,0.0,maximum)-value;
}
fn restore_planes(at:vec2<u32>) {
 let size=vec2(params[0u],params[1u]);let x=at.x*2u;
 let second=vec2(min(x+1u,size.x-1u),at.y);
 let maximum=f32((1u<<params[8u])-1u);
 var base=0u;var a=0.0;var b=0.0;
 let lx_a=(at.x%8u)*2u;
 let lx_b=select(lx_a+1u,lx_a,x+1u>=size.x);
 let ly=at.y%8u;
 if dispatch.mode==10u {
  base=region_base(4u);
  a=restore_dering(lx_a,ly);
  b=restore_dering(lx_b,ly);
 } else if dispatch.mode==9u {
  base=region_base(8u);
  a=restore_clean(0u,vec2(x,at.y),0u,18u,lx_a,ly);
  b=restore_clean(0u,second,0u,18u,lx_b,ly);
 } else if dispatch.mode==8u {
  a=restore_deband_luma(lx_a,ly,vec2(x,at.y),size);
  b=restore_deband_luma(lx_b,ly,second,size);
 }
 restored[base+at.y*params[40u]+at.x]=pack2x16unorm(vec2(a,b));
 let chroma=chroma_size();
 let crow=chroma.x;
 if !(dispatch.mode==8u&&anime_source_detail()) {
  if chroma_sub_x()==0u {
   var cb=0.0;var cr=0.0;
   if dispatch.mode==10u {let uv=restore_dering_chroma_pair_444(vec2(x,at.y),lx_a,ly,chroma);cb=uv.x;cr=uv.y;}
   else if dispatch.mode==9u {cb=restore_clean(1u,vec2(x,at.y),180u,18u,lx_a,ly);cr=restore_clean(2u,vec2(x,at.y),360u,18u,lx_a,ly);}
   else if dispatch.mode==8u {let uv=restore_deband_chroma_pair(vec2(x,at.y),chroma,size,deband_chf_a);cb=uv.x;cr=uv.y;}
   restored[base+params[41u]+at.y*crow+x]=pack2x16unorm(vec2(cb,cr));
   if x+1u<chroma.x {
    var cb2=0.0;var cr2=0.0;
    if dispatch.mode==10u {let uv=restore_dering_chroma_pair_444(second,lx_b,ly,chroma);cb2=uv.x;cr2=uv.y;}
    else if dispatch.mode==9u {cb2=restore_clean(1u,second,180u,18u,lx_b,ly);cr2=restore_clean(2u,second,360u,18u,lx_b,ly);}
    else if dispatch.mode==8u {let uv=restore_deband_chroma_pair(second,chroma,size,deband_chf_b);cb2=uv.x;cr2=uv.y;}
    restored[base+params[41u]+at.y*crow+x+1u]=pack2x16unorm(vec2(cb2,cr2));
   }
  } else if all(at<chroma) {
   var cb=0.0;var cr=0.0;
   if dispatch.mode==10u {let uv=restore_dering_chroma_pair(at,chroma);cb=uv.x;cr=uv.y;}
   else if dispatch.mode==9u {let cx=at.x%8u;let cy=at.y%8u;cb=restore_clean(1u,at,180u,10u,cx,cy);cr=restore_clean(2u,at,280u,10u,cx,cy);}
   else if dispatch.mode==8u {let uv=restore_deband_chroma_pair(at,chroma,size,deband_chf_a);cb=uv.x;cr=uv.y;}
   restored[base+params[41u]+at.y*crow+at.x]=pack2x16unorm(vec2(cb,cr));
  }
 }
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
// Retain about ten additional mantissa bits per channel in the spare alpha
// word between conversion/scale passes. The carrier is always finite/normal;
// tone/overlay restore ordinary alpha one before any public image is consumed.
fn wide_less(a:vec2<f32>,b:vec2<f32>)->bool {return a.x<b.x||(a.x==b.x&&a.y<b.y);}
fn wide_min(a:vec2<f32>,b:vec2<f32>)->vec2<f32>{if wide_less(a,b){return a;}return b;}
fn wide_max(a:vec2<f32>,b:vec2<f32>)->vec2<f32>{if wide_less(a,b){return b;}return a;}
fn wide_antiring(sum:vec2<f32>,a:vec2<f32>,b:vec2<f32>,strength:f32)->vec2<f32>{
 let clamped=wide_min(wide_max(sum,wide_min(a,b)),wide_max(a,b));
 return wide_add(sum,wide_mul(wide(strength),wide_add(clamped,-sum)));
}
fn wide_weight(table:u32,at:u32)->vec2<f32>{return vec2(bitcast<f32>(tables[at+1u]),bitcast<f32>(tables[at+1u+tables[table+7u]]));}
fn wide_uv_horizontal(plane:u32,x:u32,y:u32)->vec2<f32>{
 let table=params[30u];let row=table+8u+4u*x;let start=table+tables[row];var sum=wide(0.0);
 for(var k=0u;k<tables[row+1u];k++){let t=start+2u*k;sum=wide_add(sum,wide_mul(wide(sample_code(plane,tables[t],y)),wide_weight(table,t)));}
 if bitcast<f32>(tables[table+6u])==0.0{return sum;}
 return wide_antiring(sum,wide(sample_code(plane,tables[row+2u],y)),wide(sample_code(plane,tables[row+3u],y)),bitcast<f32>(tables[table+6u]));
}
// Every invocation, including the partial edge group, reaches the barrier.
// Plan construction proves that all vertical taps/antiring centers fit16rows.
fn wide_preload_uv(gid:vec2<u32>,local:u32) {
 let table=params[31u];let first=(gid.y/8u)*8u+params[3u];let last=min(first+7u,params[3u]+params[5u]-1u);
 if local==0u&&params[17u]==0u {
  var low=0xffffffffu;var high=0u;
  for(var y=first;y<=last;y++) {
   let row=table+8u+4u*y;let start=table+tables[row];
   low=min(low,min(tables[row+2u],tables[row+3u]));high=max(high,max(tables[row+2u],tables[row+3u]));
   for(var k=0u;k<tables[row+1u];k++){let source_y=tables[start+2u*k];low=min(low,source_y);high=max(high,source_y);}
  }
  tile_bounds=vec2(low,high);
 }
 workgroupBarrier();
 if params[9u]!=3u&&params[17u]==0u {
  let low=tile_bounds.x;let high=tile_bounds.y;tile_row_base=low;
  for(var i=local;i<8u*(high-low+1u);i+=64u) {
   let x=min((gid.x/8u)*8u+i%8u+params[2u],params[2u]+params[4u]-1u);let y=low+i/8u;
   tile_u[i]=wide_uv_horizontal(1u,x,y);tile_v[i]=wide_uv_horizontal(2u,x,y);
  }
 } else if params[17u]!=0u {
  polar_preload_uv(gid,local);
 }
 workgroupBarrier();
}
fn wide_cached_uv(plane:u32,x:u32,y:u32)->vec2<f32> {
 let index=(y-tile_row_base)*8u+(x-params[2u])%8u;
 if plane==1u{return tile_u[index];}return tile_v[index];
}
fn wide_uv(plane:u32,x:u32,y:u32)->vec2<f32>{
 let table=params[31u];let row=table+8u+4u*y;let start=table+tables[row];var sum=wide(0.0);
 for(var k=0u;k<tables[row+1u];k++){let t=start+2u*k;sum=wide_add(sum,wide_mul(wide_cached_uv(plane,x,tables[t]),wide_weight(table,t)));}
 if bitcast<f32>(tables[table+6u])==0.0{return sum;}
 return wide_antiring(sum,wide_cached_uv(plane,x,tables[row+2u]),wide_cached_uv(plane,x,tables[row+3u]),bitcast<f32>(tables[table+6u]));
}
fn scale_tiled()->bool {return false;}
fn scale_preload(gid:vec2<u32>,local:u32,vertical:bool) {
 if scale_tiled() {
  let table=params[select(32u,33u,vertical)];
  let wg_x=select((gid.x/16u)*16u,(gid.x/8u)*8u,vertical);
  let wg_y=select((gid.y/8u)*8u,(gid.y/16u)*16u,vertical);
  if local==0u {
   var low=0xffffffffu;var high=0u;
   let first=select(wg_x,wg_y,vertical);
   let limit=select(dispatch.width,dispatch.height,vertical);
   let last=min(first+15u,limit-1u);
   for(var idx=first;idx<=last;idx++) {
    let row=table+8u+4u*idx;let start=table+tables[row];
    low=min(low,min(tables[row+2u],tables[row+3u]));
    high=max(high,max(tables[row+2u],tables[row+3u]));
    for(var k=0u;k<tables[row+1u];k++) {
     let src_i=tables[start+2u*k];low=min(low,src_i);high=max(high,src_i);
    }
   }
   tile_bounds=vec2(low,high);
  }
 }
 workgroupBarrier();
 if scale_tiled() {
  let low=tile_bounds.x;let span=tile_bounds.y-low+1u;
  if span<=48u {
   if !vertical {
    let wg_y=(gid.y/8u)*8u;let y_max=params[5u]-1u;
    for(var i=local;i<span*8u;i+=128u) {
     let x=low+i%span;let y=min(wg_y+i/span,y_max);
     scale_tile[i]=textureLoad(rgb_input,vec2<i32>(i32(x),i32(y)),0);
    }
   } else {
    let wg_x=(gid.x/8u)*8u;let x_max=dispatch.width-1u;
    for(var i=local;i<span*8u;i+=128u) {
     let x=min(wg_x+i%8u,x_max);let y=low+i/8u;
     scale_tile[i]=textureLoad(rgb_input,vec2<i32>(i32(x),i32(y)),0);
    }
   }
  }
 }
 workgroupBarrier();
}
fn scale_sample(at:vec2<u32>,idx:u32,vertical:bool)->vec4<f32> {
 if scale_tiled() {
  let low=tile_bounds.x;let span=tile_bounds.y-low+1u;
  if span<=48u {
   if !vertical {return scale_tile[(at.y%8u)*span+(idx-low)];}
   return scale_tile[(idx-low)*8u+(at.x%8u)];
  }
 }
 let xy=select(vec2(idx,at.y),vec2(at.x,idx),vertical);
 return textureLoad(rgb_input,vec2<i32>(xy),0);
}
fn wide_scaled(at:vec2<u32>,vertical:bool)->mat3x2<f32>{
 let table=params[select(32u,33u,vertical)];let row=table+8u+4u*select(at.x,at.y,vertical);let start=table+tables[row];var sum=mat3x2<f32>();
 let antiring=bitcast<f32>(tables[table+6u]);
 let ia=tables[row+2u];let ib=tables[row+3u];
 var raw_a=vec4<f32>(0.0);var raw_b=vec4<f32>(0.0);var have_a=false;var have_b=false;
 for(var k=0u;k<tables[row+1u];k++) {
  let t=start+2u*k;let idx=tables[t];let raw_px=scale_sample(at,idx,vertical);
  if idx==ia {raw_a=raw_px;have_a=true;}
  if idx==ib {raw_b=raw_px;have_b=true;}
  let pixel=wide_unpack(raw_px);let weight=wide_weight(table,t);
  for(var c=0u;c<3u;c++){sum[c]=wide_add(sum[c],wide_mul(pixel[c],weight));}
 }
 if antiring==0.0{return sum;}
 if !have_a {raw_a=scale_sample(at,ia,vertical);}
 if !have_b {raw_b=scale_sample(at,ib,vertical);}
 let a=wide_unpack(raw_a);let b=wide_unpack(raw_b);
 for(var c=0u;c<3u;c++){sum[c]=wide_antiring(sum[c],a[c],b[c],antiring);}
 return sum;
}
fn wide_matrix(samples:mat3x2<f32>)->mat3x2<f32>{
 let shift=f32(1u<<(params[68u]-8u));let full=params[67u]!=0u;let offset=wide(select(-16.0*shift,0.0,full));
 let y_factor=vec2(bitcast<f32>(params[73u]),bitcast<f32>(params[74u]));
 let uv_factor=vec2(bitcast<f32>(params[75u]),bitcast<f32>(params[76u]));
 var rgb=mat3x2<f32>();
 if params[66u]==0u {for(var c=0u;c<3u;c++){rgb[c]=wide_mul(wide_add(samples[c],offset),y_factor);}return rgb;}
 let y=wide_mul(wide_add(samples[0u],offset),y_factor);
 let cb=wide_mul(wide_add(samples[1u],wide(-128.0*shift)),uv_factor);
 let cr=wide_mul(wide_add(samples[2u],wide(-128.0*shift)),uv_factor);
 if params[66u]==8u {
  let tmp=wide_add(y,-cb);
  rgb[0u]=wide_add(tmp,cr);
  rgb[1u]=wide_add(y,cb);
  rgb[2u]=wide_add(tmp,-cr);
  return rgb;
 }
 if params[66u]==10u {
  let kb=select(1.9404,1.5816,cb.x>0.0||(cb.x==0.0&&cb.y>0.0));
  let kr=select(1.7184,0.9936,cr.x>0.0||(cr.x==0.0&&cr.y>0.0));
  let b=wide_add(y,wide_mul(wide(kb),cb));
  let r=wide_add(y,wide_mul(wide(kr),cr));
  let g_lin=(bt2020_oetf_inv(y.x+y.y)-0.2627*bt2020_oetf_inv(r.x+r.y)-0.0593*bt2020_oetf_inv(b.x+b.y))/0.6780;
  rgb[0u]=r;
  rgb[1u]=wide(bt2020_oetf(g_lin));
  rgb[2u]=b;
  return rgb;
 }
 let red=vec2(bitcast<f32>(params[77u]),bitcast<f32>(params[78u]));let blue=vec2(bitcast<f32>(params[79u]),bitcast<f32>(params[80u]));
 let green_cb=vec2(bitcast<f32>(params[81u]),bitcast<f32>(params[82u]));let green_cr=vec2(bitcast<f32>(params[83u]),bitcast<f32>(params[84u]));
 rgb[0u]=wide_add(y,wide_mul(red,cr));rgb[2u]=wide_add(y,wide_mul(blue,cb));
 rgb[1u]=wide_add(wide_add(y,wide_mul(green_cb,cb)),wide_mul(green_cr,cr));
 return rgb;
}
fn wide_pq_lut(signal:vec2<f32>)->vec2<f32>{
 if !wide_less(wide(0.0),signal){return wide(0.0);}
 if signal.x>1.0||(signal.x==1.0&&signal.y>=0.0){return wide(10000.0);}
 let count=params[59u];let dark=signal.x<0.01;
 let scaled=wide_mul(signal,wide(f32(count*select(1u,100u,dark))));
 var index=min(u32(floor(scaled.x)),count-1u);
 if index>0u&&wide_less(scaled,wide(f32(index))){index--;}
 let t=wide_add(scaled,wide(-f32(index)));let base=params[58u]+8u*(index+select(0u,count,dark));
 // Curvature is at most a tiny fraction of the first derivative over1/8192.
 // Error stays below1e-10*max(1,nits); keep the intercept/slope as pairs.
 let tail=bitcast<f32>(tables[base+3u])+t.x*(bitcast<f32>(tables[base+4u])+t.x*bitcast<f32>(tables[base+6u]));
 return wide_add(vec2(bitcast<f32>(tables[base]),bitcast<f32>(tables[base+1u])),wide_mul(t,vec2(bitcast<f32>(tables[base+2u]),tail)));
}
// Final tone values have no later signed filtering/gamut cancellation. Their
// scalar PQ lookup may round once to FP32; source conversion keeps both limbs.
fn tone_pq_decode(v:f32)->f32 {
 let signal=clamp(v,0.0,1.0);let dark=signal<0.01;
 let count=params[59u];let scaled=signal*f32(count*select(1u,100u,dark));
 let index=min(u32(floor(scaled)),count-1u);let t=scaled-f32(index);let base=params[58u]+8u*(index+select(0u,count,dark));
 return bitcast<f32>(tables[base])+t*(bitcast<f32>(tables[base+2u])+t*(bitcast<f32>(tables[base+4u])+t*bitcast<f32>(tables[base+6u])));
}
fn wide_power(value:vec2<f32>,power:vec2<f32>)->vec2<f32>{
 if value.x<=0.0{return wide(0.0);}
 // Source gamma is immutable per pipeline. Signed sYCC/superwhite outside
 // the table domain keeps the analytic path and its existing behavior.
 if params[61u]!=0u&&!wide_less(wide(1.0),value){
  let count=params[61u];let scaled=wide_mul(value,wide(f32(count)));
  var index=min(u32(floor(scaled.x)),count-1u);
  if index>0u&&wide_less(scaled,wide(f32(index))){index--;}
  let t=wide_add(scaled,wide(-f32(index)));let base=params[60u]+8u*index;
  let tail=bitcast<f32>(tables[base+3u])+t.x*(bitcast<f32>(tables[base+4u])+t.x*bitcast<f32>(tables[base+6u]));
  return wide_add(vec2(bitcast<f32>(tables[base]),bitcast<f32>(tables[base+1u])),wide_mul(t,vec2(bitcast<f32>(tables[base+2u]),tail)));
 }
 return wide_exp(wide_mul(wide_log(value),power));
}
fn wide_transfer(value:vec2<f32>)->vec2<f32>{
 let code=params[130u];var v=wide_min(wide_max(value,wide(0.0)),wide(1.0));
 // Power curves and linear keep super-whites (libplacebo clamps only at 0).
 if code==1u||code==4u||code==5u||code==6u||code==7u||code==8u||code==14u||code==15u {v=wide_max(value,wide(0.0));}
 var result=v;
 switch code {
  // BT.1886 with zero black, as the CPU reference.
  case 1u,6u,7u,14u,15u:{result=wide_power(v,vec2<f32>(2.4000000953674316,-9.5367431729442842e-08));}
  case 4u:{result=wide_power(v,vec2<f32>(2.2000000476837158,-4.7683715642676816e-08));}
  case 5u:{result=wide_power(v,vec2<f32>(2.7999999523162842,4.7683715642676816e-08));}
  case 13u:{
   if params[131u]!=0u {v=value;}
   var negative=false;if wide_less(v,wide(0.0)){v=-v;negative=true;}
   if !wide_less(vec2<f32>(0.039293371140956879,-4.6410934123608527e-10),v){result=wide_div(v,vec2<f32>(12.920000076293945,-7.6293945383554274e-08));}
   else{result=wide_power(wide_div(wide_add(v,wide_add(vec2<f32>(1.0550106763839722,4.2563614410795481e-08),wide(-1.0))),vec2<f32>(1.0550106763839722,4.2563614410795481e-08)),vec2<f32>(2.4000000953674316,-9.5367431729442842e-08));}
   if negative{result=-result;}
  }
  default:{}
 }
 return wide_mul(result,vec2(bitcast<f32>(params[132u]),bitcast<f32>(params[166u])));
}
fn wide_color_decode(rgb:mat3x2<f32>)->mat3x2<f32>{
 var linear=mat3x2<f32>();
 if params[130u]==16u {
  // Super-whites extend the curve (rpv_image::color::pq_decode_signal).
  for(var c=0u;c<3u;c++){
   if rgb[c].x>1.0 {linear[c]=wide_pq_signal(rgb[c]);}else{linear[c]=wide_pq_lut(rgb[c]);}
  }
 }else if params[130u]==18u {
  for(var c=0u;c<3u;c++){
   let v=wide_max(rgb[c],wide(0.0));
   if !wide_less(wide(0.5),v){linear[c]=wide_div(wide_mul(v,v),wide(3.0));}
   else{linear[c]=wide_div(wide_add(wide_exp(wide_div(wide_add(v,-vec2<f32>(0.55991071462631226,1.537368776727277e-08)),vec2<f32>(0.1788327693939209,6.0607910357113326e-10))),vec2<f32>(0.28466892242431641,-2.424316414284533e-09)),wide(12.0));}
  }
  var y=wide(0.0);
  for(var c=0u;c<3u;c++){let weight=vec2(bitcast<f32>(params[143u+c]),bitcast<f32>(params[161u+c]));y=wide_add(y,wide_mul(linear[c],weight));}
  if y.x<=0.0{return mat3x2<f32>();}
  let gamma=vec2(bitcast<f32>(params[164u]),bitcast<f32>(params[165u]));
  let factor=wide_mul(vec2(bitcast<f32>(params[133u]),bitcast<f32>(params[167u])),wide_exp(wide_mul(wide_log(y),gamma)));
  for(var c=0u;c<3u;c++){linear[c]=wide_mul(linear[c],factor);}
 }else{
  for(var c=0u;c<3u;c++){linear[c]=wide_transfer(rgb[c]);}
 }
 if params[319u]!=0u {return linear;}
 var converted=mat3x2<f32>();
 for(var row=0u;row<3u;row++){
  for(var c=0u;c<3u;c++){let at=3u*row+c;let coefficient=vec2(bitcast<f32>(params[134u+at]),bitcast<f32>(params[152u+at]));converted[row]=wide_add(converted[row],wide_mul(linear[c],coefficient));}
 }
 return converted;
}
// Polar kernel: knots over squared radius in the tables buffer,
// linearly interpolated exactly as rpv_image::filter::Polar::weight.
// Antiringing clamps around the positive-lobe mean, widened by each nearby
// tap's deviation times rpv_image::filter::antiring_fade (word 234 = the
// fade's outer radius ANTIRING_RADIUS, 235 = its inner ANTIRING_FULL).
struct PolarTable {r2:f32,n:u32,base:u32}
fn polar_table()->PolarTable {return PolarTable(bitcast<f32>(params[34u]),params[63u],params[62u]);}
fn polar_weight(k:PolarTable,s:f32)->f32 {
 if s>=k.r2 {return 0.0;}
 let u=max(s,0.0)*f32(k.n)/k.r2;let i=min(u32(u),k.n-1u);let t=u-f32(i);
 let a=bitcast<f32>(tables[k.base+i]);let b=bitcast<f32>(tables[k.base+i+1u]);
 return a+t*(b-a);
}
fn polar_weight_pre(k:PolarTable,k_scale:f32,s:f32)->f32 {
 if s>=k.r2 {return 0.0;}
 let u=max(s,0.0)*k_scale;let i=min(u32(u),k.n-1u);let t=u-f32(i);
 let a=bitcast<f32>(tables[k.base+i]);let b=bitcast<f32>(tables[k.base+i+1u]);
 return a+t*(b-a);
}
fn antiring_fade(s:f32)->f32 {
 let outer=bitcast<f32>(params[234u]);let inner=bitcast<f32>(params[235u]);
 let t=clamp((outer-sqrt(max(s,0.0)))/(outer-inner),0.0,1.0);
 return t*t*(3.0-2.0*t);
}
fn antiring_fade_pre(s:f32,outer:f32,span:f32)->f32 {
 let t=clamp((outer-sqrt(max(s,0.0)))/span,0.0,1.0);
 return t*t*(3.0-2.0*t);
}
// Floor of the exact rational center (out+.5)*source/target-.5, moved by the camera lock's
// `shift` (input pixels), and its fraction.
fn polar_axis(o:u32,source:u32,goal:u32,shift:f32)->vec2<f32> {
 let num=i32((2u*o+1u)*source)-i32(goal);let den=i32(2u*goal);
 var base=num/den;if num<0&&base*den!=num {base-=1;}
 let f=f32(num-base*den)/f32(den)+shift;let whole=floor(f);
 return vec2(f32(base)+whole,f-whole);
}
fn lock_shift()->vec2<f32> {return vec2(bitcast<f32>(params[306u]),bitcast<f32>(params[307u]));}
const POLAR_WG:u32=8u;
const POLAR_TILE_SIDE:u32=16u;
// Upscaling on both axes keeps an 8x8 output group within 16x16 input samples
// (taps -3..+4 around bases that advance at most 7, shifted alike). Edge-clamped once here.
var<workgroup> polar_tile:array<vec4<f32>,256>;
fn polar_rgb_origin(gid:vec2<u32>)->vec2<i32> {
 let m=lock_shift();let x=polar_axis((gid.x/POLAR_WG)*POLAR_WG,params[4u],params[6u],m.x);let y=polar_axis((gid.y/POLAR_WG)*POLAR_WG,params[5u],params[7u],m.y);
 return vec2(i32(x.x)-3,i32(y.x)-3);
}
// FP32 pq_encode loses ~5e-6 of the signal to its 78.8th power; decoding
// amplifies that twentyfold, and LMS->RGB amplifies cone differences again.
// One Newton step against the accurate two-limb PQ table restores it.
fn pq_encode_fine(n:f32)->f32 {
 let v=pq_encode(n);
 if !(n>0.0)||!(v>0.0)||v>=1.0 {return v;}
 let d=wide_pq_lut(wide(v));
 let q=pow(v,32.0/2523.0);
 let dlog=(16384.0/2610.0)*(1.0/(q-3424.0/4096.0)+(2392.0/128.0)/(2413.0/128.0-(2392.0/128.0)*q))*q/((2523.0/32.0)*v);
 let slope=d.x*dlog;
 if !(slope>0.0) {return v;}
 return v+((n-d.x)-d.y)/slope;
}
// Two-limb PQ EOTF past signal 1 (capped at 1.9, below the pole) for the
// source decode, whose gamut matrix can cancel super-white channels down to
// a few nits. One call site (convert-16 only): keep it out of scaling/tone.
fn wide_pq_signal(signal:vec2<f32>)->vec2<f32>{
 let s=select(signal,wide(1.9),signal.x>1.9);
 let power=wide_exp(wide_mul(wide_log(s),vec2(0.012683313339948654,1.7570731154770147e-10)));
 let ratio=wide_div(wide_add(power,wide(-3424.0/4096.0)),wide_add(wide(2413.0/128.0),-wide_mul(wide(2392.0/128.0),power)));
 return wide_mul(wide(10000.0),wide_exp(wide_mul(wide_log(ratio),vec2(6.277394771575928,-1.355606018549338e-7))));
}
// PQ past signal 1 / 10000 nits (rpv_image::color::pq_*_signal) in FP32,
// kept accurate by carrying p-1 (expm1/log1p series) instead of p: the
// curve's c2-c3*p cancels near the pole. No two-limb exp/log here: inlined
// at every scaling and tone call site, those loops multiplied shader
// compile time (first frame past the 20 s capture window).
fn pq_signal_nits(signal:f32)->f32 {
 let x=log(min(signal,1.9))*(32.0/2523.0);
 let pm1=x*(1.0+x*(0.5+x*(1.0/6.0)));
 return 10000.0*pow((0.1640625+pm1)/(0.1640625-18.6875*pm1),16384.0/2610.0);
}
fn pq_nits_signal(nits:f32)->f32 {
 let x=log(nits/10000.0)*(2610.0/16384.0);
 let pm1=select(x*(1.0+x*(0.5+x*(1.0/6.0+x*(1.0/24.0)))),exp(x)-1.0,x>0.1);
 let r=0.1640625*pm1/(19.6875+18.6875*pm1);
 return exp((2523.0/32.0)*r*(1.0-r*(0.5-r*(1.0/3.0-r*0.25))));
}
// PQ without the 10000-nit ceiling (rpv_image::color::pq_*_signal):
// super-white channels keep their share of the hue through scaling and IPT.
fn pq_encode_wide(n:f32)->f32 {
 if n<=10000.0 {return pq_encode_fine(n);}
 return pq_nits_signal(n);
}
fn pq_decode_wide(s:f32)->f32 {
 // The two-limb table, not pq_decode's exp/log loops (compile time).
 if s<=1.0 {return wide_pq_lut(wide(s)).x;}
 return pq_signal_nits(s);
}
// Light domain of the polar RGB pass (rpv_image::filter::Domain): 0 linear,
// 1 sigmoid of linear/white clamped to [0,1], 2 sign-preserving PQ,
// 3 sign-preserving gamma 1/2.4 of linear/white (unclamped). Non-linear
// domains encode the source primaries (words 241.. = inverse gamut matrix),
// as mpv scales R'G'B' before converting: target-gamut negatives of a wide
// source would otherwise bend through the signed curve.
fn domain_forward(rgb:vec3<f32>)->vec3<f32> {
 if params[232u]==0u {return rgb;}
 let v=ipt_matrix(241u)*rgb;
 if params[232u]==1u {
  let x=clamp(v/bitcast<f32>(params[233u]),vec3(0.0),vec3(1.0));
  return vec3(0.75)-log(vec3(1.0)/(x*0.8279062958355761+vec3(0.007577241267860811))-vec3(1.0))/6.5;
 }
 if params[232u]==2u&&(params[130u]==16u||params[130u]==18u) {return sign(v)*vec3(pq_encode_wide(abs(v.x)),pq_encode_wide(abs(v.y)),pq_encode_wide(abs(v.z)));}
 if params[232u]==3u {return sign(v)*pow(abs(v)/bitcast<f32>(params[233u]),vec3(1.0/2.4));}
 return v;
}
fn domain_decode(v:vec3<f32>)->vec3<f32> {
 if params[232u]==1u {
  let y=clamp(v,vec3(0.0),vec3(1.0));
  return bitcast<f32>(params[233u])*(vec3(1.0)/(vec3(1.0)+exp(6.5*(vec3(0.75)-y)))-vec3(0.007577241267860811))/0.8279062958355761;
 }
 if params[232u]==2u {return sign(v)*vec3(pq_decode_wide(abs(v.x)),pq_decode_wide(abs(v.y)),pq_decode_wide(abs(v.z)));}
 return sign(v)*bitcast<f32>(params[233u])*pow(abs(v),vec3(2.4));
}
// Back to target primaries through the gamut matrix (words 134.., high limbs).
fn domain_inverse(v:vec3<f32>)->vec3<f32> {
 if params[232u]==0u {return v;}
 return ipt_matrix(134u)*domain_decode(v);
}
fn polar_source_store(sig:mat3x2<f32>)->vec4<f32> {
 if params[232u]==3u&&(params[130u]==1u||params[130u]==6u||params[130u]==7u||params[130u]==14u||params[130u]==15u)&&params[132u]==params[233u]&&params[166u]==0u {
  let s=vec3<f32>(sig[0u].x+sig[0u].y,sig[1u].x+sig[1u].y,sig[2u].x+sig[2u].y);
  return vec4<f32>(max(s,vec3<f32>(0.0)),1.0);
 }
 if params[232u]==2u&&params[130u]==16u {
  let s=vec3<f32>(sig[0u].x+sig[0u].y,sig[1u].x+sig[1u].y,sig[2u].x+sig[2u].y);
  return vec4<f32>(clamp(s,vec3<f32>(0.0),vec3<f32>(1.9)),1.0);
 }
 let rgb=wide_color_decode(sig);
 return vec4<f32>(domain_forward(vec3<f32>(rgb[0u].x,rgb[1u].x,rgb[2u].x)),1.0);
}
fn aperture_luma(rgb: vec3<f32>) -> f32 {
 let matrix=params[66u];
 var rb=vec2(0.299,0.114);
 switch matrix {
  case 1u:{rb=vec2(0.2126,0.0722);}
  case 4u:{rb=vec2(0.30,0.11);}
  case 7u:{rb=vec2(0.212,0.087);}
  case 8u:{rb=vec2(0.25,0.25);}
  case 9u,10u:{rb=vec2(0.2627,0.0593);}
  default:{}
 }
 return dot(rgb,vec3(rb.x,1.0-rb.x-rb.y,rb.y));
}

fn aperture_code(origin: vec2<i32>, p: vec2<i32>) -> f32 {
 return polar_tile[(p.y-origin.y)*i32(POLAR_TILE_SIDE)+p.x-origin.x].w;
}

fn aperture_orientation(origin: vec2<i32>, base: vec2<i32>, phase: vec2<f32>) -> vec3<f32> {
 let kernel = vec4(1.0-phase.x, 2.0-phase.x, 1.0+phase.x, phase.x);
 let vertical = vec4(1.0-phase.y, 2.0-phase.y, 1.0+phase.y, phase.y);
 var tensor = vec3(0.0);
 for (var j=0; j<4; j++) {
  for (var i=0; i<4; i++) {
   let at=base+vec2(i-1,j-1);
   let x=aperture_code(origin,at+vec2(1,0))-aperture_code(origin,at-vec2(1,0));
   let y=aperture_code(origin,at+vec2(0,1))-aperture_code(origin,at-vec2(0,1));
   tensor+=kernel[i]*vertical[j]*vec3(x*x,x*y,y*y);
  }
 }
 let q=vec2(tensor.x-tensor.z,2.0*tensor.y);
 let gap=length(q);
 let coherence=clamp((gap/(tensor.x+tensor.z+1.0/(219.0*219.0))-0.65)/0.35,0.0,1.0);
 let strength=clamp((sqrt(gap)*0.25*219.0-8.0)/12.0,0.0,1.0);
 let confidence=coherence*strength;
 if confidence==0.0 {return vec3(1.0,0.0,0.0);}
 let ux=q.x/gap;
 let c=sqrt(max(0.5*(1.0+ux),0.0));
 let s=sqrt(max(0.5*(1.0-ux),0.0));
 let normal=vec2(c,select(s,-s,q.y<0.0));
 // Native horizontal and vertical edges need no tangential correction.
 let tilt=abs(2.0*normal.x*normal.y);
 let axis=smoothstep(0.03,0.16,tilt);
 // Strong magnification makes an uncertain near-45-degree fit more visible.
 let scale=min(f32(params[6u])/f32(params[4u]),f32(params[7u])/f32(params[5u]));
 let taper=1.0-0.75*smoothstep(2.0,2.75,scale)*smoothstep(0.90,1.0,tilt);
 return vec3(normal,confidence*axis*taper);
}

// The longest radius is 2.3 source pixels, so offsets [-2, 3] cover every cell phase.
fn aperture_polar(origin: vec2<i32>, base: vec2<i32>, center:vec2<f32>,
                  reference: f32, normal: vec2<f32>, confidence: f32) -> f32 {
 let rn=1.0;
 let rt=1.0+0.15*confidence;
 let tangent=vec2(-normal.y,normal.x);
 let table=polar_table();
 var s=0.0;
 var ws=0.0;
 var pos=0.0;
 var wp=0.0;
 for (var j=-2; j<=3; j++) {
  let dy=f32(j)-center.y;
  for (var i=-2; i<=3; i++) {
   let offset=vec2(f32(i)-center.x,dy);
   let n=dot(offset,normal)/rn;
   let t=dot(offset,tangent)/rt;
   let w=polar_weight(table,n*n+t*t);
   if w==0.0 {continue;}
   let d=aperture_code(origin,base+vec2(i,j))-reference;
   s+=w*d; ws+=w;
   if w>0.0 {pos+=w*d; wp+=w;}
  }
 }
 let middle=reference+pos/wp;
 var lo=0.0;
 var hi=0.0;
 let cell=vec2<i32>(floor(center));
 for (var j=-1; j<=2; j++) {
  for (var i=-1; i<=2; i++) {
   let tap=cell+vec2(i,j);
   let d=vec2<f32>(tap)-center;
   let span=(aperture_code(origin,base+tap)-middle)*antiring_fade(dot(d,d));
   lo=min(lo,span); hi=max(hi,span);
  }
 }
 let raw=reference+s/ws;
 return mix(raw,clamp(raw,middle+lo,middle+hi),bitcast<f32>(params[13u]));
}

fn aperture_gain(origin: vec2<i32>, base: vec2<i32>, phase: vec2<f32>,
                    rgb: vec3<f32>, isotropic: f32) -> f32 {
 let minimum=min(rgb.x,min(rgb.y,rgb.z));
 let maximum=max(rgb.x,max(rgb.y,rgb.z));
 let middle=aperture_luma(rgb);
 // Discard inputs that need the existing signed/unclamped range.
 let fade=min(smoothstep(0.0,2.0/219.0,minimum),
              smoothstep(0.0,2.0/219.0,1.0-maximum));
 if fade==0.0 || middle<=0.0 {return 1.0;}
 var low=0.0;
 var high=0.0;
 for (var j=0; j<=1; j++) {
  let v=select(1.0-phase.y,phase.y,j==1);
  for (var i=0; i<=1; i++) {
   let u=select(1.0-phase.x,phase.x,i==1);
   let d=1.0-u*v;
   // At a cell seam the leaving and entering corners have exactly zero capacity.
   let effect=(aperture_code(origin,base+vec2(i,j))-middle)*(1.0-d*d*d);
   low=min(low,effect);
   high=max(high,effect);
  }
 }
 // A zero local envelope permits no change, independent of the fitted direction.
 if low==0.0 && high==0.0 {return 1.0;}
 let orientation=aperture_orientation(origin,base,phase);
 if orientation.z==0.0 {return 1.0;}
 let reference=aperture_code(origin,base);
 let proposal=aperture_polar(origin,base,phase,reference,
                              orientation.xy,orientation.z)-isotropic;
 let delta=clamp(fade*proposal,low,high);
 if delta==0.0 {return 1.0;}
 return clamp(1.0+delta/middle,0.0,1.0/maximum);
}

fn aperture_enabled() -> bool {
 // params[277] is the target transfer from the color-encode plan.
 let transfer_out=params[277u];
 // The correction must precede only an identity tone curve plus clipping.
 let tone_is_clamp=params[50u]==0u && params[236u]==0u && params[196u]==0u && params[195u]==params[197u];
 return params[232u]==3u && params[66u]!=0u && transfer_out!=16u && transfer_out!=18u &&
        tone_is_clamp;
}

// Every invocation reaches the barrier; only polar groups load.
fn polar_preload_rgb(gid:vec2<u32>,local:u32) {
 if params[16u]!=0u {
  let origin=polar_rgb_origin(gid);
  let enabled=aperture_enabled();
  for(var i=local;i<POLAR_TILE_SIDE*POLAR_TILE_SIDE;i+=POLAR_WG*POLAR_WG) {
   let at=vec2<i32>(clamp(origin.x+i32(i%POLAR_TILE_SIDE),0,i32(params[4u])-1),clamp(origin.y+i32(i/POLAR_TILE_SIDE),0,i32(params[5u])-1));
   let rgb=textureLoad(rgb_input,at,0).rgb;
   polar_tile[i]=vec4(rgb,select(0.0,aperture_luma(rgb),enabled));
  }
 }
 workgroupBarrier();
}
fn polar_rgb_tap(origin:vec2<i32>,x:i32,y:i32)->vec4<f32> {return polar_tile[(y-origin.y)*i32(POLAR_TILE_SIDE)+(x-origin.x)];}
fn polar_rgb_at(origin:vec2<i32>,x:i32,y:i32)->vec3<f32> {return polar_rgb_tap(origin,x,y).rgb;}
fn polar_rgb(gid:vec2<u32>)->vec3<f32> {
 let k=polar_table();let k_scale=f32(k.n)/k.r2;let origin=polar_rgb_origin(gid);
 let m=lock_shift();let cx=polar_axis(gid.x,params[4u],params[6u],m.x);let cy=polar_axis(gid.y,params[5u],params[7u],m.y);
 let bx=i32(cx.x);let by=i32(cy.x);let reference=polar_rgb_at(origin,bx,by);
 var sum=vec3<f32>(0.0);var total=0.0;var lobe_sum=vec3<f32>(0.0);var lobe_total=0.0;
 for(var j=0;j<8;j++) {
  let dy=f32(j-3)-cy.y;let dy2=dy*dy;if dy2>=k.r2 {continue;}
  let rx=sqrt(k.r2-dy2);
  let i0=max(0,i32(floor(cx.y-rx))+3);
  let i1=min(7,i32(ceil(cx.y+rx))+3);
  for(var i=i0;i<=i1;i++) {
   let dx=f32(i-3)-cx.y;let s=dx*dx+dy2;let w=polar_weight_pre(k,k_scale,s);
   if w!=0.0 {
    let v=polar_rgb_at(origin,bx+i-3,by+j-3);
    if w>0.0 {lobe_sum+=w*(v-reference);lobe_total+=w;}
    sum+=w*(v-reference);total+=w;
   }
  }
 }
 let result=reference+sum/total;
 // Only offsets -1..=2 lie within the fade's outer radius (< 2).
 let mean=reference+lobe_sum/lobe_total;var below=vec3<f32>(0.0);var above=vec3<f32>(0.0);
 let enabled=aperture_enabled();
 let y_mean=select(0.0,aperture_luma(mean),enabled);
 let outer=bitcast<f32>(params[234u]);let fade_span=outer-bitcast<f32>(params[235u]);
 var luma_below=0.0; var luma_above=0.0;
 for(var j=2;j<6;j++) {
  let dy=f32(j-3)-cy.y;
  for(var i=2;i<6;i++) {
   let dx=f32(i-3)-cx.y;let fade=antiring_fade_pre(dx*dx+dy*dy,outer,fade_span);
   let tap=polar_rgb_tap(origin,bx+i-3,by+j-3);
   let d=tap.rgb-mean;
   below=max(below,-d*fade);above=max(above,d*fade);
   if enabled {
    let y=(tap.w-y_mean)*fade;
    luma_below=max(luma_below,-y); luma_above=max(luma_above,y);
   }
  }
 }
 let amount=bitcast<f32>(params[13u]);
 let rgb=mix(result,clamp(result,mean-below,mean+above),amount);
 if !enabled {return domain_inverse(rgb);}
 let raw=aperture_luma(result);
 let middle=mix(raw,clamp(raw,y_mean-luma_below,y_mean+luma_above),amount);
 let gain=aperture_gain(origin,vec2(bx,by),vec2(cx.y,cy.y),rgb,middle);
 let original=domain_inverse(rgb);
 if gain==1.0 {return original;}
 // Gamut conversion can clip a channel even when every source channel was in range.
 let white=bitcast<f32>(params[197u]);
 let low=min(original.x,min(original.y,original.z));
 let high=max(original.x,max(original.y,original.z));
 if low<=0.0 || high>=white {return original;}
 // A shared encoded gain becomes a shared linear gain after gamma and the matrix.
 let linear_gain=pow(gain,2.4);
 let room=white-high;
 let inside=min(smoothstep(0.0,white*0.0078125,low),
                smoothstep(0.0,white*0.0078125,room));
 // Fade the shared change, then fit its positive part into target headroom.
 let change=min(inside*(linear_gain-1.0),room/high);
 return original*(1.0+change);
}
// Eight luma columns move the chroma base by at most four samples. The polar
// footprint adds eight columns, so load twelve and keep the 16-sample stride.
fn polar_uv_origin(gid:vec2<u32>)->vec2<i32> {
 let x=(gid.x/8u)*8u+params[2u];let y=(gid.y/8u)*8u+params[3u];
 return vec2(i32(floor((f32(x)-bitcast<f32>(params[18u]))*0.5))-3,i32(floor((f32(y)-bitcast<f32>(params[19u]))*0.5))-3);
}
fn guided_tiled()->bool {return false;}
fn polar_preload_uv(gid:vec2<u32>,local:u32) {
 let origin=polar_uv_origin(gid);let w=i32((params[0u]+1u)/2u);let h=i32((params[1u]+1u)/2u);
 for(var i=local;i<192u;i+=64u) {
  let tx=i%12u;let ty=i/12u;
  let x=u32(clamp(origin.x+i32(tx),0,w-1));let y=u32(clamp(origin.y+i32(ty),0,h-1));
  tile_u[ty*16u+tx]=sample_code_uv(x,y);
 }
}
fn guided_preload_uv(gid:vec2<u32>,local:u32) {
 if params[9u]!=3u {
  let origin=polar_uv_origin(gid);let w=i32((params[0u]+1u)/2u);let h=i32((params[1u]+1u)/2u);
  let offset=vec2(bitcast<f32>(params[18u]),bitcast<f32>(params[19u]));
  for(var i=local;i<192u;i+=64u) {
   let tx=i%12u;let ty=i/12u;
   let x=u32(clamp(origin.x+i32(tx),0,w-1));let y=u32(clamp(origin.y+i32(ty),0,h-1));
   tile_u[ty*16u+tx]=sample_code_uv(x,y);
  }
  for(var i=local;i<96u;i+=64u) {
   let tx=2u+i%8u;let ty=2u+i/8u;
   let x=u32(clamp(origin.x+i32(tx),0,w-1));let y=u32(clamp(origin.y+i32(ty),0,h-1));
   tile_v[ty*16u+tx]=vec2(cfl_reduce_luma(vec2(x,y),offset),0.0);
  }
 }
 workgroupBarrier();
}
fn guided_uv_at(tap:vec2<i32>)->vec2<f32> {
 let maximum=vec2<i32>(i32((params[0u]+1u)/2u)-1,i32((params[1u]+1u)/2u)-1);
 let xy=vec2<u32>(clamp(tap,vec2(0),maximum));
 return sample_code_uv(xy.x,xy.y);
}
fn polar_uv_at(origin:vec2<i32>,x:i32,y:i32)->vec2<f32> {
 if !guided_tiled() && params[837u]!=0u {return guided_uv_at(vec2(x,y));}
 return tile_u[(y-origin.y)*16+(x-origin.x)];
}
fn chroma_tap_uv(origin:vec2<i32>,tap:vec2<i32>)->vec2<f32> {
 if guided_tiled() {return tile_u[(tap.y-origin.y)*16+(tap.x-origin.x)];}
 return guided_uv_at(tap);
}
fn chroma_tap_guide(origin:vec2<i32>,tap:vec2<i32>,xy:vec2<u32>,offset:vec2<f32>)->f32 {
 if guided_tiled() {return tile_v[(tap.y-origin.y)*16+(tap.x-origin.x)].x;}
 return cfl_reduce_luma(xy,offset);
}
fn polar_uv(gid:vec2<u32>,pos:vec2<u32>)->vec2<f32> {
 let k=polar_table();let origin=polar_uv_origin(gid);
 let cx=(f32(pos.x)-bitcast<f32>(params[18u]))*0.5;let cy=(f32(pos.y)-bitcast<f32>(params[19u]))*0.5;
 let fx=floor(cx);let fy=floor(cy);let tx=cx-fx;let ty=cy-fy;let bx=i32(fx);let by=i32(fy);
 let reference=polar_uv_at(origin,bx,by);
 var sum=vec2<f32>(0.0);var total=0.0;var lobe_sum=vec2<f32>(0.0);var lobe_total=0.0;
 for(var j=0;j<8;j++) {
  let dy=f32(j-3)-ty;let dy2=dy*dy;if dy2>=k.r2 {continue;}
  let rx=sqrt(k.r2-dy2);
  let i0=max(0,i32(floor(tx-rx))+3);
  let i1=min(7,i32(ceil(tx+rx))+3);
  for(var i=i0;i<=i1;i++) {
   let dx=f32(i-3)-tx;let s=dx*dx+dy2;let w=polar_weight(k,s);
   if w!=0.0 {
    let v=polar_uv_at(origin,bx+i-3,by+j-3);
    if w>0.0 {lobe_sum+=w*(v-reference);lobe_total+=w;}
    sum+=w*(v-reference);total+=w;
   }
  }
 }
 let result=reference+sum/total;
 let mean=reference+lobe_sum/lobe_total;var below=vec2<f32>(0.0);var above=vec2<f32>(0.0);
 for(var j=2;j<6;j++) {
  let dy=f32(j-3)-ty;
  for(var i=2;i<6;i++) {
   let dx=f32(i-3)-tx;let fade=antiring_fade(dx*dx+dy*dy);
   let d=polar_uv_at(origin,bx+i-3,by+j-3)-mean;
   below=max(below,-d*fade);above=max(above,d*fade);
  }
 }
 return mix(result,clamp(result,mean-below,mean+above),bitcast<f32>(params[13u]));
}
// Keep the guide independent of the neural correction when using the original chroma.
fn chroma_guide_code(pos:vec2<u32>)->f32 {
 if anime_source_detail() {return source_code(0u,pos.x,pos.y);}
 return sample_code(0u,pos.x,pos.y);
}
// Separable 2:1 tent reduction of luma to chroma site `c` (matches recon.rs `reduce_luma`).
fn cfl_reduce_luma(c:vec2<u32>,offset:vec2<f32>)->f32 {
 let sx=2.0*f32(c.x)+offset.x;let sy=2.0*f32(c.y)+offset.y;
 let fx=i32(floor(sx-2.0))+1;let fy=i32(floor(sy-2.0))+1;
 let w=i32(params[0u])-1;let h=i32(params[1u])-1;
 var wx=vec4<f32>(0.0);var wy=vec4<f32>(0.0);
 var tx=0.0;var ty=0.0;
 for(var i=0;i<4;i++) {
  let vx=max(0.0,1.0-abs(f32(fx+i)-sx)*0.5);wx[i]=vx;tx+=vx;
  let vy=max(0.0,1.0-abs(f32(fy+i)-sy)*0.5);wy[i]=vy;ty+=vy;
 }
 wx/=tx;wy/=ty;
 var sum=0.0;
 for(var j=0;j<4;j++) {
  if wy[j]==0.0 {continue;}
  let py=u32(clamp(fy+j,0,h));
  var row=0.0;
  for(var i=0;i<4;i++) {
   if wx[i]==0.0 {continue;}
   row+=wx[i]*chroma_guide_code(vec2(u32(clamp(fx+i,0,w)),py));
  }
  sum+=wy[j]*row;
 }
 return sum;
}
// Chroma-from-luma (CfL) reconstruction (matches recon.rs `chroma_cfl`): 16-tap local weighted
// linear regression of chroma on 2:1 reduced luma, mixed into antiringed polar by r^2 and clamped
// to the 4x4 support [low, high] (zero overshoot).
fn guided_weights_1d(f:f32)->vec4<f32> {
 if f==0.0 {return vec4<f32>(0.6065306663513184,1.0,0.6065306663513184,0.1353352814912796);}
 if f==0.25 {return vec4<f32>(0.45783334970474243,0.9692332148551941,0.7548395991325378,0.21626517176628113);}
 if f==0.5 {return vec4<f32>(0.32465246319770813,0.8824968934059143,0.8824968934059143,0.32465246319770813);}
 if f==0.75 {return vec4<f32>(0.21626517176628113,0.7548395991325378,0.9692332148551941,0.45783334970474243);}
 let d=vec4<f32>(-1.0-f,-f,1.0-f,2.0-f);
 return exp(-0.5*d*d);
}
fn chroma_guided(gid:vec2<u32>,pos:vec2<u32>)->vec2<f32> {
 let offset=vec2(bitcast<f32>(params[18u]),bitcast<f32>(params[19u]));
 let center=(vec2<f32>(pos)-offset)*0.5;let base=vec2<i32>(floor(center));
 let wx=guided_weights_1d(center.x-f32(base.x));
 let wy=guided_weights_1d(center.y-f32(base.y));
 let origin=polar_uv_origin(gid);
 let maximum=vec2<i32>(i32((params[0u]+1u)/2u)-1,i32((params[1u]+1u)/2u)-1);
 let ref_uv=chroma_tap_uv(origin,base);
 let ref_l=chroma_tap_guide(origin,base,vec2<u32>(clamp(base,vec2(0),maximum)),offset);
 var total=0.0;var sl=0.0;var sc=vec2(0.0);var sll=0.0;var scc=vec2(0.0);var slc=vec2(0.0);
 var low=vec2(f32((1u<<params[8u])-1u));var high=vec2(0.0);
 for(var j=-1;j<=2;j++) {
  let wj=wy[u32(j+1)];
  for(var i=-1;i<=2;i++) {
   let tap=base+vec2(i,j);
   let w=wx[u32(i+1)]*wj;
   let xy=vec2<u32>(clamp(tap,vec2(0),maximum));
   let uv=chroma_tap_uv(origin,tap);
   let l=chroma_tap_guide(origin,tap,xy,offset);
   low=min(low,uv);high=max(high,uv);
   let dl=l-ref_l;let dc=uv-ref_uv;
   total+=w;sl+=w*dl;sc+=w*dc;sll+=w*dl*dl;scc+=w*dc*dc;slc+=w*dl*dc;
  }
 }
 let scale=f32(1u<<(params[8u]-8u));
 let floor_v=scale*scale;
 let ml=sl/total;let mc=sc/total;
 let vl=max(sll/total-ml*ml,0.0)+floor_v;
 let vc=max(scc/total-mc*mc,vec2(0.0))+vec2(floor_v);
 let cov=slc/total-ml*mc;
 let alpha=cov/vl;
 let predicted=(ref_uv+mc)+alpha*(chroma_guide_code(pos)-(ref_l+ml));
 let r2=clamp(cov*cov/(vl*vc),vec2(0.0),vec2(1.0));
 let spatial=clamp(polar_uv(gid,pos),low,high);
 return clamp(spatial+r2*(predicted-spatial),low,high);
}
// IPT intensity tone mapping with libplacebo's chroma hull gain
// (rpv_image::tone::Curve::map_ipt). Words 214.. hold RGB<->LMS row-major.
fn ipt_word(i:u32)->f32 {return bitcast<f32>(params[i]);}
fn ipt_matrix(b:u32)->mat3x3<f32> {
 // Rows from the row-major words, as columns of the transpose (WGSL is
 // column-major); no local array, so no explicit-layout array type.
 return transpose(mat3x3<f32>(ipt_word(b),ipt_word(b+1u),ipt_word(b+2u),ipt_word(b+3u),ipt_word(b+4u),
  ipt_word(b+5u),ipt_word(b+6u),ipt_word(b+7u),ipt_word(b+8u)));
}
// Inverse of the Ebner-Fairchild LMS->IPT matrix, column-major.
const IPT_TO_LMS=mat3x3<f32>(0.9999999999999999,0.9999999999999999,1.0,0.09756893051461393,-0.11387648547314712,0.0326151099170664,0.20522643316459166,0.1332171583699981,-0.6768871830691793);
fn hull(x:f32)->f32 {return ((x-6.0)*x+9.0)*x;}
fn soft_gamut_compress(rgb:vec3<f32>,luma_w:vec3<f32>,black:f32,white:f32)->vec3<f32> {
 if !(all(rgb==rgb)&&all(abs(rgb)<vec3(3.4e38))&&white>black) {
  return clamp(select(vec3(black),rgb,rgb==rgb),vec3(black),vec3(white));
 }
 let knee=0.85;
 let width=0.15;
 let span=white-black;
 let c=(rgb-vec3(black))/span;
 let y=dot(c,luma_w);
 if y<=1e-6 {return vec3(black);}
 let d=c-vec3(y);
 let neg=max(-d,vec3(0.0));
 let r_lo=max(max(neg.x,neg.y),neg.z)/y;
 var c1=c;
 if r_lo>knee {
  let u=(r_lo-knee)/width;
  let scale=(knee+width*(u/(1.0+u)))/r_lo;
  c1=vec3(y)+d*scale;
 }
 c1=max(c1,vec3(0.0));
 let lo=min(min(c1.x,c1.y),c1.z);
 let hi=max(max(c1.x,c1.y),c1.z);
 let a=min(lo,1.0);
 let avail=1.0-a;
 if avail<=1e-6 {return vec3(white);}
 let r_hi=(hi-a)/avail;
 var out=c1;
 if r_hi>knee {
  let u=(r_hi-knee)/width;
  let scale=(knee+width*(u/(1.0+u)))/r_hi;
  out=vec3(a)+(c1-vec3(a))*scale;
 }
 return clamp(vec3(black)+clamp(out,vec3(0.0),vec3(1.0))*span,vec3(black),vec3(white));
}
fn tone_ipt(input:vec3<f32>)->vec3<f32> {
 let black=pf(4u);let white=pf(5u);
 let luma_w=vec3<f32>(bitcast<f32>(params[47u]),bitcast<f32>(params[48u]),bitcast<f32>(params[49u]));
 if black==0.0&&white==pf(3u) {
  if params[236u]!=0u {return soft_gamut_compress(input,luma_w,black,white);}
  return clamp(input,vec3(black),vec3(white));
 }
 let l=ipt_matrix(214u)*input;
 let lms=vec3(pq_encode_wide(l.x),pq_encode_wide(l.y),pq_encode_wide(l.z));
 let i0=dot(vec3(0.4,0.4,0.2),lms);let p=dot(vec3(4.455,-4.851,0.396),lms);let t=dot(vec3(0.8056,0.3572,-1.1628),lms);
 if !(i0>0.0) {return vec3(black);}
 var i1=0.0;
 if params[194u]==0u {
  let lo=pf(15u);let span=pf(16u);
  let pq_black=lo+pf(17u)*span;
  let pq_white=lo+pf(18u)*span;
  if i0<=lo {
   i1=pq_black;
  } else if i0>=lo+span {
   i1=pq_white;
  } else {
   let x=(i0-lo)/span;let knee=pf(19u);var y=x;
   if x>=knee&&knee<1.0 {y=hermite(knee,pf(18u),1.0-knee,0.0,(x-knee)/(1.0-knee));}
   i1=clamp(lo+(y+pf(17u)*pow(max(1.0-y,0.0),pf(20u)))*span,pq_black,pq_white);
  }
 } else {
  current=vec3(pq_decode(i0));i1=pq_encode_fine(tone_sample(0u));
 }
 if !(i1>0.0) {return vec3(black);}
 let k=min(i0/i1,hull(i1)/hull(i0));
 let q=IPT_TO_LMS*vec3(i1,p*k,t*k);
 let out=ipt_matrix(223u)*vec3(pq_decode_wide(q.x),pq_decode_wide(q.y),pq_decode_wide(q.z));
 if params[236u]!=0u {return soft_gamut_compress(out,luma_w,black,white);}
 return clamp(out,vec3(black),vec3(white));
}
fn endpoint(h0:f32,h1:f32,d0:f32,d1:f32)->f32 {return clamp(((2.0*h0+h1)*d0-h0*d1)/(h0+h1),0.0,3.0*d0);}
fn update_peak() {
 if peak_state[0u]!=0u&&peak_state[1u]==params[11u]&&peak_state[2u]==params[12u]&&params[51u]==0u {return;}
 if peak_state[0u]!=0u&&params[51u]==0u&&bitcast<f32>(params[52u])==0.0 {peak_state[1u]=params[11u];peak_state[2u]=params[12u];return;}
 var total=0u;var avg_sum=0.0;
 for(var i=0u;i<256u;i++){let c=atomicLoad(&histogram[i]);total+=c;avg_sum+=f32(c)*((f32(i)+0.5)/256.0);}
 let avg_pq=select(0.0,avg_sum/f32(total),total>0u);
 let rank=(total/1000u)*998u+((total%1000u)*998u+999u)/1000u;var count=0u;var chosen=255u;
 for(var i=0u;i<256u;i++){count+=atomicLoad(&histogram[i]);if count>=rank {chosen=i;break;}}
 let measured=clamp(bitcast<f32>(params[576u+chosen]),bitcast<f32>(params[238u]),10000.0);var source=measured;
 let previous=bitcast<f32>(peak_state[3u]);let previous_measured=bitcast<f32>(peak_state[4u]);
 let prev_avg_pq=bitcast<f32>(peak_state[5u]);
 if peak_state[0u]!=0u&&params[51u]==0u {
  let ratio=max(measured/previous_measured,previous_measured/measured);
  let avg_cut=bitcast<f32>(params[57u]);
  let avg_delta=abs(avg_pq-prev_avg_pq);
  let is_cut=(ratio>=bitcast<f32>(params[55u])&&avg_delta>=avg_cut)||avg_delta>=avg_cut*2.0;
  if !is_cut {let tau=select(bitcast<f32>(params[54u]),bitcast<f32>(params[53u]),measured>previous);source=measured+(previous-measured)*exp(-bitcast<f32>(params[52u])/tau);}
 }
 peak_state[0u]=1u;peak_state[1u]=params[11u];peak_state[2u]=params[12u];peak_state[3u]=bitcast<u32>(source);peak_state[4u]=bitcast<u32>(measured);peak_state[5u]=bitcast<u32>(avg_pq);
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
fn tone_is_clamp()->bool {
 return params[50u]==0u&&params[236u]==0u&&params[196u]==0u&&params[195u]==params[197u];
}
fn linear_store(rgb:mat3x2<f32>)->vec4<f32> {
 let v=vec3<f32>(rgb[0u].x,rgb[1u].x,rgb[2u].x);
 if tone_is_clamp() {
  return vec4<f32>(clamp(v,vec3(0.0),vec3(bitcast<f32>(params[197u]))),1.0);
 }
 if params[237u]!=0u {
  return vec4<f32>(clamp(select(vec3(0.0),v,v==v),vec3(-65504.0),vec3(65504.0)),1.0);
 }
 return wide_pack(rgb);
}
fn output_rgb(at:vec2<u32>)->vec3<f32> {
 let rgb=textureLoad(rgb_input,vec2<i32>(at),0).rgb;parameter_base=256u;
 return clamp(color_encode_rgb_precomputed(rgb,bitcast<f32>(params[313u]),bitcast<f32>(params[314u])),vec3<f32>(0.0),vec3<f32>(1.0));
}
fn steady_bilerp(is_b:bool,p:vec2<f32>,max_p:vec2<f32>)->vec3<f32> {
 let clamped=clamp(p,vec2<f32>(0.0),max_p);
 let base=floor(clamped);
 let f=clamped-base;
 let i0=vec2<i32>(base);
 let i1=min(i0+vec2<i32>(1,1),vec2<i32>(max_p));
 if is_b {
  let c00=textureLoad(plane_y,i0,0).rgb;
  let c10=textureLoad(plane_y,vec2<i32>(i1.x,i0.y),0).rgb;
  let c01=textureLoad(plane_y,vec2<i32>(i0.x,i1.y),0).rgb;
  let c11=textureLoad(plane_y,i1,0).rgb;
  return mix(mix(c00,c10,f.x),mix(c01,c11,f.x),f.y);
 }
 let c00=textureLoad(rgb_input,i0,0).rgb;
 let c10=textureLoad(rgb_input,vec2<i32>(i1.x,i0.y),0).rgb;
 let c01=textureLoad(rgb_input,vec2<i32>(i0.x,i1.y),0).rgb;
 let c11=textureLoad(rgb_input,i1,0).rgb;
 return mix(mix(c00,c10,f.x),mix(c01,c11,f.x),f.y);
}
fn steady_luma(c:vec3<f32>)->f32 {
 let peak=max(bitcast<f32>(params[279u]),1.0);
 return sqrt(max(dot(c,vec3<f32>(0.2126,0.7152,0.0722))/peak,0.0));
}
fn steady_mix_rgb(at:vec2<u32>)->vec3<f32> {
 let w_b=bitcast<f32>(params[292u]);
 let a0=textureLoad(rgb_input,vec2<i32>(at),0).rgb;
 let b0=textureLoad(plane_y,vec2<i32>(at),0).rgb;
 let unaligned=mix(a0,b0,w_b);
 if (params[295u]&1u)==0u {return unaligned;}
 let v_eff=vec2<f32>(bitcast<f32>(params[293u]),bitcast<f32>(params[294u]));
 let max_p=vec2<f32>(f32(max(dispatch.width,1u)-1u),f32(max(dispatch.height,1u)-1u));
 let p_a=vec2<f32>(at)-w_b*v_eff;
 let p_b=vec2<f32>(at)+(1.0-w_b)*v_eff;
 let in_a=all(p_a>=vec2<f32>(0.0))&&all(p_a<=max_p);
 let in_b=all(p_b>=vec2<f32>(0.0))&&all(p_b<=max_p);
 if !in_a&&in_b {return steady_bilerp(true,p_b,max_p);}
 if in_a&&!in_b {return steady_bilerp(false,p_a,max_p);}
 if !in_a&&!in_b {return unaligned;}
 let l_a0=steady_luma(a0);
 let l_b0=steady_luma(b0);
 let err_still=abs(l_a0-l_b0);
 if err_still<=0.01 {return unaligned;}
 let a_p=steady_bilerp(false,p_a,max_p);
 let b_p=steady_bilerp(true,p_b,max_p);
 let l_ap=steady_luma(a_p);
 let l_bp=steady_luma(b_p);
 let err_pan=abs(l_ap-l_bp);
 let max_local_diff=abs(l_ap-l_a0);
 // Guard stationary credits/HUD and disoccluded strokes (behind_stroke).
 let still_win=smoothstep(0.0,0.04,err_still-err_pan*0.75-0.01);
 let pan_ok=1.0-smoothstep(0.08,0.16,err_pan);
 let occl_ok=select(1.0,1.0-smoothstep(0.06,0.14,err_pan),max_local_diff>0.12);
 let k_pan=still_win*pan_ok*occl_ok;
 return mix(unaligned,mix(a_p,b_p,w_b),k_pan);
}
fn encode_linear_pixel(rgb:vec3<f32>,canvas_at:vec2<u32>)->vec4<f32> {
 parameter_base=256u;
 var out=clamp(color_encode_rgb_precomputed(rgb,bitcast<f32>(params[313u]),bitcast<f32>(params[314u])),vec3<f32>(0.0),vec3<f32>(1.0));
 let levels=f32((1u<<params[15u])-1u);
 var noise=0.0;
 if params[14u]!=0u {noise=noise_lsb(noise_hash(canvas_at.x,canvas_at.y,dispatch.dither_lo,dispatch.dither_hi));}
 out=clamp(floor(out*levels+noise+0.5),vec3<f32>(0.0),vec3<f32>(levels))/levels;
 return vec4<f32>(out,1.0);
}
fn convert_source_samples(gid_xy:vec2<u32>,at:vec2<u32>)->mat3x2<f32> {
 let pos=at+vec2<u32>(params[2u],params[3u]);var samples=mat3x2<f32>();
 if params[9u]==3u {samples=mat3x2(wide(sample_code(2u,pos.x,pos.y)),wide(sample_code(0u,pos.x,pos.y)),wide(sample_code(1u,pos.x,pos.y)));}
 else if params[837u]!=0u {let uv=chroma_guided(gid_xy,pos);samples=mat3x2(wide(sample_code(0u,pos.x,pos.y)),wide(uv.x),wide(uv.y));}
 else if params[17u]!=0u {let uv=polar_uv(gid_xy,pos);samples=mat3x2(wide(sample_code(0u,pos.x,pos.y)),wide(uv.x),wide(uv.y));}
 else{samples=mat3x2(wide(sample_code(0u,pos.x,pos.y)),wide_uv(1u,pos.x,pos.y),wide_uv(2u,pos.x,pos.y));}
 let grain_planes=select(3,1,anime_source_detail());
 if params[837u]!=0u&&(params[835u]&1u)!=0u&&bitcast<f32>(params[42u])>0.0 {
  // Luma only: synthetic chroma dither produces visible 2x2 color blotches.
  let original=samples[0].x+samples[0].y;
  samples[0]=wide_add(samples[0],wide(deferred_deband_grain(pos,original)));
 }
 if params[836u]!=0u {
  for(var plane=0;plane<grain_planes;plane++) {
   let original=samples[plane].x+samples[plane].y;
   samples[plane]=wide_add(samples[plane],wide(measured_grain(plane,pos,original)));
  }
 }
 return samples;
}
const MODE_FUSES_HIST:bool=true;
const HIST_WG:u32=64u;
fn hist_clear(local:u32) {
 for(var bin=local;bin<256u;bin+=HIST_WG){atomicStore(&local_histogram[bin],0u);}
 workgroupBarrier();
}
fn hist_accumulate(rgb:vec3<f32>) {
 let n=clamp(dot(rgb,vec3(bitcast<f32>(params[47u]),bitcast<f32>(params[48u]),bitcast<f32>(params[49u]))),0.0,10000.0);
 var low=0u;var high=255u;
 while low<high {let mid=(low+high)/2u;if n>=bitcast<f32>(params[320u+mid]){low=mid+1u;}else{high=mid;}}
 atomicAdd(&local_histogram[low],1u);
}
fn hist_flush(local:u32) {
 workgroupBarrier();
 for(var bin=local;bin<256u;bin+=HIST_WG){let n=atomicLoad(&local_histogram[bin]);if n>0u{atomicAdd(&histogram[bin],n);}}
}
@compute @workgroup_size(8,8)
fn main(@builtin(global_invocation_id) gid:vec3<u32>,@builtin(local_invocation_index) local:u32) {
 if dispatch.mode==7u {if all(gid==vec3(0u)){update_peak();}return;}
 if dispatch.mode==6u {
  hist_clear(local);
  if gid.x<dispatch.width&&gid.y<dispatch.height {
   hist_accumulate(textureLoad(rgb_input,vec2<i32>(gid.xy+vec2(params[45u],params[46u])),0).rgb);
  }
  hist_flush(local);return;
 }
 if dispatch.mode==0u {wide_preload_uv(gid.xy,local);}
 if dispatch.mode==22u {wide_preload_uv(gid.xy,local);}
 if dispatch.mode==1u {polar_preload_rgb(gid.xy,local);}
 if dispatch.mode==24u {polar_preload_rgb(gid.xy,local);}
 if dispatch.mode==1u {if params[16u]==0u {if scale_tiled() {scale_preload(gid.xy,local,false);}}}
 if dispatch.mode==2u {scale_preload(gid.xy,local,true);}
 if dispatch.mode==25u {scale_preload(gid.xy,local,true);}
 if dispatch.mode==8u {deband_preload(gid.xy,local);}
 if dispatch.mode==9u {clean_preload(gid.xy,local);}
 if dispatch.mode==10u {dering_preload(gid.xy,local);}
 let horizontal=params[4u]!=params[6u];let vertical=params[5u]!=params[7u];
 var fuse_hist=false;
 if MODE_FUSES_HIST {
  fuse_hist=params[50u]==2u&&((dispatch.mode==0u&&!horizontal&&!vertical)||(dispatch.mode==1u&&(!vertical||params[16u]!=0u))||dispatch.mode==2u);
  if fuse_hist {hist_clear(local);}
 }
 let at=gid.xy;
 if at.x<dispatch.width&&at.y<dispatch.height {
  if dispatch.mode==8u {restore_planes(at);return;}
  if dispatch.mode==9u {restore_planes(at);return;}
  if dispatch.mode==10u {restore_planes(at);return;}
  var destination_at=at;
  let origin=vec2<u32>(params[45u],params[46u]);
  if (dispatch.mode==0u&&!horizontal&&!vertical)||(dispatch.mode==1u&&(!vertical||params[16u]!=0u))||dispatch.mode==2u||dispatch.mode==3u||dispatch.mode==22u||dispatch.mode==24u||dispatch.mode==25u||dispatch.mode==26u {destination_at+=origin;}
  switch dispatch.mode {
   case 0u:{
    let samples=convert_source_samples(gid.xy,at);
    parameter_base=128u;let sig=wide_matrix(samples);
    if params[16u]!=0u {textureStore(destination,vec2<i32>(destination_at),polar_source_store(sig));}
    else {
     let rgb=wide_color_decode(sig);
     let out=select(wide_pack(rgb),linear_store(rgb),!horizontal&&!vertical);
     textureStore(destination,vec2<i32>(destination_at),out);
     if MODE_FUSES_HIST {if fuse_hist {hist_accumulate(out.rgb);}}
    }
   }
   case 22u:{
    let samples=convert_source_samples(gid.xy,at);
    parameter_base=128u;let sig=wide_matrix(samples);
    if params[315u]!=0u {
     let s=clamp(vec3<f32>(sig[0u].x,sig[1u].x,sig[2u].x),vec3<f32>(0.0),vec3<f32>(bitcast<f32>(params[318u])));
     var out=clamp(fma(s,vec3<f32>(bitcast<f32>(params[316u])),vec3<f32>(bitcast<f32>(params[317u]))),vec3<f32>(0.0),vec3<f32>(1.0));
     let levels=f32((1u<<params[15u])-1u);
     var noise=0.0;
     if params[14u]!=0u {noise=noise_lsb(noise_hash(destination_at.x,destination_at.y,dispatch.dither_lo,dispatch.dither_hi));}
     out=clamp(floor(out*levels+noise+0.5),vec3<f32>(0.0),vec3<f32>(levels))/levels;
     textureStore(destination,vec2<i32>(destination_at),vec4<f32>(out,1.0));
    } else {
     let rgb=wide_color_decode(sig);
     let clamped=clamp(vec3<f32>(rgb[0u].x,rgb[1u].x,rgb[2u].x),vec3(0.0),vec3(bitcast<f32>(params[197u])));
     textureStore(destination,vec2<i32>(destination_at),encode_linear_pixel(clamped,destination_at));
    }
   }
   case 1u:{
    var out=vec4<f32>(0.0);
    if params[16u]!=0u {
     let rgb=polar_rgb(at);
     let finite_rgb=select(rgb,clamp(select(vec3(0.0),rgb,rgb==rgb),vec3(-65504.0),vec3(65504.0)),params[237u]!=0u);
     out=select(vec4<f32>(finite_rgb,1.0),vec4<f32>(clamp(rgb,vec3(0.0),vec3(bitcast<f32>(params[197u]))),1.0),tone_is_clamp());
    } else {
     let rgb=wide_scaled(at,false);
     out=select(wide_pack(rgb),linear_store(rgb),!vertical);
    }
    textureStore(destination,vec2<i32>(destination_at),out);
    if MODE_FUSES_HIST {if fuse_hist {hist_accumulate(out.rgb);}}
   }
   case 24u:{
    let rgb=clamp(polar_rgb(at),vec3(0.0),vec3(bitcast<f32>(params[197u])));
    textureStore(destination,vec2<i32>(destination_at),encode_linear_pixel(rgb,destination_at));
   }
   case 2u:{
    let out=linear_store(wide_scaled(at,true));
    textureStore(destination,vec2<i32>(destination_at),out);
    if MODE_FUSES_HIST {if fuse_hist {hist_accumulate(out.rgb);}}
   }
   case 25u:{
    let rgb=wide_scaled(at,true);
    let clamped=clamp(vec3<f32>(rgb[0u].x,rgb[1u].x,rgb[2u].x),vec3(0.0),vec3(bitcast<f32>(params[197u])));
    textureStore(destination,vec2<i32>(destination_at),encode_linear_pixel(clamped,destination_at));
   }
   case 3u:{
    current=textureLoad(rgb_input,vec2<i32>(at+origin),0).rgb;parameter_base=192u;
    var result=vec3<f32>(0.0);
    if params[240u]!=0u {result=tone_ipt(current);}
    else{result=vec3<f32>(tone_sample(0u),tone_sample(1u),tone_sample(2u));}
    textureStore(destination,vec2<i32>(destination_at),vec4<f32>(result,1.0));
   }
   case 26u:{
    current=textureLoad(rgb_input,vec2<i32>(at+origin),0).rgb;parameter_base=192u;
    var result=vec3<f32>(0.0);
    if params[240u]!=0u {result=tone_ipt(current);}
    else{result=vec3<f32>(tone_sample(0u),tone_sample(1u),tone_sample(2u));}
    textureStore(destination,vec2<i32>(destination_at),encode_linear_pixel(result,destination_at));
   }
   case 4u:{
    var result=output_rgb(at);
    if dispatch.pad!=0u&&at.x<dispatch.pad-1u {
     let base_rgb=textureLoad(plane_y,vec2<i32>(at),0).rgb;parameter_base=256u;
     result=clamp(color_encode_rgb_precomputed(base_rgb,bitcast<f32>(params[313u]),bitcast<f32>(params[314u])),vec3<f32>(0.0),vec3<f32>(1.0));
    }
    let levels=f32((1u<<params[15u])-1u);var noise=0.0;if params[14u]!=0u{noise=noise_lsb(noise_hash(at.x,at.y,dispatch.dither_lo,dispatch.dither_hi));}
    result=clamp(floor(clamp(result,vec3(0.0),vec3(1.0))*levels+noise+0.5),vec3(0.0),vec3(levels))/levels;
    textureStore(destination,vec2<i32>(destination_at),vec4<f32>(result,1.0));
   }
   case 5u:{
    let overlay=vec3<f32>(bitcast<f32>(params[35u]),bitcast<f32>(params[36u]),bitcast<f32>(params[37u]));
    let result=mix(textureLoad(rgb_input,vec2<i32>(at),0).rgb,overlay,bitcast<f32>(params[38u]));
    textureStore(destination,vec2<i32>(destination_at),vec4<f32>(result,1.0));
   }
   case 28u:{
    textureStore(destination,vec2<i32>(at),vec4<f32>(steady_mix_rgb(at),1.0));
   }
   case 29u:{
    textureStore(destination,vec2<i32>(at),encode_linear_pixel(steady_mix_rgb(at),at));
   }
   default:{}
  }
 }
 if MODE_FUSES_HIST {if fuse_hist {hist_flush(local);}}
}
