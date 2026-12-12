// The 2x network's conversion, taking the place of the edge stage's mode 14 in the one build that
// has the edge module and the neural module together. The network's picture (Y, Cb, Cr at twice
// the source extent, activation layout) is converted exactly as edge_convert converts its own;
// the measured grain goes through the edge stage's route (edge_grain) at the enlarged size.
fn neural_convert(at:vec2<u32>) {
 let size=vec2(params[0u],params[1u]);
 // The visible window of the source sits at (params[2], params[3]); twice that in the network's.
 let place=at+2u*vec2(params[2u],params[3u]);
 let i=(place.y*size.x*2u+place.x)*4u;
 let top=f32((1u<<params[8u])-1u);
 var samples=mat3x2(wide(clamp(nn_out[i],0.0,1.0)*top),wide(clamp(nn_out[i+1u],0.0,1.0)*top),wide(clamp(nn_out[i+2u],0.0,1.0)*top));
 if params[836u]!=0u {
  for(var plane=0;plane<3;plane++) {
   let original=samples[plane].x+samples[plane].y;
   samples[plane]=wide_add(samples[plane],wide(edge_grain(plane,at,original)));
  }
 }
 parameter_base=128u;let rgb=wide_color_decode(wide_matrix(samples));
 var destination_at=at;
 if params[4u]==params[6u]&&params[5u]==params[7u] {
  destination_at+=vec2<u32>(params[45u],params[46u]);
  textureStore(destination,vec2<i32>(destination_at),linear_store(rgb));
 } else {
  textureStore(destination,vec2<i32>(destination_at),wide_pack(rgb));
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
 let i=(place.y*size.x*2u+place.x)*4u;
 let top=f32((1u<<params[8u])-1u);
 var samples=mat3x2(wide(clamp(nn_out[i],0.0,1.0)*top),wide(clamp(nn_out[i+1u],0.0,1.0)*top),wide(clamp(nn_out[i+2u],0.0,1.0)*top));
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
 let levels=f32((1u<<params[15u])-1u);var noise=0.0;if params[14u]!=0u{noise=noise_lsb(noise_hash(at.x,at.y,params[11u],params[12u]));}
 out=clamp(floor(out*levels+noise+0.5),vec3(0.0),vec3(levels))/levels;
 textureStore(destination,vec2<i32>(at),vec4<f32>(out,1.0));
}
