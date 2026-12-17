// AV1 7.18.3, direct planar STORAGE_IMAGE synthesis on compute queue.
@group(0) @binding(0) var<storage,read> p:array<i32>;
@group(0) @binding(1) var<storage,read> s:array<i32>;
@group(0) @binding(2) var ly:texture_2d<f32>;
@group(0) @binding(3) var uv:texture_2d<f32>;
@group(0) @binding(4) var out_y:texture_storage_2d<OUT_Y_FMT,write>;
@group(0) @binding(5) var out_uv:texture_storage_2d<OUT_UV_FMT,write>;
GRAIN_MATH_CORE
fn store_luma_val(pos:vec2<i32>,orig:i32){
 let v=apply_luma_sample(orig,pos.x,pos.y);
 let f=select(f32(u32(v)<<6u)/65535.0,f32(v)/255.0,p[2]==8);
 textureStore(out_y,pos,vec4<f32>(f,0.0,0.0,1.0));
}
@compute @workgroup_size(16,8)
fn main_storage(@builtin(global_invocation_id) id:vec3<u32>){
 let cx=i32(id.x);
 let cy=i32(id.y);
 let w=p[0];
 let h=p[1];
 let cw=(w+1)>>1u;
 let ch=(h+1)>>1u;
 if(cx>=cw || cy>=ch){return;}
 let lx=cx*2;
 let ly_y=cy*2;
 let has_x1=(lx+1)<w;
 let has_y1=(ly_y+1)<h;
 let l00=luma(lx,ly_y);
 let l10=select(l00,luma(lx+1,ly_y),has_x1);
 store_luma_val(vec2<i32>(lx,ly_y),l00);
 if(has_x1){store_luma_val(vec2<i32>(lx+1,ly_y),l10);}
 if(has_y1){
  store_luma_val(vec2<i32>(lx,ly_y+1),luma(lx,ly_y+1));
  if(has_x1){store_luma_val(vec2<i32>(lx+1,ly_y+1),luma(lx+1,ly_y+1));}
 }
 let v=textureLoad(uv,vec2<i32>(cx,cy),0);
 let orig0=select(i32(round(v.x*65535.0))>>6,i32(round(v.x*255.0)),p[2]==8);
 let orig1=select(i32(round(v.y*65535.0))>>6,i32(round(v.y*255.0)),p[2]==8);
 let need_cb=p[13]!=0 || p[10]!=0;
 let need_cr=p[14]!=0 || p[10]!=0;
 var c0=orig0;
 var c1=orig1;
 if(need_cb || need_cr){
  let avg=round2(l00+l10,1);
  if(need_cb){c0=apply_chroma_sample(1,orig0,avg,cx,cy);}
  if(need_cr){c1=apply_chroma_sample(2,orig1,avg,cx,cy);}
 }
 let inv=select(65535.0,255.0,p[2]==8);
 let shift_u=select(6u,0u,p[2]==8);
 let f0=f32(u32(c0)<<shift_u)/inv;
 let f1=f32(u32(c1)<<shift_u)/inv;
 textureStore(out_uv,vec2<i32>(cx,cy),vec4<f32>(f0,f1,0.0,1.0));
}
