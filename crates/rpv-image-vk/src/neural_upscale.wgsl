// The 2x network's conversion, taking the place of the edge stage's mode 14 in the one build that
// has the edge module and the neural module together. The network's picture (Y, Cb, Cr at twice
// the source extent, activation layout) is converted exactly as edge_convert converts its own;
// the measured grain goes through the edge stage's route (edge_grain) at the enlarged size.
fn neural_convert_pixel_sig(src_at:vec2<u32>)->mat3x2<f32> {
 let size=vec2(params[0u],params[1u]);
 // The visible window of the source sits at (params[2], params[3]); twice that in the network's.
 let place=src_at+2u*vec2(params[2u],params[3u]);
 let i=place.y*size.x*2u+place.x;
 let top=f32((1u<<params[8u])-1u);
 let nn=clamp(nn_out[i].xyz,vec3<f32>(0.0),vec3<f32>(1.0))*top;
 var samples=mat3x2(wide(nn.x),wide(nn.y),wide(nn.z));
 if params[836u]!=0u {
  for(var plane=0;plane<3;plane++) {
   let original=samples[plane].x+samples[plane].y;
   samples[plane]=wide_add(samples[plane],wide(edge_grain(plane,src_at,original)));
  }
 }
 parameter_base=128u;
 return wide_matrix(samples);
}
fn neural_convert_pixel_wide(src_at:vec2<u32>)->mat3x2<f32> {
 return wide_color_decode(neural_convert_pixel_sig(src_at));
}
fn neural_convert(at:vec2<u32>) {
 let sig=neural_convert_pixel_sig(at);
 var destination_at=at;
 if params[4u]==params[6u]&&params[5u]==params[7u] {
  destination_at+=vec2<u32>(params[45u],params[46u]);
  textureStore(destination,vec2<i32>(destination_at),linear_store(wide_color_decode(sig)));
 } else if params[16u]!=0u {
  textureStore(destination,vec2<i32>(destination_at),polar_source_store(sig));
 } else {
  textureStore(destination,vec2<i32>(destination_at),wide_pack(wide_color_decode(sig)));
 }
}
fn neural_convert_encode(at:vec2<u32>) {
 let origin=vec2<u32>(params[45u],params[46u]);
 if at.x<origin.x||at.y<origin.y||at.x-origin.x>=params[6u]||at.y-origin.y>=params[7u] {
  textureStore(destination,vec2<i32>(at),vec4<f32>(0.0,0.0,0.0,1.0));return;
 }
 let pic_at=at-origin;
 let size=vec2(params[0u],params[1u]);
 let place=pic_at+2u*vec2(params[2u],params[3u]);
 let i=place.y*size.x*2u+place.x;
 let top=f32((1u<<params[8u])-1u);
 let nn=clamp(nn_out[i].xyz,vec3<f32>(0.0),vec3<f32>(1.0))*top;
 var samples=mat3x2(wide(nn.x),wide(nn.y),wide(nn.z));
 if params[836u]!=0u {
  for(var plane=0;plane<3;plane++) {
   let original=samples[plane].x+samples[plane].y;
   samples[plane]=wide_add(samples[plane],wide(edge_grain(plane,pic_at,original)));
  }
 }
 parameter_base=128u;
 let sig=wide_matrix(samples);
 var out=vec3<f32>(0.0);
 if params[315u]!=0u {
  let s=clamp(vec3<f32>(sig[0u].x,sig[1u].x,sig[2u].x),vec3<f32>(0.0),vec3<f32>(bitcast<f32>(params[318u])));
  out=clamp(fma(s,vec3<f32>(bitcast<f32>(params[316u])),vec3<f32>(bitcast<f32>(params[317u]))),vec3<f32>(0.0),vec3<f32>(1.0));
 } else {
  let rgb=wide_color_decode(sig);
  let clamped=clamp(vec3<f32>(rgb[0u].x,rgb[1u].x,rgb[2u].x),vec3(0.0),vec3(bitcast<f32>(params[197u])));
  parameter_base=256u;
  out=clamp(color_encode_rgb_precomputed(clamped,bitcast<f32>(params[313u]),bitcast<f32>(params[314u])),vec3(0.0),vec3(1.0));
 }
 let levels=f32((1u<<params[15u])-1u);var noise=0.0;if params[14u]!=0u{noise=noise_lsb(noise_hash(at.x,at.y,dispatch.dither_lo,dispatch.dither_hi));}
 out=clamp(floor(out*levels+noise+0.5),vec3(0.0),vec3(levels))/levels;
 textureStore(destination,vec2<i32>(at),vec4<f32>(out,1.0));
}
fn neural_convert_scale_h_preload(gid:vec2<u32>,local:u32) {
 let table=params[32u];
 let wg_x=(gid.x/16u)*16u;let wg_y=(gid.y/8u)*8u;
 if local==0u {
  var low=0xffffffffu;var high=0u;
  let last=min(wg_x+15u,dispatch.width-1u);
  for(var idx=wg_x;idx<=last;idx++) {
   let row=table+8u+4u*idx;let start=table+tables[row];
   low=min(low,min(tables[row+2u],tables[row+3u]));
   high=max(high,max(tables[row+2u],tables[row+3u]));
   for(var k=0u;k<tables[row+1u];k++) {
    let src_i=tables[start+2u*k];low=min(low,src_i);high=max(high,src_i);
   }
  }
  tile_bounds=vec2(low,high);
 }
 workgroupBarrier();
 let low=tile_bounds.x;let span=tile_bounds.y-low+1u;
 if span<=48u {
  let y_max=params[5u]-1u;
  for(var i=local;i<span*8u;i+=128u) {
   let x=low+i%span;let y=min(wg_y+i/span,y_max);
   scale_tile[i]=wide_pack(neural_convert_pixel_wide(vec2(x,y)));
  }
 }
 workgroupBarrier();
}
fn neural_convert_scale_h_sample(at:vec2<u32>,idx:u32)->vec4<f32> {
 let low=tile_bounds.x;let span=tile_bounds.y-low+1u;
 if span<=48u {return scale_tile[(at.y%8u)*span+(idx-low)];}
 return wide_pack(neural_convert_pixel_wide(vec2(idx,at.y)));
}
fn neural_convert_scale_h(at:vec2<u32>) {
 let table=params[32u];let row=table+8u+4u*at.x;let start=table+tables[row];var sum=mat3x2<f32>();
 let antiring=bitcast<f32>(tables[table+6u]);
 let ia=tables[row+2u];let ib=tables[row+3u];
 var raw_a=vec4<f32>(0.0);var raw_b=vec4<f32>(0.0);var have_a=false;var have_b=false;
 for(var k=0u;k<tables[row+1u];k++) {
  let t=start+2u*k;let idx=tables[t];let raw_px=neural_convert_scale_h_sample(at,idx);
  if idx==ia {raw_a=raw_px;have_a=true;}
  if idx==ib {raw_b=raw_px;have_b=true;}
  let pixel=wide_unpack(raw_px);let weight=wide_weight(table,t);
  for(var c=0u;c<3u;c++){sum[c]=wide_add(sum[c],wide_mul(pixel[c],weight));}
 }
 if antiring!=0.0 {
  if !have_a {raw_a=neural_convert_scale_h_sample(at,ia);}
  if !have_b {raw_b=neural_convert_scale_h_sample(at,ib);}
  let a=wide_unpack(raw_a);let b=wide_unpack(raw_b);
  for(var c=0u;c<3u;c++){sum[c]=wide_antiring(sum[c],a[c],b[c],antiring);}
 }
 if params[5u]==params[7u] {
  let dst_at=at+vec2<u32>(params[45u],params[46u]);
  textureStore(destination,vec2<i32>(dst_at),linear_store(sum));
  return;
 }
 textureStore(destination,vec2<i32>(at),wide_pack(sum));
}
