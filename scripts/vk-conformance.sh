#!/usr/bin/env bash
# Compare every pinned vector against a software oracle; stop all GPU work on the first Xid.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
codec=${1:?usage: vk-conformance.sh h264|hevc|av1|vp9}
case "$codec" in h264|hevc|av1|vp9) ;; *) exit 2;; esac
quiet-run nice -n 10 cargo build --release -j 8 -p rpv-vkvideo --features tools --bin rpv-vkmd5 --bin rpv-vkprobe
mkdir -p target/vk-conformance/"$codec"
export RPV_VKVIDEO_OUTPUT=coincide
python3 - "$codec" <<'PY'
import datetime, json, os, pathlib, re, subprocess, sys
codec=sys.argv[1]
out=pathlib.Path('target/vk-conformance')/codec
counts={'igual':0,'diferente':0,'software':0}
# Variable-size vectors can leave the device's supported frame range later in the file.
# Classify the complete known test stream before hardware, not by a late fallback.
vp9_limits=[]
if codec=='vp9':
    probe=subprocess.run(['target/release/rpv-vkprobe'],capture_output=True,text=True,check=True)
    vp9_limits=[tuple(map(int,m)) for m in re.findall(r'^Vp9 profile \d+: (\d+) bits Yuv420, (\d+)x(\d+)\.\.(\d+)x(\d+),',probe.stdout,re.M)]
    if not vp9_limits:raise SystemExit('no VP9 frame capabilities returned by probe')
def kernel(start):
    p=subprocess.run(['journalctl','-k','--since',start],text=True,capture_output=True,check=True)
    return [s for s in p.stdout.splitlines() if 'xid' in s.lower()]
def hashes(text):
    return [(int(p[-2]),p[-1].strip()) for line in text.splitlines() if line.strip() and not line.startswith('#') for p in [line.split(',')] if len(p)==6]
paths=[line.split('  ',1)[1] for line in pathlib.Path('scripts/conformance.sha256').read_text().splitlines() if '  test-data/conformance/'+codec+'/' in line]
for i,name in enumerate(paths):
    if name.endswith('/md5sum'):continue
    if os.environ.get('RPV_CONFORMANCE_FILTER') and os.environ['RPV_CONFORMANCE_FILTER'] not in name:continue
    # These four named vectors are explicitly outside phase 2: StdVideo has no FMO.
    # Some announce slice groups only after ordinary pictures; never submit that prefix.
    if codec=='h264' and pathlib.Path(name).name in {'FM1_BT_B.h264','FM1_FT_E.264','FM2_SVA_B.264','FM2_SVA_C.264'}:
        counts['software']+=1
        print(f'software {name}: FMO fora do escopo por decisão do orquestrador',flush=True)
        continue
    if codec=='hevc' and pathlib.Path(name).name in {'EXT_A_ericsson_3.bit','TSUNEQBD_A_MAIN10_Technicolor_2.bit'}:
        counts['software']+=1
        print(f'software {name}: sem oráculo FFmpeg (decisão 2.6)',flush=True)
        continue
    prefix=out/f'{i:04d}-{pathlib.Path(name).name}'
    # Known corrupt entropy must never reach hardware merely because header bounds fit.
    if codec=='vp9':
        check=subprocess.run(['nice','-n','10','ffmpeg','-v','error','-threads','4','-i',name,'-map','0:v:0','-threads','4','-fps_mode','passthrough','-noautoscale','-f','framemd5','-'],capture_output=True,text=True)
        prefix.with_suffix(prefix.suffix+'.preflight-oracle').write_text(check.stdout)
        prefix.with_suffix(prefix.suffix+'.preflight-oracle-stderr').write_text(check.stderr)
        if check.returncode or check.stderr.strip():
            counts['software']+=1
            print(f'software {name}: oráculo recusou entrada corrompida antes da placa',flush=True)
            continue
        if len({size for size,_ in hashes(check.stdout)})>1:
            frames=subprocess.run(['nice','-n','10','ffprobe','-v','error','-threads','4','-select_streams','v:0','-show_entries','frame=width,height,pix_fmt','-of','json',name],capture_output=True,text=True,check=True)
            prefix.with_suffix(prefix.suffix+'.preflight-extents').write_text(frames.stdout)
            unsupported=[]
            for frame in json.loads(frames.stdout)['frames']:
                pix=frame.get('pix_fmt','');depth=12 if '12' in pix else 10 if '10' in pix else 8
                w,h=frame['width'],frame['height']
                if not any(d==depth and lo_w<=w<=hi_w and lo_h<=h<=hi_h for d,lo_w,lo_h,hi_w,hi_h in vp9_limits):unsupported.append((w,h,depth))
            if unsupported:
                counts['software']+=1
                print(f'software {name}: extensão estática do vetor fora da placa: {sorted(set(unsupported))}',flush=True)
                continue
    start=datetime.datetime.now().astimezone().isoformat(timespec='seconds')
    before=kernel(start)
    if before:raise SystemExit('Xid before batch; GPU work stopped: '+str(before))
    gpu=subprocess.run(['nice','-n','10','target/release/rpv-vkmd5',name],capture_output=True,text=True)
    prefix.with_suffix(prefix.suffix+'.gpu').write_text(gpu.stdout)
    prefix.with_suffix(prefix.suffix+'.stderr').write_text(gpu.stderr)
    after=kernel(start)
    prefix.with_suffix(prefix.suffix+'.xid').write_text('\n'.join(after))
    if after:raise SystemExit('Xid after batch; GPU work stopped: '+str(after))
    reason=''
    if 'VUID-' in gpu.stderr or 'Validation Error' in gpu.stderr:
        result='diferente';reason='erro de validação Vulkan: '+gpu.stderr[-400:].replace('\n',' ')
    elif gpu.returncode==77:
        result='software';reason=gpu.stderr.strip().splitlines()[-1]
    elif gpu.returncode:
        result='diferente';reason=f'GPU exit {gpu.returncode}: '+gpu.stderr[-400:].replace('\n',' ')
    else:
        probe=subprocess.run(['nice','-n','10','ffprobe','-v','error','-threads','4','-select_streams','v:0','-show_entries','stream=bits_per_raw_sample,pix_fmt','-of','json',name],capture_output=True,text=True,check=True)
        streams=json.loads(probe.stdout)['streams']
        depth10=any('10' in s.get('pix_fmt','') for s in streams)
        pix='yuv420p10le' if depth10 else 'yuv420p'
        cmd=['nice','-n','10','ffmpeg','-v','error','-threads','4']+(['-c:v','libdav1d','-filmgrain','1'] if codec=='av1' else [])+['-i',name,'-map','0:v:0','-threads','4','-fps_mode','passthrough','-noautoscale','-f','framemd5','-pix_fmt',pix,'-']
        oracle=check if codec=='vp9' else subprocess.run(cmd,capture_output=True,text=True)
        prefix.with_suffix(prefix.suffix+'.oracle').write_text(oracle.stdout)
        prefix.with_suffix(prefix.suffix+'.oracle-stderr').write_text(oracle.stderr)
        got,want=hashes(gpu.stdout),hashes(oracle.stdout)
        result='igual' if oracle.returncode==0 and got==want and got else 'diferente'
        reason=f'{len(got)}/{len(want)} quadros; '+str(next((n for n,(a,b) in enumerate(zip(got,want)) if a!=b),'sem divergência de hash'))
    counts[result]+=1
    print(f'{result} {name}: {reason}',flush=True)
print('Resumo: '+', '.join(f'{v} {k}' for k,v in counts.items()),flush=True)
raise SystemExit(bool(counts['diferente']))
PY
