// AV1 7.18.3, integer synthesis; references are sampled before grain is applied.
@group(0) @binding(0) var<storage,read> p:array<i32>;
@group(0) @binding(1) var<storage,read_write> s:array<i32>;
@group(0) @binding(2) var<storage,read_write> out:array<u32>;
@group(0) @binding(3) var ly:texture_2d<f32>;
@group(0) @binding(4) var uv:texture_2d<f32>;
fn round2(v:i32,n:i32)->i32 { if(n==0){return v;}return (v+(1<<(u32(n)-1u)))>>u32(n); }
fn random(r:ptr<function,u32>,bits:u32)->u32 {
 let v=*r;*r=(v>>1u)|(((v^(v>>1u)^(v>>3u)^(v>>12u))&1u)<<15u);
 return (*r>>(16u-bits))&((1u<<bits)-1u);
}
fn clipgrain(v:i32)->i32 {let c=128<<(u32(p[2])-8u);return clamp(v,-c,c-1);}
fn base(plane:i32)->i32 {return select(select(7680,6000,plane==1),0,plane==0);}
fn gw(plane:i32)->i32{return select(44,82,plane==0);}
fn templ(plane:i32,x:i32,y:i32)->i32{return s[u32(base(plane)+y*gw(plane)+x)];}
@compute @workgroup_size(1)
fn prepare(){
 var r=u32(p[3]);let shift=12-p[2]+p[6];
 for(var plane=0;plane<3;plane++){
  let width=gw(plane);let height=select(38,73,plane==0);
  if(plane==1){r=u32(p[3])^0xb524u;}if(plane==2){r=u32(p[3])^0x49d8u;}
  for(var y=0;y<height;y++){for(var x=0;x<width;x++){
   var g=0;if(p[12+plane]>0 || (plane>0 && p[10]!=0)){g=GAUSSIAN[random(&r,11u)];}
   s[u32(base(plane)+y*width+x)]=round2(g,shift);
  }}
  // The luma template is complete before the chroma correlation is evaluated.
  for(var y=3;y<height;y++){for(var x=3;x<width-3;x++){
   var sum=0;var pos=0;
   for(var dy=-p[4];dy<=0;dy++){for(var dx=-p[4];dx<=p[4];dx++){
    let coeff=p[select(select(81,56,plane==1),32,plane==0)+pos];
    if(dy==0 && dx==0){
     if(plane>0 && p[12]>0){let lx=(x-3)*2+3;let yy=(y-3)*2+3;
      let l=round2(templ(0,lx,yy)+templ(0,lx+1,yy)+templ(0,lx,yy+1)+templ(0,lx+1,yy+1),2);
      sum+=l*coeff;
     }break;
    }
    sum+=templ(plane,x+dx,y+dy)*coeff;pos++;
   }}
   let at=u32(base(plane)+y*width+x);s[at]=clipgrain(s[at]+round2(sum,p[5]));
  }}
 }
 for(var plane=0;plane<3;plane++){
  let source=select(plane,0,plane>0 && p[10]!=0);
  let n=p[12+source];let points=select(select(160,140,source==1),112,source==0);
  for(var x=0;x<256;x++){
   var v=0;
   if(n>0){v=p[points+1];
    for(var i=0;i<n-1;i++){
     let ax=p[points+i*2];let bx=p[points+i*2+2];
     if(x>=ax && x<bx){let delta=(p[points+i*2+3]-p[points+i*2+1])*((65536+((bx-ax)>>1))/(bx-ax));v=p[points+i*2+1]+(( (x-ax)*delta+32768)>>16);}
    }
    if(x>=p[points+(n-1)*2]){v=p[points+(n-1)*2+1];}
   }
   s[u32(9400+plane*256+x)]=v;
  }
 }
 for(var row=0;row<p[21];row++){
  r=u32(p[3])^(u32((row*37+178)&255)<<8u)^u32((row*173+105)&255);
  for(var col=0;col<p[22];col++){s[u32(10200+row*p[22]+col)]=i32(random(&r,8u));}
 }
}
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
fn sample(plane:i32,x:i32,y:i32)->i32{
 var orig=0;if(plane==0){orig=luma(x,y);}else{let v=textureLoad(uv,vec2<i32>(x,y),0);let c=select(v.y,v.x,plane==1);orig=select(i32(round(c*65535.0))>>6,i32(round(c*255.0)),p[2]==8);}
 if(p[12+plane]==0 && (plane==0 || p[10]==0)){return orig;}
 let shift=p[2]-8;let maxval=(256<<u32(shift))-1;var merged=orig;
 if(plane>0){let avg=round2(luma(x*2,y*2)+luma(min(x*2+1,p[0]-1),y*2),1);
  if(p[10]!=0){merged=avg;}else{let at=select(18,15,plane==1);let combined=avg*(p[at+1]-128)+orig*(p[at]-128);merged=clamp((combined>>6)+((p[at+2]-256)<<u32(shift)),0,maxval);}
 }
 var lo=0;var hi=maxval;if(p[9]!=0){lo=16<<u32(shift);hi=select(240,235,plane==0 || p[11]==0)<<u32(shift);}
 return clamp(orig+round2(scale(plane,merged)*noise(plane,x,y),p[7]),lo,hi);
}
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id:vec3<u32>){
 let start=(id.x+id.y*16384u)*4u;if(start>=u32(p[24])){return;}
 let bytes=select(2u,1u,p[2]==8);var word=0u;
 for(var i=0u;i<4u;i+=bytes){let at=start+i;var value=0;
  if(at<u32(p[0]*p[1])*bytes){let index=at/bytes;value=sample(0,i32(index%u32(p[0])),i32(index/u32(p[0])));}
  else if(at>=u32(p[23]) && at<u32(p[24])){let index=(at-u32(p[23]))/bytes;let cw=u32((p[0]+1)/2);value=sample(i32(index%2u)+1,i32((index/2u)%cw),i32(index/(cw*2u)));}
  let packed=select(u32(value)<<6u,u32(value),bytes==1u);word|=packed<<(i*8u);
 }out[id.x+id.y*16384u]=word;
}
