#!/bin/bash
# Extract the 12 real frames of the chroma reconstruction PSNR table
# (crates/rpv-image/tests/chroma_recon.rs, psnr_table_on_real_frames).
# One 8-bit 4:2:0 frame per file of target/imagem-pesquisa/aceitacao.tsv in the
# main checkout. Run through the CPU guard:
#   python3 scripts/cpu-proof-guard.py --heavy -- bash scripts/chroma-recon-frames.sh target/chroma-frames
set -eu
out=${1:?output folder}
tsv=/home/pedro/dev/active/rpv/target/imagem-pesquisa/aceitacao.tsv
mkdir -p "$out"
: > "$out/frames.tsv"
n=0
# tsv line and seek time in seconds; Sidonia S01E12 is near black at 420 s.
for pick in 2:420 5:420 8:420 11:420 14:420 15:420 16:420 17:900 19:420 21:420 24:420 25:420; do
  line=${pick%%:*}
  at=${pick##*:}
  path=$(sed -n "${line}p" "$tsv" | cut -f2)
  n=$((n + 1))
  name=$(printf "%02d" "$n")
  dims=$(ffprobe -v error -select_streams v:0 -show_entries stream=width,height -of csv=p=0:s=x "$path" | head -1)
  ffmpeg -nostdin -v error -threads 2 -ss "$at" -i "$path" -map 0:v:0 -frames:v 1 \
    -pix_fmt yuv420p -f rawvideo -y "$out/$name.yuv"
  printf '%s\t%s\t%s\t%s\n' "$name" "$dims" "$at" "$path" >> "$out/frames.tsv"
done
