#!/usr/bin/env python3
"""Independent integer/Fraction oracle for the declared RPV noise reference.

PCG RXS-M-XS32; counter packing is RPV v1. Deband is the specified conservative
five-point encoded-RGB operator, not an aesthetic match to another debander.
No Rust imports. Exact rational arithmetic until CSV conversion to float.
"""
import csv
from fractions import Fraction as F
import hashlib
import json
from pathlib import Path

MASK=(1<<32)-1


def pcg(n):
    s=(n*747796405+2891336453)&MASK
    word=(((s>>((s>>28)+4))^s)*277803737)&MASK
    return (word>>22)^word


def counter(x,y,frame):
    h=pcg(x^((y*0x9e3779b9)&MASK))
    h=pcg(h^(frame&MASK))
    return pcg(h^(((frame>>32)*0x85ebca6b)&MASK))


def main():
    root=Path(__file__).resolve().parents[1];out=root/'crates/rpv-image/tests/fixtures'
    count=0
    with (out/'dither.csv').open('w') as f:
        w=csv.writer(f,lineterminator='\n');w.writerow(['x','y','source_id','depth','expected'])
        for i in range(128):
            x=(i*0x1234567)&MASK;y=(i*0x7654321)&MASK
            frame=(i*0x13579bdf1234567)&((1<<64)-1)
            for depth in [8,10,16]:
                value=F(2*counter(x,y,frame)+1-(1<<32),(1<<33)*((1<<depth)-1))
                w.writerow([x,y,frame,depth,format(float(value),'.17g')]);count+=1
    threshold=F(2,255);strength=F(1,2)
    with (out/'deband.csv').open('w') as f:
        w=csv.writer(f,lineterminator='\n');w.writerow(['case','width','height','index','r','g','b','out_r','out_g','out_b'])
        for case,width,height in [(0,32,8),(1,32,16),(2,32,16),(3,17,9)]:
            pixels=[]
            for y in range(height):
                for x in range(width):
                    if case==0: v=F(2,5)+F(x//4,255)
                    elif case==1: v=F(1,5) if x<16 else F(4,5)
                    elif case==2: v=F(1,2)+(F(1,1000) if (x+y)%2 else -F(1,1000))
                    else: v=F(1,10)+F(x,1000)+F(y,2000)
                    pixels.append([v,v*F(7,10),v*F(2,5)])
            for i,c in enumerate(pixels):
                x=i%width;y=i//width
                l=pixels[y*width+max(0,x-1)];r=pixels[y*width+min(width-1,x+1)]
                t=pixels[max(0,y-1)*width+x];b=pixels[min(height-1,y+1)*width+x]
                samples=[c,l,r,t,b]
                coherent=all(min(l[k],r[k])<=c[k]<=max(l[k],r[k]) and min(t[k],b[k])<=c[k]<=max(t[k],b[k]) for k in range(3))
                flat=all(max(p[k] for p in samples)-min(p[k] for p in samples)<=threshold for k in range(3))
                interior=0<x<width-1 and 0<y<height-1
                result=[c[k]+strength*(sum(p[k] for p in samples)/5-c[k]) for k in range(3)] if coherent and flat and interior else c
                w.writerow([case,width,height,i,*[format(float(v),'.17g') for v in [*c,*result]]]);count+=1
    lock={'minimum_equal':1817,'dither_policy':'PCG RXS-M-XS32, RPV counter packing v1, rectangular +-0.5LSB',
          'deband_policy':'RPV monotone-cross v1, encoded RGB after transfer before dither, borders preserved, default off',
          'dither_absolute_tolerance':0,'deband_absolute_tolerance':1e-15,'source':json.loads((root/'target/phase7/normative/sources.json').read_text())['jcgt-hash.pdf'],
          'sha256':{name:hashlib.sha256((out/name).read_bytes()).hexdigest() for name in ['dither.csv','deband.csv']},
          'generator_sha256':hashlib.sha256(Path(__file__).read_bytes()).hexdigest()}
    (out/'noise-oracle.json').write_text(json.dumps(lock,indent=2)+'\n')
    print(f'{count} exact rational noise/deband vectors')


if __name__=='__main__':
    main()
