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
 if params[4u]==params[6u]&&params[5u]==params[7u] {destination_at+=vec2<u32>(params[45u],params[46u]);}
 textureStore(destination,vec2<i32>(destination_at),wide_pack(rgb));
}
