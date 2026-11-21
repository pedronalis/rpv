// Network stage, appended to the production shader only for modes 15 (source planes to the
// network input) and 16 (network output back to the restore planes). The text of every other
// mode is untouched. Both buffers are float32 in the engine's activation layout (one vec4 per pixel: Y, Cb, Cr, a zero
// pad; pixel index row * width + column), at the source extent, in the network's domain: Y'CbCr 4:4:4, each code divided by its maximum, limited range
// as coded. Chroma is enlarged exactly as lab/nn/degrade.py upsample_chroma does (left siting).
@group(0) @binding(11) var<storage,read_write> nn_in:array<f32>;
@group(0) @binding(12) var<storage,read> nn_out:array<f32>;
fn nn_code(plane:u32,x:u32,y:u32)->f32 {return source_code(plane,x,y)/f32((1u<<params[8u])-1u);}
fn nn_wide(plane:u32,x:u32,row:u32,cw:u32)->f32 {
 let c=nn_code(plane,x/2u,row);
 if x%2u==0u {return c;}
 return 0.5*(c+nn_code(plane,min(x/2u+1u,cw-1u),row));
}
fn nn_tall(plane:u32,x:u32,y:u32,size:vec2<u32>)->f32 {
 let cw=(size.x+1u)/2u;let ch=(size.y+1u)/2u;let i=y/2u;
 let other=select(min(i+1u,ch-1u),max(i,1u)-1u,y%2u==0u);
 return 0.75*nn_wide(plane,x,i,cw)+0.25*nn_wide(plane,x,other,cw);
}
fn neural_pre(at:vec2<u32>) {
 let size=vec2(params[0u],params[1u]);let i=(at.y*size.x+at.x)*4u;
 nn_in[i]=nn_code(0u,at.x,at.y);
 nn_in[i+1u]=nn_tall(1u,at.x,at.y,size);
 nn_in[i+2u]=nn_tall(2u,at.x,at.y,size);
 nn_in[i+3u]=0.0;
}
fn nn_pick(plane:u32,x:u32,y:u32,size:vec2<u32>)->f32 {return nn_out[(y*size.x+x)*4u+plane];}
// The network can shift the tone of a whole flat area. Subtract most of its local
// mean correction and leave more of the original texture where no contour needs work.
fn anime_luma_delta(at:vec2<u32>,size:vec2<u32>,maximum:f32,source:f32)->f32 {
 return clamp(nn_pick(0u,at.x,at.y,size),0.0,1.0)*maximum-source;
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
                 at:vec2<u32>,lo:vec2<u32>,hi:vec2<u32>)->f32 {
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
 let rows=array(top,middle,bottom);
 var last_dark=-2.0*major;
 var first_light=2.0*major;
 for(var y=0u;y<3u;y++) {
  for(var x=0u;x<3u;x++) {
   let v=rows[y][x];
   let projection=dot(vec2(f32(x)-1.0,f32(y)-1.0),normal);
   if v<half {last_dark=max(last_dark,projection);}
   else {first_light=min(first_light,projection);}
  }
 }
 // Only fit where the neighborhood consists of two distinct sides of one edge.
 let separation=smoothstep(0.08*major,0.22*major,first_light-last_dark);
 if separation==0.0 {return strength*sharpen;}
 let edge=0.5*(last_dark+first_light);
 // A small corner can classify like a step in 3x3. Check whether both sides
 // continue beyond that neighborhood before assigning subpixel coverage.
 let offsets=array(vec2(-2,0),vec2(2,0),vec2(0,-2),vec2(0,2));
 var support=1.0;
 for(var i=0u;i<4u;i++) {
  let offset=offsets[i];
  let sample=vec2<u32>(vec2<i32>(at)+offset);
  let dark=dot(vec2<f32>(offset),normal)<edge;
  let luma=source_code(0u,sample.x,sample.y);
  let signed=select(luma-half,half-luma,dark);
  support=min(support,smoothstep(0.0,0.18*range,signed));
  if support==0.0 {return strength*sharpen;}
 }
 let coverage=edge_coverage(-edge,major,min(axis.x,axis.y));
 let shift=mix(low,high,coverage)-center;
 return strength*clamp(mix(sharpen,shift,hard*separation*support),low-center,high-center);
}
fn anime_luma(x:u32,y:u32,size:vec2<u32>,lo:vec2<u32>,hi:vec2<u32>,maximum:f32,code_step:f32)->f32 {
 let source=source_code(0u,x,y);
 if any(vec2(x,y)<lo)||any(vec2(x,y)>hi) {return source/maximum;}
 let la=vec2(max(lo.x,max(x,1u)-1u),y);
 let ra=vec2(min(x+1u,hi.x),y);
 let ua=vec2(x,max(lo.y,max(y,1u)-1u));
 let da=vec2(x,min(y+1u,hi.y));
 let left=source_code(0u,la.x,la.y);
 let right=source_code(0u,ra.x,ra.y);
 let up=source_code(0u,ua.x,ua.y);
 let down=source_code(0u,da.x,da.y);
 let dx=abs(right-left);
 let dy=abs(down-up);
 let major=max(dx,dy);
 let compression=bitcast<f32>(params[305u]);
 let delta=anime_luma_delta(vec2(x,y),size,maximum,source);
 let neighbor=vec4(left,right,up,down);
 let weight=max(vec4(0.0),vec4(1.0)-abs(neighbor-source)/(12.0*code_step));
 let changes=vec4(anime_luma_delta(la,size,maximum,left),anime_luma_delta(ra,size,maximum,right),
                  anime_luma_delta(ua,size,maximum,up),anime_luma_delta(da,size,maximum,down));
 let mean=(delta+dot(weight,changes))/(1.0+dot(weight,vec4(1.0)));
 let structure=smoothstep(3.0*code_step,12.0*code_step,major);
 let amount=mix(0.12,mix(0.51,1.25,compression),structure);
 let limit=mix(4.0,18.0,compression)*code_step;
 // Subtracting the local bias must not draw an outline the network never predicted.
 let correction=sign(delta)*clamp(sign(delta)*(delta-0.85*mean)*amount,0.0,min(abs(delta),limit));
 var contour=0.0;
 if major>=12.0*code_step {
  let top=vec3(source_code(0u,la.x,ua.y),up,source_code(0u,ra.x,ua.y));
  let bottom=vec3(source_code(0u,la.x,da.y),down,source_code(0u,ra.x,da.y));
  contour=anime_contour(top,vec3(left,source,right),bottom,code_step,compression,vec2(x,y),lo,hi)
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
  let code_step=f32(1u<<(params[8u]-8u));
  let lo=vec2(params[2u],params[3u]);
  let hi=lo+vec2(params[4u],params[5u])-vec2(1u);
  restored[luma]=pack2x16unorm(vec2(anime_luma(x,at.y,size,lo,hi,maximum,code_step),anime_luma(second,at.y,size,lo,hi,maximum,code_step)));
 } else {
  restored[luma]=pack2x16unorm(vec2(nn_pick(0u,x,at.y,size),nn_pick(0u,second,at.y,size)));
 }
 let chroma=(size+vec2(1u))/2u;
 if all(at<chroma) {
  let uv=base+params[41u]+at.y*params[40u]+at.x;
  if preserve {
   restored[uv]=pack2x16unorm(vec2(nn_code(1u,at.x,at.y),nn_code(2u,at.x,at.y)));
  } else {
   // Chroma returns to the source grid: the co-sited column and the mean of two rows.
   let y0=at.y*2u;let y1=min(y0+1u,size.y-1u);
   let cb=0.5*(nn_pick(1u,x,y0,size)+nn_pick(1u,x,y1,size));
   let cr=0.5*(nn_pick(2u,x,y0,size)+nn_pick(2u,x,y1,size));
   restored[uv]=pack2x16unorm(vec2(cb,cr));
  }
 }
}
