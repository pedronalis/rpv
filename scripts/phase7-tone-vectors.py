#!/usr/bin/env python3
"""BT.2390-8§5.4.1 Decimal80 oracle + independent SciPy PCHIP1.17.1.

The2025 report no longer contains this EETF. Pin the2020 edition explicitly.
Normal Rust tests need only the checked-in CSV, never SciPy or FFmpeg.
"""
import csv
from decimal import Decimal as D, getcontext
import hashlib
import json
from pathlib import Path
import scipy
from scipy.interpolate import PchipInterpolator

getcontext().prec=80


def power(x,p):
    return D(0) if x==0 else (x.ln()*p).exp()


def pq(x):
    p=power(x/10000,D(2610)/16384)
    return power((D(3424)/4096+D(2413)/128*p)/(1+D(2392)/128*p),D(2523)/32)


def inverse_pq(x):
    p=power(x,D(32)/2523)
    return 10000*power(max(p-D(3424)/4096,D(0))/(D(2413)/128-D(2392)/128*p),D(16384)/2610)


def bt2390(nits,source,target,black):
    # Original report equations, expanded polynomial independently of Hermite
    # basis evaluation in Rust. Final clipping is a declared output policy.
    floor=pq(D(0));span=pq(source)-floor
    x=(pq(nits)-floor)/span
    low=(pq(black)-floor)/span
    high=(pq(min(source,target))-floor)/span
    knee=D('1.5')*high-D('.5')
    if x>=knee and knee<1:
        t=(x-knee)/(1-knee)
        a=2*knee+(1-knee)-2*high
        b=-3*knee-2*(1-knee)+3*high
        x=((a*t+b)*t+(1-knee))*t+knee
    exponent=min(D(4),1/low) if low>0 else D(4)
    x=x+low*power(1-x,exponent)
    return min(min(source,target),max(black,inverse_pq(floor+x*span)))


def main():
    root=Path(__file__).resolve().parents[1]
    out=root/'crates/rpv-image/tests/fixtures/tone.csv'
    count=0
    with out.open('w') as f:
        w=csv.writer(f,lineterminator='\n');w.writerow(['map','source','target','black','input','expected'])
        for source in map(D,['1000','4000','10000','1','10','99.999','100','100.001']):
            targets=['100','203','600','1000'] if source>=1000 else ['203']
            steps=64 if source>=1000 else 16
            for target in map(D,targets):
                for black in map(D,['0','.005','.1']):
                    white=min(source,target);knee=D('.75')*white
                    spline=PchipInterpolator([0,float(knee),float(source)],[float(black),float(black+D('.75')*(white-black)),float(white)])
                    for i in range(steps+1):
                        nits=source*i/steps
                        w.writerow(['bt2390',source,target,black,nits,bt2390(nits,source,target,black)]);count+=1
                        w.writerow(['spline',source,target,black,nits,format(float(spline(float(nits))),'.17g')]);count+=1
    sources=json.loads((root/'target/phase7/normative/sources.json').read_text())
    lock={'minimum_equal':5190,'absolute_tolerance_nits':1e-7,'relative_tolerance':2e-10,'spline':'RPV PCHIP shoulder v1 (linear-nit knots0,0.75*min(source,target),source)',
          'dark_source_policy':'continuous monotone black lift exponent min(4,1/minLum); normative practical domain keeps exponent4',
          'scipy_version':scipy.__version__,'bt2390':sources['bt2390-8.pdf'],
          'generator_sha256':hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
          'csv_sha256':hashlib.sha256(out.read_bytes()).hexdigest()}
    (out.parent/'tone-oracle.json').write_text(json.dumps(lock,indent=2)+'\n')
    print(f'{count} tone vectors (Decimal80 BT.2390 + SciPy{scipy.__version__})')


if __name__=='__main__':
    main()
