fn scale_tiled()->bool {return false;}
// The preload caches (first source sample, span) per invocation for all of its taps.
var<private> scale_tile_range:vec2<u32>;
fn scale_group_range(table:u32,first:u32)->vec2<u32> {
 let header=table+tables[table+7u]+8u+4u*first;
 let low=tables[header];
 return vec2(low,tables[header+1u]-low+1u);
}
fn scale_preload(gid:vec2<u32>,local:u32,vertical:bool) {
 if scale_tiled() {
  let table=params[select(32u,33u,vertical)];
  let wg_x=select((gid.x/16u)*16u,(gid.x/8u)*8u,vertical);
  let wg_y=select((gid.y/8u)*8u,(gid.y/16u)*16u,vertical);
  scale_tile_range=scale_group_range(table,select(wg_x,wg_y,vertical));
  let low=scale_tile_range.x;let span=scale_tile_range.y;
  if span<=48u {
   if !vertical {
    let y_max=params[5u]-1u;
    for(var i=local;i<span*8u;i+=128u) {
     let x=low+i%span;let y=min(wg_y+i/span,y_max);
     scale_tile[i]=textureLoad(rgb_input,vec2<i32>(i32(x),i32(y)),0);
    }
   } else {
    let x_max=dispatch.width-1u;
    for(var i=local;i<span*8u;i+=128u) {
     let x=min(wg_x+i%8u,x_max);let y=low+i/8u;
     scale_tile[i]=textureLoad(rgb_input,vec2<i32>(i32(x),i32(y)),0);
    }
   }
  }
 }
 workgroupBarrier();
}
fn scale_sample(at:vec2<u32>,idx:u32,vertical:bool)->vec4<f32> {
 if scale_tiled() {
  let low=scale_tile_range.x;let span=scale_tile_range.y;
  if span<=48u {
   if !vertical {return scale_tile[(at.y%8u)*span+(idx-low)];}
   return scale_tile[(idx-low)*8u+(at.x%8u)];
  }
 }
 let xy=select(vec2(idx,at.y),vec2(at.x,idx),vertical);
 return textureLoad(rgb_input,vec2<i32>(xy),0);
}
