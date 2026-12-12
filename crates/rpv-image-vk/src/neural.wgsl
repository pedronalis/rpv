// Network stage, appended to the production shader only for modes 15 (source planes to the
// network input) and 16 (network output back to the restore planes). The text of every other
// mode is untouched. Both buffers are float32 in the engine's activation layout (one vec4 per pixel: Y, Cb, Cr, a zero
// pad; pixel index row * width + column), at the source extent, in the network's domain: Y'CbCr 4:4:4, each code divided by its maximum, limited range
// as coded. Chroma is enlarged exactly as lab/nn/degrade.py upsample_chroma does (left siting).
@group(0) @binding(11) var<storage,read_write> nn_in:array<vec4<f32>>;
@group(0) @binding(12) var<storage,read> nn_out:array<vec4<f32>>;
var<workgroup> nn_uv_tile:array<vec2<f32>,90>;
var<workgroup> nn_wg_diff:atomic<u32>;
fn nn_code(plane:u32,x:u32,y:u32)->f32 {return source_code(plane,x,y)/f32((1u<<params[8u])-1u);}
fn neural_pre(gid:vec2<u32>,local:u32) {
 let size=vec2(params[0u],params[1u]);
 let chigh=vec2<i32>(i32((size.x+1u)/2u)-1,i32((size.y+1u)/2u)-1);
 let cx0=i32((gid.x/16u)*8u);
 let cy0=i32((gid.y/16u)*8u)-1;
 let inv_max=1.0/f32((1u<<params[8u])-1u);
 if local==0u {atomicStore(&nn_wg_diff,0u);}
 for(var i=local;i<90u;i+=256u) {
  let cpos=vec2<u32>(clamp(vec2(cx0+i32(i%9u),cy0+i32(i/9u)),vec2(0),chigh));
  nn_uv_tile[i]=source_code_uv(cpos.x,cpos.y)*inv_max;
 }
 workgroupBarrier();
 if gid.x<dispatch.width&&gid.y<dispatch.height {
  let tx=(gid.x%16u)/2u;
  let row_y=(gid.y%16u)/2u+1u;
  let other_row=select(row_y+1u,row_y-1u,(gid.y&1u)==0u);
  let odd_x=(gid.x&1u)!=0u;
  let w0_a=nn_uv_tile[row_y*9u+tx];
  let w0_b=nn_uv_tile[row_y*9u+tx+1u];
  let wide0=select(w0_a,0.5*(w0_a+w0_b),odd_x);
  let w1_a=nn_uv_tile[other_row*9u+tx];
  let w1_b=nn_uv_tile[other_row*9u+tx+1u];
  let wide1=select(w1_a,0.5*(w1_a+w1_b),odd_x);
  let uv=0.75*wide0+0.25*wide1;
  let next=vec4<f32>(nn_code(0u,gid.x,gid.y),uv.x,uv.y,0.0);
  let idx=gid.y*size.x+gid.x;
  if any(bitcast<vec4<u32>>(next)!=bitcast<vec4<u32>>(nn_in[idx])) {
   atomicStore(&nn_wg_diff,1u);
   nn_in[idx]=next;
  }
 }
 workgroupBarrier();
 if local==0u&&atomicLoad(&nn_wg_diff)!=0u {atomicStore(&histogram[256u],1u);}
}
var<workgroup> neural_src:array<f32,240>;
var<workgroup> neural_nn:array<f32,180>;
fn neural_post_preload(gid:vec2<u32>,local:u32) {
 if params[304u]!=0u {
  let size=vec2(params[0u],params[1u]);
  let high=vec2<i32>(size)-vec2(1);
  let ox=i32((gid.x/8u)*16u)-2;let oy=i32((gid.y/8u)*8u)-2;
  for(var i=local;i<240u;i+=64u) {
   let pos=vec2<u32>(clamp(vec2(ox+i32(i%20u),oy+i32(i/20u)),vec2(0),high));
   neural_src[i]=source_code(0u,pos.x,pos.y);
  }
  let ox_nn=i32((gid.x/8u)*16u)-1;let oy_nn=i32((gid.y/8u)*8u)-1;
  for(var i=local;i<180u;i+=64u) {
   let pos=vec2<u32>(clamp(vec2(ox_nn+i32(i%18u),oy_nn+i32(i/18u)),vec2(0),high));
   neural_nn[i]=nn_pick(0u,pos.x,pos.y,size);
  }
 }
 workgroupBarrier();
}
fn neural_src_at(origin:vec2<i32>,at:vec2<u32>)->f32 {
 return neural_src[(i32(at.y)-origin.y+2)*20+(i32(at.x)-origin.x+2)];
}
fn neural_nn_at(origin:vec2<i32>,at:vec2<u32>)->f32 {
 return neural_nn[(i32(at.y)-origin.y+1)*18+(i32(at.x)-origin.x+1)];
}
fn nn_pick(plane:u32,x:u32,y:u32,size:vec2<u32>)->f32 {
 let p=y*size.x+x;
 if plane==0u&&(params[838u]&8192u)!=0u {return nn_out[p>>2u][p&3u];}
 return nn_out[p][plane];
}
// The network can shift the tone of a whole flat area. Subtract most of its local
// mean correction and leave more of the original texture where no contour needs work.
fn anime_luma_delta(origin:vec2<i32>,at:vec2<u32>,maximum:f32,source:f32)->f32 {
 return clamp(neural_nn_at(origin,at),0.0,1.0)*maximum-source;
}
// Area of the pixel on the bright side of a straight edge. Projecting a square
// onto its normal gives a trapezoidal density with two triangular tails.
fn edge_coverage(distance:f32,major:f32,minor:f32)->f32 {
 let d=abs(distance);
 let tail=max(0.0,0.5*(major+minor)-d);
 let half=select(d/major,0.5-tail*tail/(2.0*major*minor),d>0.5*(major-minor));
 return 0.5+sign(distance)*half;
}
fn anime_contour(top:vec3<f32>,middle:vec3<f32>,bottom:vec3<f32>,step:f32,compression:f32,
                 origin:vec2<i32>,at:vec2<u32>,lo:vec2<u32>,hi:vec2<u32>)->f32 {
 let lowest=min(min(top,middle),bottom);
 let highest=max(max(top,middle),bottom);
 let low=min(min(lowest.x,lowest.y),lowest.z);
 let high=max(max(highest.x,highest.y),highest.z);
 let range=high-low;
 let normal=vec2(dot(vec3(-1.0,0.0,1.0),top+2.0*middle+bottom),dot(vec3(1.0,2.0,1.0),bottom-top));
 let axis=abs(normal);
 let major=max(axis.x,axis.y);
 if range<16.0*step||major<2.0*range {return 0.0;}
 let center=middle.y;
 let near_end=min(center-low,high-center)/range;
 let across=dot(axis,vec2(middle.x+middle.z,top.y+bottom.y))/(2.0*(axis.x+axis.y));
 // Recover contrast inside soft edges. Samples on either plateau stay put.
 // Heavy quantization spreads steps into ramps that would otherwise be sharpened.
 let gain=0.55*(1.0-compression*compression);
 let sharpen=clamp((center-across)*gain,-8.0*step,8.0*step)*smoothstep(0.10,0.22,near_end);
 let diagonal=smoothstep(0.14,0.32,min(axis.x,axis.y)/major);
 let strength=smoothstep(16.0*step,34.0*step,range)*smoothstep(2.0,2.6,major/range);
 if diagonal==0.0||any(min(at-lo,hi-at)<vec2(2u)) {return strength*sharpen;}
 let half=(low+high)*0.5;
 let nearer=min(min(abs(top-half),abs(middle-half)),abs(bottom-half));
 let soft=0.5-min(min(nearer.x,nearer.y),nearer.z)/range;
 // A soft or noisy neighborhood is a poor fit for a single step.
 let hard=(1.0-smoothstep(0.04,0.14,soft))*diagonal*mix(1.0,0.45,compression);
 if hard==0.0 {return strength*sharpen;}
 var last_dark=-2.0*major;
 var first_light=2.0*major;
 // Only fit where the neighborhood consists of two distinct sides of one edge.
 if top.x<half {last_dark=max(last_dark,dot(vec2(-1.0,-1.0),normal));} else {first_light=min(first_light,dot(vec2(-1.0,-1.0),normal));}
 if top.y<half {last_dark=max(last_dark,dot(vec2(0.0,-1.0),normal));} else {first_light=min(first_light,dot(vec2(0.0,-1.0),normal));}
 if top.z<half {last_dark=max(last_dark,dot(vec2(1.0,-1.0),normal));} else {first_light=min(first_light,dot(vec2(1.0,-1.0),normal));}
 if middle.x<half {last_dark=max(last_dark,dot(vec2(-1.0,0.0),normal));} else {first_light=min(first_light,dot(vec2(-1.0,0.0),normal));}
 if middle.y<half {last_dark=max(last_dark,0.0);} else {first_light=min(first_light,0.0);}
 if middle.z<half {last_dark=max(last_dark,dot(vec2(1.0,0.0),normal));} else {first_light=min(first_light,dot(vec2(1.0,0.0),normal));}
 if bottom.x<half {last_dark=max(last_dark,dot(vec2(-1.0,1.0),normal));} else {first_light=min(first_light,dot(vec2(-1.0,1.0),normal));}
 if bottom.y<half {last_dark=max(last_dark,dot(vec2(0.0,1.0),normal));} else {first_light=min(first_light,dot(vec2(0.0,1.0),normal));}
 if bottom.z<half {last_dark=max(last_dark,dot(vec2(1.0,1.0),normal));} else {first_light=min(first_light,dot(vec2(1.0,1.0),normal));}
 let separation=smoothstep(0.08*major,0.22*major,first_light-last_dark);
 if separation==0.0 {return strength*sharpen;}
 let edge=0.5*(last_dark+first_light);
 // A small corner can classify like a step in 3x3. Check whether both sides
 // continue beyond that neighborhood before assigning subpixel coverage.
 var support=1.0;
 let l_l=neural_src_at(origin,vec2<u32>(vec2<i32>(at)+vec2(-2,0)));
 support=min(support,smoothstep(0.0,0.18*range,select(l_l-half,half-l_l,-2.0*normal.x<edge)));
 if support==0.0 {return strength*sharpen;}
 let l_r=neural_src_at(origin,vec2<u32>(vec2<i32>(at)+vec2(2,0)));
 support=min(support,smoothstep(0.0,0.18*range,select(l_r-half,half-l_r,2.0*normal.x<edge)));
 if support==0.0 {return strength*sharpen;}
 let l_u=neural_src_at(origin,vec2<u32>(vec2<i32>(at)+vec2(0,-2)));
 support=min(support,smoothstep(0.0,0.18*range,select(l_u-half,half-l_u,-2.0*normal.y<edge)));
 if support==0.0 {return strength*sharpen;}
 let l_d=neural_src_at(origin,vec2<u32>(vec2<i32>(at)+vec2(0,2)));
 support=min(support,smoothstep(0.0,0.18*range,select(l_d-half,half-l_d,2.0*normal.y<edge)));
 if support==0.0 {return strength*sharpen;}
 let coverage=edge_coverage(-edge,major,min(axis.x,axis.y));
 let shift=mix(low,high,coverage)-center;
 return strength*clamp(mix(sharpen,shift,hard*separation*support),low-center,high-center);
}
fn anime_luma(origin:vec2<i32>,x:u32,y:u32,lo:vec2<u32>,hi:vec2<u32>,maximum:f32,code_step:f32)->f32 {
 let source=neural_src_at(origin,vec2(x,y));
 if any(vec2(x,y)<lo)||any(vec2(x,y)>hi) {return source/maximum;}
 let la=vec2(max(lo.x,max(x,1u)-1u),y);
 let ra=vec2(min(x+1u,hi.x),y);
 let ua=vec2(x,max(lo.y,max(y,1u)-1u));
 let da=vec2(x,min(y+1u,hi.y));
 let left=neural_src_at(origin,la);
 let right=neural_src_at(origin,ra);
 let up=neural_src_at(origin,ua);
 let down=neural_src_at(origin,da);
 let dx=abs(right-left);
 let dy=abs(down-up);
 let major=max(dx,dy);
 let compression=bitcast<f32>(params[305u]);
 let delta=anime_luma_delta(origin,vec2(x,y),maximum,source);
 let neighbor=vec4(left,right,up,down);
 let weight=max(vec4(0.0),vec4(1.0)-abs(neighbor-source)/(12.0*code_step));
 let changes=vec4(anime_luma_delta(origin,la,maximum,left),anime_luma_delta(origin,ra,maximum,right),
                  anime_luma_delta(origin,ua,maximum,up),anime_luma_delta(origin,da,maximum,down));
 let mean=(delta+dot(weight,changes))/(1.0+dot(weight,vec4(1.0)));
 let structure=smoothstep(3.0*code_step,12.0*code_step,major);
 let amount=mix(0.12,mix(0.51,1.25,compression),structure);
 let limit=mix(4.0,18.0,compression)*code_step;
 // Subtracting the local bias must not draw an outline the network never predicted.
 let correction=sign(delta)*clamp(sign(delta)*(delta-0.85*mean)*amount,0.0,min(abs(delta),limit));
 var contour=0.0;
 if major>=12.0*code_step {
  let top=vec3(neural_src_at(origin,vec2(la.x,ua.y)),up,neural_src_at(origin,vec2(ra.x,ua.y)));
  let bottom=vec3(neural_src_at(origin,vec2(la.x,da.y)),down,neural_src_at(origin,vec2(ra.x,da.y)));
  contour=anime_contour(top,vec3(left,source,right),bottom,code_step,compression,origin,vec2(x,y),lo,hi)
          *smoothstep(12.0*code_step,20.0*code_step,major);
 }
 return (source+correction+contour)/maximum;
}
fn neural_post(at:vec2<u32>) {
 let size=vec2(params[0u],params[1u]);let x=at.x*2u;
 let second=min(x+1u,size.x-1u);let base=region_base(8u);
 let preserve=params[304u]!=0u;
 let maximum=f32((1u<<params[8u])-1u);
 let luma=base+at.y*params[40u]+at.x;
 if preserve {
  let origin=vec2<i32>(i32((at.x/8u)*16u),i32((at.y/8u)*8u));
  let code_step=f32(1u<<(params[8u]-8u));
  let lo=vec2(params[2u],params[3u]);
  let hi=lo+vec2(params[4u],params[5u])-vec2(1u);
  restored[luma]=pack2x16unorm(vec2(anime_luma(origin,x,at.y,lo,hi,maximum,code_step),anime_luma(origin,second,at.y,lo,hi,maximum,code_step)));
 } else {
  restored[luma]=pack2x16unorm(vec2(nn_pick(0u,x,at.y,size),nn_pick(0u,second,at.y,size)));
 }
 let chroma=(size+vec2(1u))/2u;
 if all(at<chroma)&&!preserve&&(params[838u]&8192u)==0u {
  let uv=base+params[41u]+at.y*params[40u]+at.x;
  // Chroma returns to the source grid: the co-sited column and the mean of two rows.
  let y0=at.y*2u;let y1=min(y0+1u,size.y-1u);
  let n0=nn_out[y0*size.x+x];
  let n1=nn_out[y1*size.x+x];
  restored[uv]=pack2x16unorm(0.5*(n0.yz+n1.yz));
 }
}
