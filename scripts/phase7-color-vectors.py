#!/usr/bin/env python3
"""Independent 80-digit Decimal oracle, H.273 (2024), BT.2100-3 tables 4/5.

No production imports or subprocesses. Recreate the checked-in CSV with this
script. Chromaticities are H.273 table 2 (D65); solve RGB/XYZ using elimination.
"""
from decimal import Decimal as D, getcontext
from pathlib import Path
import csv

getcontext().prec = 80

# H.273 section 8.2: alpha/beta meet in value AND first derivative. Solve at
# high precision rather than reusing rounded constants from the Rust reference.
lo, hi = D('.01'), D('.03')
for _ in range(256):
    b = (lo+hi)/2
    f = ((1+D('5.5')*b)*(-D('.55')*b.ln()).exp())-10
    if f > 0:
        lo = b
    else:
        hi = b
BETA = (lo+hi)/2
ALPHA = 1+D('5.5')*BETA
lo, hi = D('.002'), D('.004')
for _ in range(256):
    b = (lo+hi)/2
    f = (1+D('18.088')*b)*((-D(7)/12)*b.ln()).exp()-D('31.008')
    if f > 0:
        lo = b
    else:
        hi = b
SRGB_BETA = (lo+hi)/2
SRGB_ALPHA = 1+D('18.088')*SRGB_BETA


def power(x, p):
    return D(0) if x == 0 else (x.ln() * p).exp()


def eotf(v, code):
    if code == 16:
        t = power(v, D(32)/2523)
        return 10000 * power(max(t-D(3424)/4096, D(0))/(D(2413)/128-D(2392)/128*t), D(16384)/2610)
    if code == 18:
        e = v*v/3 if v <= D('.5') else (((v-D('.55991073'))/D('.17883277')).exp()+D('.28466892'))/12
        return 1000*power(e, D('1.2'))
    if code in (1, 6, 14, 15):
        a, b = ALPHA, BETA
        e = v/D('4.5') if v < D('4.5')*b else power((v+a-1)/a, 1/D('.45'))
    elif code in (4, 5):
        e = power(v, D('2.2') if code == 4 else D('2.8'))
    elif code == 13:
        sign = -1 if v < 0 else 1
        v=abs(v)
        e = sign*(v/D('12.92') if v <= D('12.92')*SRGB_BETA else power((v+SRGB_ALPHA-1)/SRGB_ALPHA, D('2.4')))
    else:
        assert code == 8
        e = v
    return 203*e


def solve(a, b):
    a = [r[:] + [v] for r, v in zip(a, b)]
    for k in range(3):
        p = max(range(k, 3), key=lambda i: abs(a[i][k]))
        a[k], a[p] = a[p], a[k]
        d = a[k][k]
        a[k] = [v/d for v in a[k]]
        for i in range(3):
            if i != k:
                d = a[i][k]
                a[i] = [x-d*y for x,y in zip(a[i], a[k])]
    return [r[3] for r in a]


def matrix(code):
    xy = {1: ('640 330','300 600','150 060'), 5: ('640 330','290 600','150 060'),
          6: ('630 340','310 595','155 070'), 9: ('708 292','170 797','131 046'),
          12: ('680 320','265 690','150 060')}[code]
    xy = [[D(s)/1000 for s in pair.split()] for pair in xy]
    m = [[p[0]/p[1] for p in xy], [D(1)]*3, [(1-p[0]-p[1])/p[1] for p in xy]]
    s = solve(m, [D('.3127')/D('.329'), D(1), D('.3583')/D('.329')])
    return [[v*s[j] for j,v in enumerate(row)] for row in m]


def main():
    out = Path(__file__).resolve().parents[1]/'crates/rpv-image/tests/fixtures/color.csv'
    out.parent.mkdir(parents=True, exist_ok=True)
    rows=[]
    for code in (1,4,5,6,8,13,14,15,16,18):
        for i in range(65):
            v = D(i)/64
            rows.append(['transfer',code,0,v,v,v,eotf(v,code),eotf(v,code),eotf(v,code)])
    for src in (1,5,6,9,12):
        for dst in (1,5,6,9,12):
            for rgb in ([1,0,0],[0,1,0],[0,0,1],[D('.2'),D('.4'),D('.7')]):
                xyz=[sum(a*D(v)*203 for a,v in zip(row,rgb)) for row in matrix(src)]
                rows.append(['gamut',src,dst,*rgb,*solve(matrix(dst),xyz)])
    for v in map(D, ['-.1','-.05','.03929337067684754','.04','.04045','1.1','1.25']):
        rows.append(['sycc',13,5,v,v,v,eotf(v,13),eotf(v,13),eotf(v,13)])
    for rgb in ([D('.1'),D('.3'),D('.8')],[D('.7'),D('.4'),D('.2')],[D('.75')]*3):
        scene=[v*v/3 if v<=D('.5') else (((v-D('.55991073'))/D('.17883277')).exp()+D('.28466892'))/12 for v in rgb]
        y=sum(a*b for a,b in zip(scene,[D('.2627'),D('.6780'),D('.0593')]))
        rows.append(['hlg',18,9,*rgb,*[1000*power(y,D('.2'))*v for v in scene]])
    for mat, kr, kb in ((1,D('.2126'),D('.0722')),(5,D('.299'),D('.114')),(6,D('.299'),D('.114')),(9,D('.2627'),D('.0593'))):
        for depth in (8,10,12,16):
            s=D(2)**(depth-8)
            for full in (0,1):
                for codes in ([16*s,128*s,128*s],[235*s,128*s,128*s],[81*s,90*s,240*s],[145*s,54*s,34*s]):
                    den=D(2)**depth-1
                    y=codes[0]/den if full else (codes[0]-16*s)/(219*s)
                    cb=(codes[1]-128*s)/(den if full else 224*s)
                    cr=(codes[2]-128*s)/(den if full else 224*s)
                    rgb=[y+2*(1-kr)*cr,y-2*(kb*(1-kb)*cb+kr*(1-kr)*cr)/(1-kr-kb),y+2*(1-kb)*cb]
                    rows.append(['yuv',mat,depth+full*100,*codes,*rgb])
    with out.open('w') as f:
        w=csv.writer(f,lineterminator='\n'); w.writerow(['kind','code','aux','x','y','z','r','g','b']);w.writerows(rows)
    print(f'{len(rows)} independent color vectors')


if __name__ == '__main__':
    main()
