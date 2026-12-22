// Edge-directed 2x luma stage, appended to the production shader only for modes 13 (luma
// to a plane twice as wide and tall) and 14 (conversion of that plane plus polar chroma).
// The text of every other mode is untouched. Matches rpv_image::edi::edi_2x, which works
// in eight-bit code units: the stage divides source codes by 2^(depth-8) and back.
// params[839] is the word offset of the weights block in `tables`: 0..3 strength and
// coherence thresholds, 4 word offset of the plane in `restored`, 8.. the weights.
var<workgroup> edge_tile:array<f32,196>;
var<workgroup> edge_t:array<vec3<f32>,144>;
var<workgroup> edge_th:array<vec3<f32>,96>;
const EDGE_W0:f32=0.40261994689424746;
const EDGE_W1:f32=0.24420134200323346;
const EDGE_W2:f32=0.05448868454964433;
fn edge_scale()->f32 {return f32(1u<<(params[8u]-8u));}
fn edge_code(p:vec2<i32>,size:vec2<i32>)->f32 {
 let q=vec2<u32>(clamp(p,vec2(0),size-vec2(1)))+vec2(params[2u],params[3u]);
 return sample_code(0u,q.x,q.y)/edge_scale();
}
fn edge_tile_at(p:vec2<i32>,size:vec2<i32>,ox:i32,oy:i32)->f32 {
 let c=clamp(p,vec2(0),size-vec2(1));
 return edge_tile[(c.y-oy)*14+(c.x-ox)];
}
fn edge_preload(gid:vec2<u32>,local:u32) {
 let size=vec2<i32>(i32(dispatch.width),i32(dispatch.height));
 let ox=i32((gid.x/8u)*8u)-3;let oy=i32((gid.y/8u)*8u)-3;
 for(var i=local;i<196u;i+=64u) {
  edge_tile[i]=edge_code(vec2(ox+i32(i%14u),oy+i32(i/14u)),size);
 }
 workgroupBarrier();
 for(var i=local;i<144u;i+=64u) {
  let tx=i32(i%12u);let ty=i32(i/12u);
  let q=clamp(vec2(ox+1+tx,oy+1+ty),vec2(0),size-vec2(1));
  let gx=0.5*(edge_tile_at(q+vec2(1,0),size,ox,oy)-edge_tile_at(q-vec2(1,0),size,ox,oy));
  let gy=0.5*(edge_tile_at(q+vec2(0,1),size,ox,oy)-edge_tile_at(q-vec2(0,1),size,ox,oy));
  edge_t[i]=vec3(gx*gx,gx*gy,gy*gy);
 }
 workgroupBarrier();
 for(var i=local;i<96u;i+=64u) {
  let hx=i%8u;let hy=i/8u;let b=hy*12u+hx;
  edge_th[i]=EDGE_W2*(edge_t[b]+edge_t[b+4u])+EDGE_W1*(edge_t[b+1u]+edge_t[b+3u])+EDGE_W0*edge_t[b+2u];
 }
 workgroupBarrier();
}
struct EdgeTensor {bucket:u32,st:f32,mu:f32}
fn edge_smoothstep(lo:f32,hi:f32,x:f32)->f32 {
 let t=clamp((x-lo)/max(hi-lo,1e-6),0.0,1.0);
 return t*t*(3.0-2.0*t);
}
fn edge_floor_level(brightness:f32)->f32 {
 if (params[838u]&1024u)==0u {return 0.0;}
 let at=clamp((brightness-16.0)/32.0,0.0,7.0);
 let low=min(u32(floor(at)),6u);
 let t=at-f32(low);
 return 1.5*(bitcast<f32>(params[296u+low])*(1.0-t)+bitcast<f32>(params[297u+low])*t);
}
fn edge_tensor(lx:u32,ly:u32)->EdgeTensor {
 let b=ly*8u+lx;
 let t=EDGE_W2*(edge_th[b]+edge_th[b+32u])+EDGE_W1*(edge_th[b+8u]+edge_th[b+24u])+EDGE_W0*edge_th[b+16u];
 let half_sum=(t.x+t.z)/2.0;
 let disc=sqrt(((t.x-t.z)/2.0)*((t.x-t.z)/2.0)+t.y*t.y);
 let l1=half_sum+disc;let l2=max(half_sum-disc,0.0);
 let st=sqrt(l1);
 let mu=(st-sqrt(l2))/(st+sqrt(l2)+1e-6);
 var theta=0.0;
 if t.y!=0.0||t.x!=t.z {theta=0.5*atan2(2.0*t.y,t.x-t.z);}
 let angle=u32(clamp(i32(floor((theta+1.5707964)/3.1415927*24.0)),0,23));
 let strength=u32(st>edge_word(0u))+u32(st>edge_word(1u));
 let coherence=u32(mu>edge_word(2u))+u32(mu>edge_word(3u));
 return EdgeTensor((angle*3u+strength)*3u+coherence,st,mu);
}
fn edge_word(i:u32)->f32 {return bitcast<f32>(tables[params[839u]+i]);}
fn edge_luma(at:vec2<u32>) {
 let lx=at.x%8u;let ly=at.y%8u;
 var sum=0.0;var lo=1.0e9;var hi=-1.0e9;
 for(var dy=0u;dy<7u;dy++) {
  let row=(ly+dy)*14u+lx;
  for(var dx=0u;dx<7u;dx++) {
   let v=edge_tile[row+dx];sum+=v;
   if dy>=2u&&dy<=4u&&dx>=2u&&dx<=4u {lo=min(lo,v);hi=max(hi,v);}
  }
 }
 let mean=sum/49.0;
 let et=edge_tensor(lx,ly);
 let weights=params[839u]+8u+et.bucket*196u;
 var acc=vec4<f32>(0.0);
 for(var dy=0u;dy<7u;dy++) {
  let row=(ly+dy)*14u+lx;let ky=dy*7u;
  for(var dx=0u;dx<7u;dx++) {
   let d=edge_tile[row+dx]-mean;let k=ky+dx;
   acc.x+=d*bitcast<f32>(tables[weights+k]);
   acc.y+=d*bitcast<f32>(tables[weights+49u+k]);
   acc.z+=d*bitcast<f32>(tables[weights+98u+k]);
   acc.w+=d*bitcast<f32>(tables[weights+147u+k]);
  }
 }
 let r2=(ly+2u)*14u+lx+2u;let r3=(ly+3u)*14u+lx+2u;let r4=(ly+4u)*14u+lx+2u;
 let ul=edge_tile[r2];let top=edge_tile[r2+1u];let ur=edge_tile[r2+2u];
 let left=edge_tile[r3];let center=edge_tile[r3+1u];let right=edge_tile[r3+2u];
 let dl=edge_tile[r4];let bot=edge_tile[r4+1u];let dr=edge_tile[r4+2u];
 let bilinear=vec4<f32>(
  (9.0*center+3.0*left+3.0*top+ul)*0.0625,
  (9.0*center+3.0*right+3.0*top+ur)*0.0625,
  (9.0*center+3.0*left+3.0*bot+dl)*0.0625,
  (9.0*center+3.0*right+3.0*bot+dr)*0.0625,
 );
 let s0=edge_word(0u);let c0=edge_word(2u);
 let fl=edge_floor_level(center);
 let st_lo=max(0.5*s0,1.5*fl);
 let st_hi=max(s0,st_lo+2.0);
 let w_edge=edge_smoothstep(st_lo,st_hi,et.st)*edge_smoothstep(0.30,c0,et.mu);
 let edi=clamp(acc+vec4(mean),vec4(lo),vec4(hi));
 let out=mix(bilinear,edi,w_edge)/255.0;
 let plane=tables[params[839u]+4u];
 let width=dispatch.width;
 restored[plane+(2u*at.y)*width+at.x]=pack2x16unorm(out.xy);
 restored[plane+(2u*at.y+1u)*width+at.x]=pack2x16unorm(out.zw);
}
// polar_uv at a fractional luma position, reading chroma directly (no workgroup tile).
fn edge_uv(pos:vec2<f32>)->vec2<f32> {
 let k=polar_table();
 let cx=(pos.x-bitcast<f32>(params[18u]))*0.5;let cy=(pos.y-bitcast<f32>(params[19u]))*0.5;
 let fx=floor(cx);let fy=floor(cy);let tx=cx-fx;let ty=cy-fy;let bx=i32(fx);let by=i32(fy);
 let reference=guided_uv_at(vec2(bx,by));
 var sum=vec2<f32>(0.0);var total=0.0;var lobe_sum=vec2<f32>(0.0);var lobe_total=0.0;
 for(var j=0;j<8;j++) {
  let dy=f32(j-3)-ty;if dy*dy>=k.r2 {continue;}
  for(var i=0;i<8;i++) {
   let dx=f32(i-3)-tx;let s=dx*dx+dy*dy;let w=polar_weight(k,s);
   if w!=0.0 {
    let v=guided_uv_at(vec2(bx+i-3,by+j-3));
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
   let d=guided_uv_at(vec2(bx+i-3,by+j-3))-mean;
   below=max(below,-d*fade);above=max(above,d*fade);
  }
 }
 return mix(result,clamp(result,mean-below,mean+above),bitcast<f32>(params[13u]));
}
// Chroma-from-luma (CfL) at a fractional luma position (matches recon.rs `chroma_cfl_at`),
// with the enlarged 2x luma as the target guide and 2:1 tent-reduced source luma at chroma taps.
fn edge_guided(place:vec2<f32>,guide_luma:f32,spatial_uv:vec2<f32>)->vec2<f32> {
 let offset=vec2(bitcast<f32>(params[18u]),bitcast<f32>(params[19u]));
 let center=(place-offset)*0.5;let base=vec2<i32>(floor(center));
 let maximum=vec2<i32>(i32((params[0u]+1u)/2u)-1,i32((params[1u]+1u)/2u)-1);
 let ref_uv=guided_uv_at(base);
 let ref_l=cfl_reduce_luma(vec2<u32>(clamp(base,vec2(0),maximum)),offset);
 var total=0.0;var sl=0.0;var sc=vec2(0.0);var sll=0.0;var scc=vec2(0.0);var slc=vec2(0.0);
 var low=vec2(f32((1u<<params[8u])-1u));var high=vec2(0.0);
 for(var j=-1;j<=2;j++) {
  for(var i=-1;i<=2;i++) {
   let tap=base+vec2(i,j);let delta=vec2<f32>(tap)-center;
   let w=exp(-0.5*dot(delta,delta));
   let xy=vec2<u32>(clamp(tap,vec2(0),maximum));
   let uv=guided_uv_at(tap);
   let l=cfl_reduce_luma(xy,offset);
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
 let predicted=(ref_uv+mc)+alpha*(guide_luma-(ref_l+ml));
 let r2=clamp(cov*cov/(vl*vc),vec2(0.0),vec2(1.0));
 let spatial=clamp(spatial_uv,low,high);
 return clamp(spatial+r2*(predicted-spatial),low,high);
}
// Measured grain at an enlarged pixel: the four nearest source grain samples, weighted
// bilinearly at the pixel centre (source position at/2 - 1/4), so the four outputs of one
// source pixel do not share a sample. Edges clamp to the visible source.
fn edge_grain(plane:i32,at:vec2<u32>,original:f32)->f32 {
 let size=vec2<i32>(i32(params[4u]/2u),i32(params[5u]/2u));
 let place=vec2<f32>(at)*0.5-vec2(0.25);
 let base=vec2<i32>(floor(place));let t=place-vec2<f32>(base);
 var sum=0.0;
 for(var j=0;j<2;j++) {
  for(var i=0;i<2;i++) {
   let w=select(1.0-t.x,t.x,i==1)*select(1.0-t.y,t.y,j==1);
   let q=vec2<u32>(clamp(base+vec2(i,j),vec2(0),size-vec2(1)))+vec2(params[2u],params[3u]);
   sum+=w*measured_grain(plane,q,original);
  }
 }
 return sum;
}
fn edge_convert(at:vec2<u32>) {
 let width=dispatch.width/2u;
 let word=restored[tables[params[839u]+4u]+at.y*width+at.x/2u];
 let luma=unpack2x16unorm(word)[at.x%2u]*255.0*edge_scale();
 let place=vec2<f32>(at)*0.5-vec2(0.25)+vec2<f32>(f32(params[2u]),f32(params[3u]));
 var uv=edge_uv(place);
 if params[837u]!=0u {uv=edge_guided(place,luma,uv);}
 var samples=mat3x2(wide(luma),wide(uv.x),wide(uv.y));
 if params[836u]!=0u {
  for(var plane=0;plane<3;plane++) {
   let original=samples[plane].x+samples[plane].y;
   samples[plane]=wide_add(samples[plane],wide(edge_grain(plane,at,original)));
  }
 }
 parameter_base=128u;let sig=wide_matrix(samples);
 let at_output_size=params[4u]==params[6u]&&params[5u]==params[7u];
 if !at_output_size&&params[16u]!=0u {
  textureStore(destination,vec2<i32>(at),polar_source_store(sig));
  return;
 }
 let rgb=wide_color_decode(sig);
 if at_output_size {
  let destination_at=at+vec2<u32>(params[45u],params[46u]);
  textureStore(destination,vec2<i32>(destination_at),linear_store(rgb));
 } else {
  textureStore(destination,vec2<i32>(at),wide_pack(rgb));
 }
}
