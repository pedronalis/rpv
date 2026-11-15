// Noise reducer stages, appended to the production shader only for modes 11 (noise
// reducer) and 12 (contour cleanup that hands its picture to the noise reducer).
// The text of every other mode is untouched. Matches restore/denoise.rs.
// Stage inputs: params[838] bit 3 cleanup region, bit 4 contour region, bit 5 contour ran.
fn denoise_source(plane:u32,x:u32,y:u32)->f32 {
 if (params[838u]&32u)!=0u {return compact_code(plane,x,y,region_base(16u));}
 if clean_active() {return clean_code(plane,x,y,region_base(8u));}
 return source_code(plane,x,y);
}
fn denoise_tap(origin:vec2<i32>,high:vec2<i32>,dx:i32,dy:i32)->f32 {
 let pos=vec2<u32>(clamp(origin+vec2(dx,dy),vec2(0),high));
 return denoise_source(0u,pos.x,pos.y);
}
fn denoise_square(a:f32,b:f32)->f32 {return (a-b)*(a-b);}
fn restore_denoise(at:vec2<u32>,size:vec2<u32>)->f32 {
 let maximum=f32((1u<<params[8u])-1u);
 let scale=f32(1u<<(params[8u]-8u));
 let high=vec2<i32>(size)-vec2(1);let origin=vec2<i32>(at);
 let c00=denoise_tap(origin,high,-1,-1);let c01=denoise_tap(origin,high,0,-1);let c02=denoise_tap(origin,high,1,-1);
 let c10=denoise_tap(origin,high,-1,0);let c11=denoise_tap(origin,high,0,0);let c12=denoise_tap(origin,high,1,0);
 let c20=denoise_tap(origin,high,-1,1);let c21=denoise_tap(origin,high,0,1);let c22=denoise_tap(origin,high,1,1);
 var sum=0.0;var weights=0.0;
 for(var sy=-2;sy<=2;sy++) {
  for(var sx=-2;sx<=2;sx++) {
   let value=denoise_tap(origin,high,sx,sy);
   var d2=denoise_square(c00,denoise_tap(origin,high,sx-1,sy-1));
   d2+=denoise_square(c01,denoise_tap(origin,high,sx,sy-1));
   d2+=denoise_square(c02,denoise_tap(origin,high,sx+1,sy-1));
   d2+=denoise_square(c10,denoise_tap(origin,high,sx-1,sy));
   d2+=denoise_square(c11,value);
   d2+=denoise_square(c12,denoise_tap(origin,high,sx+1,sy));
   d2+=denoise_square(c20,denoise_tap(origin,high,sx-1,sy+1));
   d2+=denoise_square(c21,denoise_tap(origin,high,sx,sy+1));
   d2+=denoise_square(c22,denoise_tap(origin,high,sx+1,sy+1));
   let weight=exp(-d2/(9.0*scale*scale*4.0));
   sum+=weight*value;weights+=weight;
  }
 }
 let limit=2.0*scale;
 return clamp(sum/weights,c11-limit,c11+limit)/maximum;
}
fn restore_extra_planes(at:vec2<u32>) {
 let size=vec2(params[0u],params[1u]);let x=at.x*2u;
 let second=vec2(min(x+1u,size.x-1u),at.y);
 let maximum=f32((1u<<params[8u])-1u);
 var base=0u;var a=0.0;var b=0.0;
 if dispatch.mode==12u {
  base=region_base(16u);
  a=restore_dering(vec2(x,at.y),size);
  b=restore_dering(second,size);
 } else {
  base=region_base(4u);
  a=restore_denoise(vec2(x,at.y),size);
  b=restore_denoise(second,size);
 }
 restored[base+at.y*params[40u]+at.x]=pack2x16unorm(vec2(a,b));
 let chroma=(size+vec2(1u))/2u;
 if all(at<chroma) {
  var cb=0.0;var cr=0.0;
  if dispatch.mode==12u {cb=dering_source(1u,at.x,at.y)/maximum;cr=dering_source(2u,at.x,at.y)/maximum;}
  else {cb=denoise_source(1u,at.x,at.y)/maximum;cr=denoise_source(2u,at.x,at.y)/maximum;}
  restored[base+params[41u]+at.y*params[40u]+at.x]=pack2x16unorm(vec2(cb,cr));
 }
}
