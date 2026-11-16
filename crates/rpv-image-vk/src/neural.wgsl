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
// Chroma returns to the source grid: the co-sited (even) column, the mean of the two rows the
// sample sits between.
fn neural_post(at:vec2<u32>) {
 let size=vec2(params[0u],params[1u]);let x=at.x*2u;
 let second=min(x+1u,size.x-1u);let base=region_base(8u);
 restored[base+at.y*params[40u]+at.x]=pack2x16unorm(vec2(nn_pick(0u,x,at.y,size),nn_pick(0u,second,at.y,size)));
 let chroma=(size+vec2(1u))/2u;
 if all(at<chroma) {
  let y0=min(at.y*2u,size.y-1u);let y1=min(at.y*2u+1u,size.y-1u);
  let cb=0.5*(nn_pick(1u,x,y0,size)+nn_pick(1u,x,y1,size));
  let cr=0.5*(nn_pick(2u,x,y0,size)+nn_pick(2u,x,y1,size));
  restored[base+params[41u]+at.y*params[40u]+at.x]=pack2x16unorm(vec2(cb,cr));
 }
}
