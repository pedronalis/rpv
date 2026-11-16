// Edge-directed 2x luma stage, appended to the production shader only for modes 13 (luma
// to a plane twice as wide and tall) and 14 (conversion of that plane plus polar chroma).
// The text of every other mode is untouched. Matches rpv_image::edi::edi_2x, which works
// in eight-bit code units: the stage divides source codes by 2^(depth-8) and back.
// params[839] is the word offset of the weights block in `tables`: 0..3 strength and
// coherence thresholds, 4 word offset of the plane in `restored`, 8.. the weights.
fn edge_scale()->f32 {return f32(1u<<(params[8u]-8u));}
fn edge_code(p:vec2<i32>,size:vec2<i32>)->f32 {
 let q=vec2<u32>(clamp(p,vec2(0),size-vec2(1)))+vec2(params[2u],params[3u]);
 return sample_code(0u,q.x,q.y)/edge_scale();
}
fn edge_tensor(p:vec2<i32>,size:vec2<i32>)->vec3<f32> {
 let q=clamp(p,vec2(0),size-vec2(1));
 let gx=0.5*(edge_code(q+vec2(1,0),size)-edge_code(q-vec2(1,0),size));
 let gy=0.5*(edge_code(q+vec2(0,1),size)-edge_code(q-vec2(0,1),size));
 return vec3(gx*gx,gx*gy,gy*gy);
}
fn edge_bucket(p:vec2<i32>,size:vec2<i32>)->u32 {
 var t=vec3<f32>(0.0);var z=0.0;
 for(var d=-2;d<=2;d++) {z+=exp(-0.5*f32(d*d));}
 for(var j=-2;j<=2;j++) {
  for(var i=-2;i<=2;i++) {t+=exp(-0.5*f32(i*i+j*j))/(z*z)*edge_tensor(p+vec2(i,j),size);}
 }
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
 return (angle*3u+strength)*3u+coherence;
}
fn edge_word(i:u32)->f32 {return bitcast<f32>(tables[params[839u]+i]);}
fn edge_luma(at:vec2<u32>) {
 let size=vec2<i32>(i32(dispatch.width),i32(dispatch.height));
 let p=vec2<i32>(at);
 var window:array<f32,49>;
 var sum=0.0;
 for(var i=0;i<49;i++) {let v=edge_code(p+vec2(i%7-3,i/7-3),size);window[i]=v;sum+=v;}
 let mean=sum/49.0;
 var lo=1.0e9;var hi=-1.0e9;
 for(var dy=2;dy<=4;dy++) {for(var dx=2;dx<=4;dx++) {lo=min(lo,window[dy*7+dx]);hi=max(hi,window[dy*7+dx]);}}
 let weights=params[839u]+8u+edge_bucket(p,size)*196u;
 var out=vec4<f32>(0.0);
 for(var o=0u;o<4u;o++) {
  var acc=0.0;
  for(var k=0u;k<49u;k++) {acc+=(window[k]-mean)*bitcast<f32>(tables[weights+o*49u+k]);}
  out[o]=clamp(acc+mean,lo,hi)/255.0;
 }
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
fn edge_convert(at:vec2<u32>) {
 let width=dispatch.width/2u;
 let word=restored[tables[params[839u]+4u]+at.y*width+at.x/2u];
 let luma=unpack2x16unorm(word)[at.x%2u]*255.0*edge_scale();
 let source=vec2<u32>(at.x/2u+params[2u],at.y/2u+params[3u]);
 let place=vec2<f32>(at)*0.5-vec2(0.25)+vec2<f32>(f32(params[2u]),f32(params[3u]));
 let uv=edge_uv(place);
 var samples=mat3x2(wide(luma),wide(uv.x),wide(uv.y));
 if params[836u]!=0u {
  for(var plane=0;plane<3;plane++) {
   let original=samples[plane].x+samples[plane].y;
   samples[plane]=wide_add(samples[plane],wide(measured_grain(plane,source,original)));
  }
 }
 parameter_base=128u;let rgb=wide_color_decode(wide_matrix(samples));
 var destination_at=at;
 if params[4u]==params[6u]&&params[5u]==params[7u] {destination_at+=vec2<u32>(params[45u],params[46u]);}
 textureStore(destination,vec2<i32>(destination_at),wide_pack(rgb));
}
