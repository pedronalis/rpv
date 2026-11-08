@group(0) @binding(0) var<storage, read> p:array<u32>;
@group(0) @binding(1) var<storage, read> source:array<u32>;
@group(0) @binding(2) var<storage, read_write> output:array<u32>;
fn value(i:u32)->f32 {return bitcast<f32>(source[i]);}
fn byte_at(i:u32)->u32 {return (source[i/4u]>>((i%4u)*8u))&255u;}
fn filter_sample(index:u32)->f32 {
 let x=index%p[3];let y=index/p[3];let vertical=p[5]!=0u;
 let row=select(x,y,vertical);let header=8u+4u*row;
 let offset=p[header];let length=p[header+1u];
 var sum=0.0;
 for(var tap=0u;tap<length;tap++) {
  let t=offset+tap*2u;let src=p[t];
  let i=select(y*p[2]+src,src*p[2]+x,vertical);
  sum+=value(i)*bitcast<f32>(p[t+1u]);
 }
 let ia=select(y*p[2]+p[header+2u],p[header+2u]*p[2]+x,vertical);
 let ib=select(y*p[2]+p[header+3u],p[header+3u]*p[2]+x,vertical);
 let a=value(ia);let b=value(ib);let anti=bitcast<f32>(p[6]);
 return sum*(1.0-anti)+clamp(sum,min(a,b),max(a,b))*anti;
}
fn unpack_sample(i:u32)->f32 {
 let address=p[3]+(i/p[2])*p[4]+(i%p[2])*p[5];var code=byte_at(address);
 if p[6]==2u {code|=byte_at(address+1u)<<8u;}
 return f32(code>>p[7]);
}
fn matrix_sample(i:u32)->f32 {
 let k=i%3u;let base=i-k;let ycode=value(base);let u=value(base+1u);let v=value(base+2u);
 let shift=f32(1u<<(p[4]-8u));let maxcode=f32((1u<<p[4])-1u);let full=p[3]!=0u;
 if p[2]==0u {return select((value(i)-16.0*shift)/(219.0*shift),value(i)/maxcode,full);}
 let y=select((ycode-16.0*shift)/(219.0*shift),ycode/maxcode,full);
 let cb=(u-128.0*shift)/select(224.0*shift,maxcode,full);
 let cr=(v-128.0*shift)/select(224.0*shift,maxcode,full);
 var kr=0.299;var kb=0.114;
 if p[2]==1u {kr=0.2126;kb=0.0722;}else if p[2]==9u {kr=0.2627;kb=0.0593;}
 if k==0u {return y+2.0*(1.0-kr)*cr;}
 if k==1u {return y-2.0*(kb*(1.0-kb)*cb+kr*(1.0-kr)*cr)/(1.0-kr-kb);}
 return y+2.0*(1.0-kb)*cb;
}
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid:vec3<u32>, @builtin(num_workgroups) groups:vec3<u32>) {
 let i=gid.y*groups.x*64u+gid.x;if i>=p[1] {return;}
 var result=0.0;
 switch p[0] {
  case 0u:{result=filter_sample(i);}
  case 1u:{result=unpack_sample(i);}
  case 2u:{result=matrix_sample(i);}
  default:{return;}
 }
 output[i]=bitcast<u32>(result);
}
