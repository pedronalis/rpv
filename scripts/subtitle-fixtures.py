#!/usr/bin/env python3
"""Build a tiny six-track Matroska subtitle proof from an existing H.264/ASS clip."""
import json,pathlib,struct,subprocess,sys
source=pathlib.Path(sys.argv[1]);output=pathlib.Path(sys.argv[2])
probe=json.loads(subprocess.run(['nice','-n','19','ffprobe','-v','error','-threads','2','-show_streams','-show_packets','-show_data','-of','json',str(source)],check=True,capture_output=True,text=True).stdout)
def raw(text):
    return bytes.fromhex(''.join(line.split(':',1)[1].split('  ',1)[0].strip() for line in text.strip().splitlines()))
def el(n,b):return n.to_bytes((n.bit_length()+7)//8,'big')+b'\x01'+len(b).to_bytes(8,'big')[1:]+b
def u(n,x):return el(n,int(x).to_bytes(8,'big'))
def text(n,s):return el(n,s.encode())
def track(n,kind,codec,extra=b'',private=b'',default=False):
    return el(0xae,u(0xd7,n)+u(0x73c5,n)+u(0x83,kind)+text(0x86,codec)+u(0x88,default)+text(0x22b59c,'por')+(el(0x63a2,private) if private else b'')+extra)
def pgs(k,b):return bytes([k])+len(b).to_bytes(2,'big')+bytes(b)
def dvb(k,b):return bytes([15,k,0,1])+len(b).to_bytes(2,'big')+bytes(b)
v=next(s for s in probe['streams'] if s['codec_type']=='video');a=next(s for s in probe['streams'] if s['codec_name']=='ass')
tracks=[track(1,1,'V_MPEG4/ISO/AVC',el(0xe0,u(0xb0,v['width'])+u(0xba,v['height']))+u(0x23e383,41708333),raw(v['extradata'])),track(2,17,'S_TEXT/ASS',private=raw(a['extradata']).replace(b'Arial',b'Liberation Sans'),default=True),track(3,17,'S_HDMV/PGS'),track(4,17,'S_VOBSUB',private=b'palette: 000000, dc2878, 445566, 778899\nsize: 1280x720\n'),track(5,17,'S_DVBSUB'),track(6,17,'S_TEXT/WEBVTT',private=b'WEBVTT\n\n')]
rle=bytes([0,193,44,1,0,0])*60
pgs_data=pgs(0x16,bytes.fromhex('050002d010000180000001 00000000 0064012c'))+pgs(0x14,[0,0,1,172,42,26,192])+pgs(0x15,bytes.fromhex('000000c0')+(len(rle)+4).to_bytes(3,'big')+struct.pack('>HH',300,60)+rle)+pgs(0x80,[])
# DVD SPU: run-to-end 2-bit rows in the two interlaced fields.
control=124;spu=bytearray(b'\0\0'+control.to_bytes(2,'big')+bytes([0,1])*60)
spu+=struct.pack('>HH',0,control)+bytes([1,3,0x32,0x10,4,255,255,5])
x1,x2,y1,y2=100,399,300,359
spu+=bytes([x1>>4,((x1&15)<<4)|(x2>>8),x2&255,y1>>4,((y1&15)<<4)|(y2>>8),y2&255])+bytes([6])+struct.pack('>HH',4,64)+bytes([255]);spu[0:2]=len(spu).to_bytes(2,'big')
dvb_field=(bytes([0x11])+bytes([0x11])*150+bytes([0xf0]))*30
dvb_data=dvb(0x14,bytes([0])+struct.pack('>HH',1279,719))+dvb(0x10,bytes([60,4,0,0])+struct.pack('>HH',100,300))+dvb(0x11,bytes([0,8])+struct.pack('>HH',300,60)+bytes([8,0,0,16])+struct.pack('>H',1)+bytes([0,0,0,0]))+dvb(0x12,bytes([0,0,1,0x41,200,80,170,0]))+dvb(0x13,struct.pack('>HBHH',1,0,len(dvb_field),0)+dvb_field)+dvb(0x80,[0])
packets=[]
for p in probe['packets']:
    if p['stream_index']==a['index']:packets.append((0,2,True,60060,raw(p['data'])))
clear=pgs(0x16,bytes.fromhex('050002d010000200000000'))+pgs(0x80,[])
palette_only=pgs(0x16,bytes.fromhex('050002d010000200800001 00000000 0064012c'))+pgs(0x14,[0,0,1,32,118,240,255])+pgs(0x80,[])
packets.extend([(0,3,True,None,pgs_data),(5000,3,True,None,clear),(7000,3,True,None,pgs_data),(9000,3,True,None,clear),(12000,3,True,None,pgs_data),(20000,3,True,None,palette_only),(0,4,True,60060,bytes(spu)),(0,5,True,60060,dvb_data),(0,6,True,60060,b'<i>WebVTT</i>: texto com acentos')])
for loop in range(3):
    for p in probe['packets']:
        if p['stream_index']==v['index']:packets.append((int(p['pts'])+loop*20020,1,'K' in p.get('flags',''),int(p.get('duration',42)),raw(p['data'])))
packets.sort(key=lambda p:(p[0],p[1]))
clusters=[];base=None;blocks=[];key_times=[];cluster_keys=[]
for pts,n,key,duration,data in packets:
    next_base=pts//1000*1000
    if base!=next_base:
        if blocks:
            clusters.append(el(0x1f43b675,u(0xe7,base)+b''.join(blocks)));cluster_keys.append(key_times)
        key_times=[]
        base=next_base;blocks=[]
    if n==1 and key:key_times.append(pts)
    block=bytes([128|n])+struct.pack('>h',pts-base)+b'\0'+data
    group=el(0xa1,block)+(u(0x9b,duration) if duration is not None else b'')
    if not key:group+=u(0xfb,1)
    blocks.append(el(0xa0,group))
if blocks:
    clusters.append(el(0x1f43b675,u(0xe7,base)+b''.join(blocks)));cluster_keys.append(key_times)
font=pathlib.Path('/usr/share/fonts/liberation-sans-fonts/LiberationSans-Regular.ttf')
attachments=el(0x1941a469,el(0x61a7,text(0x466e,font.name)+text(0x4660,'application/x-truetype-font')+el(0x465c,font.read_bytes())+u(0x46ae,1)))
head=el(0x1a45dfa3,u(0x4286,1)+text(0x4282,'matroska')+u(0x4287,4)+u(0x4285,2))
info=el(0x1549a966,u(0x2ad7b1,1000000)+el(0x4489,struct.pack('>d',60060))+text(0x4d80,'rpv subtitle proof'))
prefix=info+el(0x1654ae6b,b''.join(tracks))+attachments
position=len(prefix);cues=[]
for data,times in zip(clusters,cluster_keys):
    for pts in times:cues.append(el(0xbb,u(0xb3,pts)+el(0xb7,u(0xf7,1)+u(0xf1,position))))
    position+=len(data)
output.parent.mkdir(parents=True,exist_ok=True);output.write_bytes(head+el(0x18538067,prefix+b''.join(clusters)+el(0x1c53bb6b,b''.join(cues))))
print(output,output.stat().st_size,'bytes; ASS, PGS, VobSub, DVB, WebVTT + H.264, Liberation Sans attachment (OFL)')
