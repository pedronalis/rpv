// AV1 7.18.3, integer synthesis; references are sampled before grain is applied.
@group(0) @binding(0) var<storage,read> p:array<i32>;
@group(0) @binding(1) var<storage,read> s:array<i32>;
@group(0) @binding(2) var<storage,read_write> out:array<u32>;
@group(0) @binding(3) var ly:texture_2d<f32>;
@group(0) @binding(4) var uv:texture_2d<f32>;
// --- grain-math-start ---
fn round2(v:i32,n:i32)->i32 { if(n==0){return v;}return (v+(1<<(u32(n)-1u)))>>u32(n); }
fn clipgrain(v:i32)->i32 {let c=128<<(u32(p[2])-8u);return clamp(v,-c,c-1);}
fn base(plane:i32)->i32 {return select(select(7680,6000,plane==1),0,plane==0);}
fn gw(plane:i32)->i32{return select(44,82,plane==0);}
fn templ(plane:i32,x:i32,y:i32)->i32{return s[u32(base(plane)+y*gw(plane)+x)];}
fn blockgrain(plane:i32,row:i32,col:i32,x:i32,y:i32)->i32{
 let v=s[u32(10200+row*p[22]+col)];let ox=v>>4;let oy=v&15;
 if(plane==0){return templ(plane,9+ox*2+x,9+oy*2+y);}
 return templ(plane,6+ox+x,6+oy+y);
}
fn stripe(plane:i32,row:i32,x:i32,y:i32)->i32{
 let size=select(16,32,plane==0);let col=x/size;let i=x%size;
 var g=blockgrain(plane,row,col,i,y);
 let overlap=select(1,2,plane==0);
 if(p[8]!=0 && col>0 && i<overlap){let old=blockgrain(plane,row,col-1,i+size,y);
  if(plane==0){g=select(old*17+g*27,old*27+g*17,i==0);}else{g=old*23+g*22;}
  g=clipgrain(round2(g,5));
 }return g;
}
fn noise(plane:i32,x:i32,y:i32)->i32{
 let size=select(16,32,plane==0);let row=y/size;let i=y%size;
 var g=stripe(plane,row,x,i);let overlap=select(1,2,plane==0);
 if(p[8]!=0 && row>0 && i<overlap){let old=stripe(plane,row-1,x,i+size);
  if(plane==0){g=select(old*17+g*27,old*27+g*17,i==0);}else{g=old*23+g*22;}
  g=clipgrain(round2(g,5));
 }return g;
}
fn scale(plane:i32,index:i32)->i32{
 let shift=p[2]-8;let x=index>>u32(shift);let rem=index-(x<<u32(shift));let start=s[u32(9400+plane*256+x)];
 if(shift==0 || x==255){return start;}return start+round2((s[u32(9400+plane*256+x+1)]-start)*rem,shift);
}
fn luma(x:i32,y:i32)->i32{
 let v=textureLoad(ly,vec2<i32>(x,y),0).x;
 return select(i32(round(v*65535.0))>>6,i32(round(v*255.0)),p[2]==8);
}
fn apply_luma_sample(orig:i32,x:i32,y:i32)->i32{
 if(p[12]==0){return orig;}
 let shift=p[2]-8;
 var lo=0;var hi=(256<<u32(shift))-1;
 if(p[9]!=0){lo=16<<u32(shift);hi=235<<u32(shift);}
 return clamp(orig+round2(scale(0,orig)*noise(0,x,y),p[7]),lo,hi);
}
fn apply_chroma_sample(plane:i32,orig:i32,avg:i32,x:i32,y:i32)->i32{
 if(p[12+plane]==0 && p[10]==0){return orig;}
 let shift=p[2]-8;let maxval=(256<<u32(shift))-1;var merged=orig;
 if(p[10]!=0){merged=avg;}
 else{let at=select(18,15,plane==1);let combined=avg*(p[at+1]-128)+orig*(p[at]-128);merged=clamp((combined>>6)+((p[at+2]-256)<<u32(shift)),0,maxval);}
 var lo=0;var hi=maxval;
 if(p[9]!=0){lo=16<<u32(shift);hi=select(240,235,p[11]==0)<<u32(shift);}
 return clamp(orig+round2(scale(plane,merged)*noise(plane,x,y),p[7]),lo,hi);
}
fn sample_chroma_pair(x:i32,y:i32)->vec2<i32>{
 let v=textureLoad(uv,vec2<i32>(x,y),0);
 let orig0=select(i32(round(v.x*65535.0))>>6,i32(round(v.x*255.0)),p[2]==8);
 let orig1=select(i32(round(v.y*65535.0))>>6,i32(round(v.y*255.0)),p[2]==8);
 let need_cb=p[13]!=0 || p[10]!=0;
 let need_cr=p[14]!=0 || p[10]!=0;
 if(!need_cb && !need_cr){return vec2<i32>(orig0,orig1);}
 let avg=round2(luma(x*2,y*2)+luma(min(x*2+1,p[0]-1),y*2),1);
 return vec2<i32>(apply_chroma_sample(1,orig0,avg,x,y),apply_chroma_sample(2,orig1,avg,x,y));
}
// --- grain-math-end ---
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id:vec3<u32>){
 let start=(id.x+id.y*16384u)*4u;if(start>=u32(p[24])){return;}
 let bytes=select(2u,1u,p[2]==8);
 let y_bytes=u32(p[0]*p[1])*bytes;
 let uv_offset=u32(p[23]);
 if(start>=uv_offset){
  let cw=u32((p[0]+1)/2);
  let local_byte=start-uv_offset;
  if(bytes==2u){
   let pix=local_byte>>2u;
   let pair=sample_chroma_pair(i32(pix%cw),i32(pix/cw));
   out[id.x+id.y*16384u]=(u32(pair.x)<<6u)|(u32(pair.y)<<22u);
  }else{
   let pix0=local_byte>>1u;
   let pair0=sample_chroma_pair(i32(pix0%cw),i32(pix0/cw));
   var word=u32(pair0.x)|(u32(pair0.y)<<8u);
   if(start+2u<u32(p[24])){
    let pix1=pix0+1u;
    let pair1=sample_chroma_pair(i32(pix1%cw),i32(pix1/cw));
    word|=(u32(pair1.x)<<16u)|(u32(pair1.y)<<24u);
   }
   out[id.x+id.y*16384u]=word;
  }
  return;
 }
 var word=0u;
 for(var i=0u;i<4u;i+=bytes){
  let at=start+i;
  if(at<y_bytes){
   let index=at/bytes;
   let x=i32(index%u32(p[0]));
   let y=i32(index/u32(p[0]));
   let value=apply_luma_sample(luma(x,y),x,y);
   let packed=select(u32(value)<<6u,u32(value),bytes==1u);
   word|=packed<<(i*8u);
  }
 }
 out[id.x+id.y*16384u]=word;
}
