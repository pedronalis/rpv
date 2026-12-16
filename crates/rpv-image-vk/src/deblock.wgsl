// Content-adaptive block-boundary deblocking (mode 20), appended only for production-pass-20.
// Matches rpv_image::restore::deblock (8x8 luma, 4x4 chroma) using workgroup-shared tiles.
var<workgroup> deblock_y:array<f32,308>;
var<workgroup> deblock_uv:array<vec2<f32>,144>;

fn deblock_preload(gid:vec2<u32>,local:u32) {
 let size=vec2(params[0u],params[1u]);
 let lhigh=vec2<i32>(size)-vec2(1);
 let scale=f32(1u<<(params[8u]-8u));
 let inv_scale=1.0/scale;
 let wg_x=(gid.x/8u)*8u;
 let wg_y=(gid.y/8u)*8u;
 let ox=i32(wg_x*2u)-3;
 let oy=i32(wg_y)-3;
 for(var i=local;i<308u;i+=64u) {
  let pos=vec2<u32>(clamp(vec2(ox+i32(i%22u),oy+i32(i/22u)),vec2(0),lhigh));
  deblock_y[i]=source_code(0u,pos.x,pos.y)*inv_scale;
 }
 let chroma=(size+vec2(1u))/2u;
 if wg_y<chroma.y {
  let chigh=vec2<i32>(chroma)-vec2(1);
  let cox=i32(wg_x)-2;
  let coy=i32(wg_y)-2;
  for(var i=local;i<144u;i+=64u) {
   let pos=vec2<u32>(clamp(vec2(cox+i32(i%12u),coy+i32(i/12u)),vec2(0),chigh));
   deblock_uv[i]=vec2(source_code(1u,pos.x,pos.y),source_code(2u,pos.x,pos.y))*inv_scale;
  }
 }
 workgroupBarrier();
}

fn deblock_floor(brightness:f32)->f32 {
 if (params[838u]&1024u)==0u {return 0.0;}
 let at=clamp((brightness-16.0)/32.0,0.0,7.0);
 let low=min(u32(floor(at)),6u);
 let t=at-f32(low);
 return bitcast<f32>(params[296u+low])*(1.0-t)+bitcast<f32>(params[297u+low])*t;
}

fn deblock_y_at(ox:i32,oy:i32,x:u32,y:u32)->f32 {
 return deblock_y[u32(i32(y)-oy)*22u+u32(i32(x)-ox)];
}

fn deblock_y_s(ox:i32,oy:i32,perp:u32,along:u32,vertical:bool)->f32 {
 return deblock_y_at(ox,oy,select(perp,along,vertical),select(along,perp,vertical));
}

fn deblock_y_seam(ox:i32,oy:i32,size:vec2<u32>,boundary:u32,ortho:u32,vertical:bool)->f32 {
 let along_len=select(size.y,size.x,vertical);
 let perp_len=select(size.x,size.y,vertical);
 if boundary<8u||boundary+2u>=perp_len {return 0.0;}
 let p0_c=deblock_y_s(ox,oy,boundary-1u,ortho,vertical);
 let q0_c=deblock_y_s(ox,oy,boundary,ortho,vertical);
 let araw=abs(q0_c-p0_c);
 if araw>=18.0 {return 0.0;}
 let blk0=(ortho/8u)*8u;
 let blk1=min(blk0+8u,along_len);
 let lo=max(select(0u,ortho-2u,ortho>=2u),blk0);
 let hi=min(ortho+2u,blk1-1u);
 var count=0.0;
 var d_sum=0.0;
 var sp1_sum=0.0;
 var sq1_sum=0.0;
 var sp2_sum=0.0;
 var sq2_sum=0.0;
 for(var pos=lo;pos<=hi;pos++) {
  let p0=deblock_y_s(ox,oy,boundary-1u,pos,vertical);
  let q0=deblock_y_s(ox,oy,boundary,pos,vertical);
  if pos!=ortho&&(abs(p0-p0_c)>9.0||abs(q0-q0_c)>9.0) {continue;}
  let p1=deblock_y_s(ox,oy,boundary-2u,pos,vertical);
  let q1=deblock_y_s(ox,oy,boundary+1u,pos,vertical);
  let p2=deblock_y_s(ox,oy,boundary-3u,pos,vertical);
  let q2=deblock_y_s(ox,oy,boundary+2u,pos,vertical);
  d_sum+=q0-p0;
  sp1_sum+=p0-p1;
  sq1_sum+=q1-q0;
  sp2_sum+=p1-p2;
  sq2_sum+=q2-q1;
  count+=1.0;
 }
 let d=d_sum/count;
 let sp1=sp1_sum/count;
 let sq1=sq1_sum/count;
 let sp2=sp2_sum/count;
 let sq2=sq2_sum/count;
 let slope_in=0.5*(sp1+sq1);
 var slope_eff=0.0;
 if slope_in*d>0.0 {
  slope_eff=select(-1.0,1.0,d>=0.0)*min(abs(slope_in),abs(d));
 }
 let jump=d-slope_eff;
 let aj=abs(jump);
 if aj<=1e-6 {return 0.0;}
 let r_in=max(max(abs(sp1),abs(sq1)),max(abs(sp2),abs(sq2)));
 let w_edge=clamp((12.0-abs(d))/4.8,0.0,1.0)*clamp((18.0-araw)/6.0,0.0,1.0);
 let w_flat=clamp((aj-0.75*r_in)/aj,0.0,1.0);
 let fl=deblock_floor(0.5*(p0_c+q0_c));
 let noise_thresh=0.25+0.20*fl;
 let w_sig=clamp((aj-noise_thresh)/max(noise_thresh,0.35),0.0,1.0);
 return clamp(jump*w_edge*w_flat*w_sig,-6.0,6.0);
}

fn deblock_y_axis(ox:i32,oy:i32,size:vec2<u32>,coord:u32,ortho:u32,vertical:bool)->f32 {
 let m=coord%8u;
 var boundary=0u;
 var weight=0.0;
 switch m {
  case 0u:{boundary=coord;weight=-0.3750;}
  case 1u:{boundary=coord-1u;weight=-0.1875;}
  case 2u:{boundary=coord-2u;weight=-0.0625;}
  case 5u:{boundary=coord+3u;weight=0.0625;}
  case 6u:{boundary=coord+2u;weight=0.1875;}
  case 7u:{boundary=coord+1u;weight=0.3750;}
  default:{return 0.0;}
 }
 return weight*deblock_y_seam(ox,oy,size,boundary,ortho,vertical);
}

fn deblock_y_horizontal_pair(ox:i32,oy:i32,size:vec2<u32>,x:u32,y:u32)->vec2<f32> {
 // An even-indexed pair spans at most one block seam. The two lane weights
 // select the same distances as deblock_y_axis, including the untouched lane.
 let m=x%8u;
 let boundary=(x+4u)&~7u;
 var weights=vec2(0.0);
 switch m {
  case 0u:{weights=vec2(-0.3750,-0.1875);}
  case 2u:{weights=vec2(-0.0625,0.0);}
  case 4u:{weights=vec2(0.0,0.0625);}
  default:{weights=vec2(0.1875,0.3750);}
 }
 return weights*deblock_y_seam(ox,oy,size,boundary,y,false);
}
fn restore_deblock_y(ox:i32,oy:i32,size:vec2<u32>,x:u32,y:u32,dh:f32)->f32 {
 let scale=f32(1u<<(params[8u]-8u));
 let maximum=f32((1u<<params[8u])-1u);
 let c=deblock_y_at(ox,oy,x,y)*scale;
 let dv=deblock_y_axis(ox,oy,size,y,x,true);
 return clamp(c+(dh+dv)*scale,0.0,maximum)/maximum;
}

fn deblock_uv_at(cox:i32,coy:i32,x:u32,y:u32)->vec2<f32> {
 return deblock_uv[u32(i32(y)-coy)*12u+u32(i32(x)-cox)];
}

fn deblock_uv_s(cox:i32,coy:i32,perp:u32,along:u32,vertical:bool)->vec2<f32> {
 return deblock_uv_at(cox,coy,select(perp,along,vertical),select(along,perp,vertical));
}

fn deblock_c_seam(cox:i32,coy:i32,csize:vec2<u32>,boundary:u32,ortho:u32,vertical:bool)->vec2<f32> {
 let along_len=select(csize.y,csize.x,vertical);
 let perp_len=select(csize.x,csize.y,vertical);
 if boundary<4u||boundary+1u>=perp_len {return vec2(0.0);}
 let p0_c=deblock_uv_s(cox,coy,boundary-1u,ortho,vertical);
 let q0_c=deblock_uv_s(cox,coy,boundary,ortho,vertical);
 let blk0=(ortho/4u)*4u;
 let blk1=min(blk0+4u,along_len);
 let lo=max(select(0u,ortho-2u,ortho>=2u),blk0);
 let hi=min(ortho+2u,blk1-1u);
 var out=vec2(0.0);
 for(var ch=0u;ch<2u;ch++) {
  let p0c=p0_c[ch];
  let q0c=q0_c[ch];
  let araw=abs(q0c-p0c);
  if araw>=15.0 {continue;}
  var count=0.0;
  var d_sum=0.0;
  var sp1_sum=0.0;
  var sq1_sum=0.0;
  for(var pos=lo;pos<=hi;pos++) {
   let p0v=deblock_uv_s(cox,coy,boundary-1u,pos,vertical)[ch];
   let q0v=deblock_uv_s(cox,coy,boundary,pos,vertical)[ch];
   if pos!=ortho&&(abs(p0v-p0c)>7.5||abs(q0v-q0c)>7.5) {continue;}
   let p1v=deblock_uv_s(cox,coy,boundary-2u,pos,vertical)[ch];
   let q1v=deblock_uv_s(cox,coy,boundary+1u,pos,vertical)[ch];
   d_sum+=q0v-p0v;
   sp1_sum+=p0v-p1v;
   sq1_sum+=q1v-q0v;
   count+=1.0;
  }
  let d=d_sum/count;
  let sp1=sp1_sum/count;
  let sq1=sq1_sum/count;
  let slope_in=0.5*(sp1+sq1);
  var slope_eff=0.0;
  if slope_in*d>0.0 {
   slope_eff=select(-1.0,1.0,d>=0.0)*min(abs(slope_in),abs(d));
  }
  let jump=d-slope_eff;
  let aj=abs(jump);
  if aj<=1e-6 {continue;}
  let r_in=max(abs(sp1),abs(sq1));
  let w_edge=clamp((10.0-abs(d))/4.0,0.0,1.0)*clamp((15.0-araw)/5.0,0.0,1.0);
  let w_flat=clamp((aj-0.75*r_in)/aj,0.0,1.0);
  let w_sig=clamp((aj-0.25)/0.35,0.0,1.0);
  out[ch]=clamp(jump*w_edge*w_flat*w_sig,-5.0,5.0);
 }
 return out;
}

fn deblock_c_axis(cox:i32,coy:i32,csize:vec2<u32>,coord:u32,ortho:u32,vertical:bool)->vec2<f32> {
 let m=coord%4u;
 var boundary=0u;
 var weight=0.0;
 switch m {
  case 0u:{boundary=coord;weight=-0.375;}
  case 1u:{boundary=coord-1u;weight=-0.125;}
  case 2u:{boundary=coord+2u;weight=0.125;}
  default:{boundary=coord+1u;weight=0.375;}
 }
 return weight*deblock_c_seam(cox,coy,csize,boundary,ortho,vertical);
}

fn restore_deblock_planes(at:vec2<u32>) {
 let size=vec2(params[0u],params[1u]);
 let x=at.x*2u;
 let x2=min(x+1u,size.x-1u);
 let wg_x=(at.x/8u)*8u;
 let wg_y=(at.y/8u)*8u;
 let ox=i32(wg_x*2u)-3;
 let oy=i32(wg_y)-3;
 let base=region_base(4096u);
 let dh=deblock_y_horizontal_pair(ox,oy,size,x,at.y);
 let a=restore_deblock_y(ox,oy,size,x,at.y,dh.x);
 var b=a;
 if x2!=x {
  b=restore_deblock_y(ox,oy,size,x2,at.y,dh.y);
 }
 restored[base+at.y*params[40u]+at.x]=pack2x16unorm(vec2(a,b));
 let chroma=(size+vec2(1u))/2u;
 if all(at<chroma) {
  let scale=f32(1u<<(params[8u]-8u));
  let maximum=f32((1u<<params[8u])-1u);
  let cox=i32(wg_x)-2;
  let coy=i32(wg_y)-2;
  let c=deblock_uv_at(cox,coy,at.x,at.y)*scale;
  let dh=deblock_c_axis(cox,coy,chroma,at.x,at.y,false);
  let dv=deblock_c_axis(cox,coy,chroma,at.y,at.x,true);
  let uv=clamp(c+(dh+dv)*scale,vec2(0.0),vec2(maximum))/maximum;
  restored[base+params[41u]+at.y*params[40u]+at.x]=pack2x16unorm(uv);
 }
}
