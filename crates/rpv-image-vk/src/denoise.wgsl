// Noise reducer stages, appended to the production shader only for modes 11 (noise
// reducer), 12 (contour cleanup that hands its picture to a later stage) and 17 (grain
// guard). The text of every other mode is untouched. Matches restore/denoise.rs and
// restore/guard.rs.
// Stage inputs: params[838] bit 3 cleanup region, bit 4 contour region, bit 5 contour ran,
// bit 6 noise reducer region, bit 7 noise reducer ran. Words 296..303 hold the guard floor.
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
fn guard_weight(d:i32)->f32 {
 let a=abs(d);
 if a==0 {return 1.0;}
 if a==1 {return 0.8007374029168081;}
 if a==2 {return 0.4111122905071873;}
 return 0.1353352832366127;
}
fn guard_level(brightness:f32)->f32 {
 let at=clamp((brightness-16.0)/32.0,0.0,7.0);
 let low=min(u32(floor(at)),6u);
 let t=at-f32(low);
 return 1.5*(bitcast<f32>(params[296u+low])*(1.0-t)+bitcast<f32>(params[297u+low])*t);
}
fn restore_guard(at:vec2<u32>,size:vec2<u32>)->f32 {
 let maximum=f32((1u<<params[8u])-1u);
 let scale=f32(1u<<(params[8u]-8u));
 let high=vec2<i32>(size)-vec2(1);let origin=vec2<i32>(at);
 let centre=source_code(0u,at.x,at.y);
 var low=0.0;var total=0.0;var sum=0.0;var square=0.0;
 for(var dy=-3;dy<=3;dy++) {
  for(var dx=-3;dx<=3;dx++) {
   let pos=vec2<u32>(clamp(origin+vec2(dx,dy),vec2(0),high));
   let value=source_code(0u,pos.x,pos.y);
   let k=guard_weight(dx)*guard_weight(dy);
   low+=k*(guard_prev(0u,pos.x,pos.y)-value);total+=k;
   if abs(dx)<=2&&abs(dy)<=2 {
    // Shifted by the centre so the variance does not cancel two large numbers.
    let d=(value-centre)/scale;sum+=d;square+=d*d;
   }
  }
 }
 low=low/total;
 let mean=sum/25.0;
 let energy=max(square/25.0-mean*mean,0.0);
 let level=guard_level(centre/scale+mean);
 var weight=1.0;
 if level!=0.0 {
  if energy<=level*level {weight=0.0;} else {weight=(energy-level*level)/energy;}
 }
 let change=guard_prev(0u,at.x,at.y)-centre;
 return clamp(centre+low+weight*(change-low),0.0,maximum)/maximum;
}
fn restore_extra_planes(at:vec2<u32>) {
 let size=vec2(params[0u],params[1u]);let x=at.x*2u;
 let second=vec2(min(x+1u,size.x-1u),at.y);
 let maximum=f32((1u<<params[8u])-1u);
 var base=0u;var a=0.0;var b=0.0;
 if dispatch.mode==17u {
  base=region_base(4u);
  a=restore_guard(vec2(x,at.y),size);
  b=restore_guard(second,size);
 } else if dispatch.mode==12u {
  base=region_base(16u);
  a=restore_dering(vec2(x,at.y),size);
  b=restore_dering(second,size);
 } else {
  base=region_base(64u);
  a=restore_denoise(vec2(x,at.y),size);
  b=restore_denoise(second,size);
 }
 restored[base+at.y*params[40u]+at.x]=pack2x16unorm(vec2(a,b));
 let chroma=(size+vec2(1u))/2u;
 if all(at<chroma) {
  var cb=0.0;var cr=0.0;
  if dispatch.mode==17u {cb=guard_prev(1u,at.x,at.y)/maximum;cr=guard_prev(2u,at.x,at.y)/maximum;}
  else if dispatch.mode==12u {cb=dering_source(1u,at.x,at.y)/maximum;cr=dering_source(2u,at.x,at.y)/maximum;}
  else {cb=denoise_source(1u,at.x,at.y)/maximum;cr=denoise_source(2u,at.x,at.y)/maximum;}
  restored[base+params[41u]+at.y*params[40u]+at.x]=pack2x16unorm(vec2(cb,cr));
 }
}
