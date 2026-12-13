@group(0) @binding(0) var<storage, read> p:array<u32>;
@group(0) @binding(1) var<storage, read> source:array<u32>;
@group(0) @binding(2) var<storage, read_write> output:array<atomic<u32>>;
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
fn bt2020_oetf(e:f32)->f32 {
 if e<0.018053968510807 {return 4.5*e;}
 return 1.09929682680944*pow(e,0.45)-0.09929682680944;
}
fn bt2020_oetf_inv(ep:f32)->f32 {
 if ep<0.0812428582986315 {return ep/4.5;}
 return pow((ep+0.09929682680944)/1.09929682680944,1.0/0.45);
}
fn matrix_sample(i:u32)->f32 {
 let k=i%3u;let base=i-k;let ycode=value(base);let u=value(base+1u);let v=value(base+2u);
 let shift=f32(1u<<(p[4]-8u));let maxcode=f32((1u<<p[4])-1u);let full=p[3]!=0u;
 if p[2]==0u {return select((value(i)-16.0*shift)/(219.0*shift),value(i)/maxcode,full);}
 let y=select((ycode-16.0*shift)/(219.0*shift),ycode/maxcode,full);
 let cb=(u-128.0*shift)/select(224.0*shift,maxcode,full);
 let cr=(v-128.0*shift)/select(224.0*shift,maxcode,full);
 if p[2]==8u {
  let tmp=y-cb;
  if k==0u {return tmp+cr;}
  if k==1u {return y+cb;}
  return tmp-cr;
 }
 if p[2]==10u {
  let b=y+select(1.9404,1.5816,cb>0.0)*cb;
  let r=y+select(1.7184,0.9936,cr>0.0)*cr;
  if k==0u {return r;}
  if k==2u {return b;}
  let g_lin=(bt2020_oetf_inv(y)-0.2627*bt2020_oetf_inv(r)-0.0593*bt2020_oetf_inv(b))/0.6780;
  return bt2020_oetf(g_lin);
 }
 var kr=0.299;var kb=0.114;
 if p[2]==1u {kr=0.2126;kb=0.0722;}else if p[2]==4u {kr=0.30;kb=0.11;}else if p[2]==7u {kr=0.212;kb=0.087;}else if p[2]==9u {kr=0.2627;kb=0.0593;}
 if k==0u {return y+2.0*(1.0-kr)*cr;}
 if k==1u {return y-2.0*(kb*(1.0-kb)*cb+kr*(1.0-kr)*cr)/(1.0-kr-kb);}
 return y+2.0*(1.0-kb)*cb;
}
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid:vec3<u32>, @builtin(num_workgroups) groups:vec3<u32>) {
 let i=gid.y*groups.x*64u+gid.x;if i>=p[1] {return;}
 if p[0]==9u {histogram_add(i);return;}
 var result=0.0;
 switch p[0] {
  case 0u:{result=filter_sample(i);}
  case 1u:{result=unpack_sample(i);}
  case 2u:{result=matrix_sample(i);}
  case 3u:{result=color_sample(i,false);}
  case 4u:{result=color_sample(i,true);}
  case 5u:{result=tone_sample(i);}
  case 6u:{result=quantize_sample(i);}
  case 7u:{result=deband_sample(i);}
  case 8u:{let b=i*4u;atomicStore(&output[i],noise_hash(source[b],source[b+1u],source[b+2u],source[b+3u]));return;}
  case 10u:{result=overlay_sample(i);}
  case 11u:{result=quantizeToF16(value(i));}
  case 12u:{let b=i*4u;result=noise_lsb(noise_hash(source[b],source[b+1u],source[b+2u],source[b+3u]));}
  case 13u:{let b=(i/3u)*2u;switch i%3u {case 0u:{result=pq_encode(value(b));}case 1u:{result=pq_decode(pq_encode(value(b)));}default:{result=pq_decode(value(b+1u));}}}
  case 14u:{let x=wide(value(i/10u));var pair=wide(0.0);switch (i%10u)/2u {case 0u:{pair=wide_log(x);}case 1u:{pair=wide_exp(x);}case 2u:{pair=wide_pq_decode(x);}case 3u:{pair=wide_div(x,wide(3.0));}default:{pair=wide_div(wide_add(x,wide(-1.0)),wide_add(x,wide(1.0)));}}result=pair[i%2u];}
  case 15u:{
   let x=wide(value(i/16u));let a=wide_add(x,wide(-1.0));let b=wide_add(x,wide(1.0));
   let q=a.x/b.x;let product=wide_mul(b,wide(q));let residual=wide_add(a,-product);
   let correction=(residual.x+residual.y)/b.x;
   let rows=array<vec2<f32>,8>(a,b,wide(q),product,residual,wide(correction),wide_div(a,b),wide_div(vec2(-0.5,0.0),vec2(1.5,0.0)));
   result=rows[(i%16u)/2u][i%2u];
  }
  case 16u:{let b=(i/7u)*6u;let rgb=mat3x2(vec2(value(b),value(b+1u)),vec2(value(b+2u),value(b+3u)),vec2(value(b+4u),value(b+5u)));let packed=wide_pack(rgb);let unpacked=wide_unpack(packed);if i%7u==6u {result=packed.a;}else{result=unpacked[(i%7u)/2u][(i%7u)%2u];}}
  default:{return;}
 }
 atomicStore(&output[i],bitcast<u32>(result));
}

fn pf(i:u32)->f32 {return bitcast<f32>(p[i]);}
// Two-component arithmetic retains rounding residuals using core FP32 operations.
fn wide(v:f32)->vec2<f32>{return vec2(v,0.0);}
fn wide_add(a:vec2<f32>,b:vec2<f32>)->vec2<f32>{
 let s=a.x+b.x;let v=s-a.x;let e=((a.x-(s-v))+(b.x-v))+a.y+b.y;
 let hi=s+e;return vec2(hi,e-(hi-s));
}
fn wide_mul(a:vec2<f32>,b:vec2<f32>)->vec2<f32>{
 let p=a.x*b.x;
 let ac=4097.0*a.x;let ah=ac-(ac-a.x);let al=a.x-ah;
 let bc=4097.0*b.x;let bh=bc-(bc-b.x);let bl=b.x-bh;
 let e=(((ah*bh-p)+ah*bl)+al*bh)+al*bl+a.x*b.y+a.y*b.x;
 let hi=p+e;return vec2(hi,e-(hi-p));
}
fn wide_div(a:vec2<f32>,b:vec2<f32>)->vec2<f32>{
 let q=a.x/b.x;let r=wide_add(a,-wide_mul(b,wide(q)));
 return wide_add(wide(q),wide((r.x+r.y)/b.x));
}

fn wide_log(a:vec2<f32>)->vec2<f32>{
 let n=i32((bitcast<u32>(a.x)>>23u)&255u)-127;
 let m=vec2(ldexp(a.x,-n),ldexp(a.y,-n));
 let z=wide_div(wide_add(m,wide(-1.0)),wide_add(m,wide(1.0)));
 let square=wide_mul(z,z);var term=z;var sum=z;
 // m in[1,2): |z|<=1/3. The omitted tail is below1e-14.
 for(var k=3u;k<=27u;k+=2u){term=wide_mul(term,square);sum=wide_add(sum,wide_div(term,wide(f32(k))));}
 return wide_add(wide_mul(sum,wide(2.0)),wide_mul(wide(f32(n)),vec2(0.6931471824645996,-1.904654323148236e-9)));
}
fn wide_exp(a:vec2<f32>)->vec2<f32>{
 if a.x< -80.0{return wide(0.0);}
 let n=i32(round(a.x/0.6931471805599453));
 let r=wide_add(a,-wide_mul(wide(f32(n)),vec2(0.6931471824645996,-1.904654323148236e-9)));
 var sum=wide(1.0);var term=sum;
 for(var k=1u;k<=13u;k++){term=wide_div(wide_mul(term,r),wide(f32(k)));sum=wide_add(sum,term);}
 return vec2(ldexp(sum.x,n),ldexp(sum.y,n));
}
fn wide_pq_decode(signal:vec2<f32>)->vec2<f32>{
 if signal.x<=0.0{return wide(0.0);}if signal.x>1.0||(signal.x==1.0&&signal.y>=0.0){return wide(10000.0);}
 let power=wide_exp(wide_mul(wide_log(signal),vec2(0.012683313339948654,1.7570731154770147e-10)));
 let numerator=wide_add(power,wide(-3424.0/4096.0));if numerator.x<=0.0{return wide(0.0);}
 let denominator=wide_add(wide(2413.0/128.0),-wide_mul(wide(2392.0/128.0),power));
 let ratio=wide_div(numerator,denominator);
 return wide_mul(wide(10000.0),wide_exp(wide_mul(wide_log(ratio),vec2(6.277394771575928,-1.355606018549338e-7))));
}
fn pq_decode(v:f32)->f32 {return wide_pq_decode(wide(clamp(v,0.0,1.0))).x;}

fn pq_encode(v:f32)->f32 {
 let power=pow(clamp(v,0.0,10000.0)/10000.0,2610.0/16384.0);
 // c2-c3 ==1-c1. Evaluate the small deficit with one rounded
 // subtraction instead of dividing two separately rounded near-equal sums.
 let deficit=(1.0-3424.0/4096.0)*(1.0-power)/fma(2392.0/128.0,power,1.0);
 return pow(1.0-deficit,2523.0/32.0);
}
fn srgb_decode(v:f32)->f32 {
 let a=1.0550107189475866;
 if abs(v)<=12.92*0.0030412825601275183 {return v/12.92;}
 return sign(v)*pow((abs(v)+a-1.0)/a,2.4);
}
fn decode(v0:f32,code:u32)->f32 {
 let v=clamp(v0,0.0,1.0);
 if code==16u {return pq_decode(v);}
 var result=v;
 switch code {
  case 1u,6u,7u,14u,15u:{result=pow(v,2.4);}
  case 4u:{result=pow(v,2.2);}
  case 5u:{result=pow(v,2.8);}
  case 13u:{result=srgb_decode(v);}
  default:{}
 }
 return pf(4u)*result;
}
fn encode(nits:f32,code:u32,white:f32)->f32 {
 if code==16u {return pq_encode(nits);}
 let v=clamp(nits/white,0.0,1.0);
 switch code {
  case 1u,6u,7u,14u,15u:{return pow(v,1.0/2.4);}
  case 4u:{return pow(v,1.0/2.2);}
  case 5u:{return pow(v,1.0/2.8);}
  case 13u:{if v<=0.0030412825601275183{return 12.92*v;}return 1.0550107189475866*pow(v,1.0/2.4)-0.0550107189475866;}
  default:{return v;}
 }
}
fn hlg_gamma(peak:f32)->f32 {return 1.2+0.42*log2(peak/1000.0)/log2(10.0);}
fn color_encode_rgb_precomputed(rgb:vec3<f32>,low_pow:f32,span_pow:f32)->vec3<f32> {
 let peak=pf(23u);let code=p[21u];
 if code==1886u {
  return clamp((vec3<f32>(pow(max(rgb.x,0.0),1.0/2.4),pow(max(rgb.y,0.0),1.0/2.4),pow(max(rgb.z,0.0),1.0/2.4))-vec3<f32>(low_pow))/span_pow,vec3<f32>(0.0),vec3<f32>(1.0));
 }
 if code==18u {
  let display=clamp(rgb/peak,vec3<f32>(0.0),vec3<f32>(1.0));let y=dot(display,vec3<f32>(pf(18u),pf(19u),pf(20u)));
  if y<=0.0 {return vec3<f32>(0.0);}
  let gamma_exp=(1.0-hlg_gamma(peak))/hlg_gamma(peak);
  let y_scale=pow(y,gamma_exp);
  var out=vec3<f32>(0.0);
  for(var k=0u;k<3u;k++) {
   let e=display[k]*y_scale;
   if e<=1.0/12.0 {out[k]=clamp(sqrt(3.0*e),0.0,1.0);}
   else {out[k]=clamp(0.17883277*log(12.0*e-0.28466892)+0.55991073,0.0,1.0);}
  }
  return out;
 }
 return vec3<f32>(encode(rgb.x,code,peak),encode(rgb.y,code,peak),encode(rgb.z,code,peak));
}
fn color_sample(i:u32,encoding:bool)->f32 {
 let k=i%3u;let base=i-k;let rgb=vec3<f32>(value(base),value(base+1u),value(base+2u));
 if encoding {
  let peak=pf(23u);let code=p[21u];
  if code==1886u {let low=pow(pf(22u),1.0/2.4);return clamp((pow(max(rgb[k],0.0),1.0/2.4)-low)/(pow(peak,1.0/2.4)-low),0.0,1.0);}
  if code==18u {
   let display=clamp(rgb/peak,vec3<f32>(0.0),vec3<f32>(1.0));let y=dot(display,vec3<f32>(pf(18u),pf(19u),pf(20u)));
   if y<=0.0 {return 0.0;}
   let e=display[k]*pow(y,(1.0-hlg_gamma(peak))/hlg_gamma(peak));
   if e<=1.0/12.0 {return clamp(sqrt(3.0*e),0.0,1.0);}
   return clamp(0.17883277*log(12.0*e-0.28466892)+0.55991073,0.0,1.0);
  }
  return encode(rgb[k],code,peak);
 }
 var linear=vec3<f32>(0.0);
 if p[2u]==18u {
  var scene=vec3<f32>(0.0);
  for(var j=0u;j<3u;j++){let v=clamp(rgb[j],0.0,1.0);if v<=0.5 {scene[j]=v*v/3.0;}else{scene[j]=(exp((v-0.55991073)/0.17883277)+0.28466892)/12.0;}}
  let y=dot(scene,vec3<f32>(pf(15u),pf(16u),pf(17u)));if y>0.0 {linear=pf(5u)*pow(y,hlg_gamma(pf(5u))-1.0)*scene;}
 }else {
  for(var j=0u;j<3u;j++){if p[2u]==13u&&p[3u]!=0u {linear[j]=srgb_decode(rgb[j])*pf(4u);}else{linear[j]=decode(rgb[j],p[2u]);}}
 }
 return dot(linear,vec3<f32>(pf(6u+k*3u),pf(7u+k*3u),pf(8u+k*3u)));
}
fn hermite(a:f32,b:f32,ma:f32,mb:f32,t:f32)->f32 {
 let t2=t*t;let t3=t2*t;
 return (2.0*t3-3.0*t2+1.0)*a+(t3-2.0*t2+t)*ma+(-2.0*t3+3.0*t2)*b+(t3-t2)*mb;
}
fn tone_sample(i:u32)->f32 {
 let n=value(i);let black=pf(4u);let white=pf(5u);if n<=0.0{return black;}if n>=pf(3u){return white;}
 if black==0.0&&white==pf(3u){return n;}
 var result=0.0;
 if p[2u]==0u {
  let x=(pq_encode(n)-pf(15u))/pf(16u);let knee=pf(19u);var y=x;
  if x>=knee&&knee<1.0 {y=hermite(knee,pf(18u),1.0-knee,0.0,(x-knee)/(1.0-knee));}
  result=pq_decode(pf(15u)+(y+pf(17u)*pow(max(1.0-y,0.0),pf(20u)))*pf(16u));
 }else {
  let k=select(0u,1u,n>pf(7u));let width=pf(7u+k)-pf(6u+k);
  result=hermite(pf(9u+k),pf(10u+k),width*pf(12u+k),width*pf(13u+k),(n-pf(6u+k))/width);
 }
 return clamp(result,black,white);
}
fn pcg(seed:u32)->u32 {
 let state=seed*747796405u+2891336453u;
 let word=((state>>((state>>28u)+4u))^state)*277803737u;return (word>>22u)^word;
}
fn noise_hash(x:u32,y:u32,low:u32,high:u32)->u32 {return pcg(pcg(pcg(x^(y*0x9e3779b9u))^low)^(high*0x85ebca6bu));}
fn noise_lsb(hash:u32)->f32 {
 //23random bits keep the bin midpoint representable and both endpoints open.
 return (f32(hash>>9u)+0.5)/8388608.0-0.5;
}
fn quantize_sample(i:u32)->f32 {
 let pixel=i/3u;let levels=f32((1u<<p[4u])-1u);var noise=0.0;
 if p[7u]!=0u {noise=noise_lsb(noise_hash(pixel%p[2u],pixel/p[2u],p[5u],p[6u]));}
 return clamp(floor(clamp(value(i),0.0,1.0)*levels+noise+0.5),0.0,levels);
}
fn deband_sample(i:u32)->f32 {
 let pixel=i/3u;let channel=i%3u;let x=pixel%p[2u];let y=pixel/p[2u];let r=p[4u];let v=value(i);
 if p[7u]==0u||x<r||y<r||x+r>=p[2u]||y+r>=p[3u] {return v;}
 var average=0.0;
 for(var k=0u;k<3u;k++) {
  let c=value(pixel*3u+k);let l=value((pixel-r)*3u+k);let right=value((pixel+r)*3u+k);let t=value((pixel-r*p[2u])*3u+k);let b=value((pixel+r*p[2u])*3u+k);
  let low=min(c,min(l,min(right,min(t,b))));let high=max(c,max(l,max(right,max(t,b))));
  if high-low>pf(5u)||c<min(l,right)||c>max(l,right)||c<min(t,b)||c>max(t,b) {return v;}
  if k==channel {average=(c+l+right+t+b)/5.0;}
 }
 return v+pf(6u)*(average-v);
}
fn histogram_add(i:u32) {
 let n=value(i);var low=0u;var high=p[2u]-1u;
 while low<high {let mid=(low+high)/2u;if n>=pf(3u+mid){low=mid+1u;}else{high=mid;}}
 atomicAdd(&output[low],1u);
}
fn overlay_sample(i:u32)->f32 {
 let k=i%3u;let base=(i/3u)*7u;let alpha=value(base+6u);return value(base+k)*(1.0-alpha)+value(base+3u+k)*alpha;
}

fn wide_pack(rgb:mat3x2<f32>)->vec4<f32> {
 var bits=0u;
 for(var c=0u;c<3u;c++) {
  var q=512u;
  if abs(rgb[c].x)>=1e-25 {
   let exponent=(bitcast<u32>(rgb[c].x)>>23u)&255u;
   // abs(high)>=1e-25 makes both power-of-two factors finite normal FP32.
   let reciprocal=bitcast<f32>((287u-exponent)<<23u);
   q=u32(clamp(round(rgb[c].y*reciprocal)+512.0,0.0,1023.0));
  }
  bits|=q<<(10u*c);
 }
 return vec4(rgb[0u].x,rgb[1u].x,rgb[2u].x,bitcast<f32>(bits+0x00800000u));
}
fn wide_unpack(pixel:vec4<f32>)->mat3x2<f32> {
 let bits=bitcast<u32>(pixel.a)-0x00800000u;
 var result=mat3x2<f32>();
 for(var c=0u;c<3u;c++) {
  var low=0.0;
  if abs(pixel[c])>=1e-25 {
   let exponent=(bitcast<u32>(pixel[c])>>23u)&255u;
   low=f32(i32((bits>>(10u*c))&1023u)-512)*bitcast<f32>((exponent-33u)<<23u);
  }
  result[c]=vec2(pixel[c],low);
 }
 return result;
}
