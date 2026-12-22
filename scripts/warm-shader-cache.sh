#!/usr/bin/env bash
# Fill the driver's shader cache for the player just installed, off Pedro's screen, so its first
# open does not compile. Opens one recent file per kind of video from a copy of his state and
# config, in the isolated Hyprland. Exit 75: his player or an isolated instance is running.
# usage: warm-shader-cache.sh [file...]   (RPV_WARM_CACHE overrides the cache directory)
set -euo pipefail
binary=${RPV_WARM_BINARY:-$HOME/.local/bin/rpv}
cache=${RPV_WARM_CACHE:-${__GL_SHADER_DISK_CACHE_PATH:-$HOME/.cache/nvidia}}
state=${XDG_STATE_HOME:-$HOME/.local/state}/rpv/posicoes.tsv
max_files=16

his_player() {
    local pid
    for pid in $(pgrep -x rpv || true); do
        [[ $(readlink "/proc/$pid/exe" 2>/dev/null || true) != "$HOME/.local/bin/rpv"* ]] || return 0
    done
    return 1
}
! his_player || { echo 'rpv is open: rerun when it is closed' >&2; exit 75; }
[[ $(hypr-isolado status 2>&1 || true) = *'nenhum Hyprland'* ]] || { echo 'an isolated Hyprland is up' >&2; exit 75; }
[[ -d $cache ]] || { echo "no shader cache at $cache" >&2; exit 1; }

files=("$@")
if [[ ${#files[@]} = 0 ]]; then
    # Newest file of each kind: codec, depth, size class and transfer choose the shaders.
    declare -A seen=()
    while IFS= read -r file; do
        [[ -f $file ]] || continue
        kind=$(ffprobe -v error -select_streams v:0 -show_entries \
            stream=codec_name,height,pix_fmt,color_transfer -of csv=p=0 "$file" 2>/dev/null | head -1) || continue
        IFS=, read -r codec height depth transfer <<<"$kind"
        h=${height:-0}
        if (( h <= 576 )); then bucket=sd; elif (( h <= 800 )); then bucket=720; else bucket=hd; fi
        key="$codec $depth $bucket $transfer"
        [[ -n ${codec:-} && -z ${seen[$key]:-} ]] || continue
        seen[$key]=1
        files+=("$file")
        [[ ${#files[@]} -lt $max_files ]] || break
    done < <(cut -f1 "$state" 2>/dev/null | tac)
fi
[[ ${#files[@]} -gt 0 ]] || { echo 'no file to open' >&2; exit 1; }

work=$(mktemp -d "$HOME/.cache/rpv-warm.XXXXXX")
trap 'rm -rf "$work"' EXIT
cp "$binary" "$work/rpv"
mkdir -p "$work/config/rpv" "$work/state" "$work/cache"
cp "${XDG_CONFIG_HOME:-$HOME/.config}"/rpv/*.conf "$work/config/rpv/" 2>/dev/null || true
cp -r "$(dirname "$state")" "$work/state/"
cp -r "${XDG_CACHE_HOME:-$HOME/.cache}/rpv" "$work/cache/" 2>/dev/null || true
# The flags the desktop entry uses, so the same pipelines are built.
flags=$(sed -nE 's|^Exec=.*bin/rpv"? (.*) %f$|\1|p' "$HOME/.local/share/applications/rpv.desktop" 2>/dev/null || true)

hypr-isolado up 2560x1440 --bind "$work" --bind "$cache" >/dev/null || {
    echo 'the isolated Hyprland did not start' >&2
    exit 75
}
# Only after a successful start: `down` takes whichever instance is up, even another session's.
trap 'hypr-isolado down >/dev/null 2>&1 || true; rm -rf "$work"' EXIT
n=0
for file in "${files[@]}"; do
    n=$((n + 1))
    ! his_player || { echo 'rpv was opened: stopped' >&2; exit 75; }
    start=$SECONDS
    hypr-isolado run "rpv-warm-$n" -- env XDG_CONFIG_HOME="$work/config" XDG_STATE_HOME="$work/state" \
        XDG_CACHE_HOME="$work/cache" RPV_MODELS_DIR="$HOME/.local/share/rpv/models" \
        __GL_SHADER_DISK_CACHE_PATH="$cache" __GL_SHADER_DISK_CACHE_SKIP_CLEANUP=1 \
        "$work/rpv" ${flags} "$file" >/dev/null
    hypr-isolado wait rpv 30 >/dev/null || true
    for _ in $(seq 1 60); do
        sleep 0.5
        hypr-isolado logs "rpv-warm-$n" 2>/dev/null | grep -qE 'net Some.* off=None' && break
        ((SECONDS - start < 25)) || break
    done
    sleep 2
    hypr-isolado key -k q
    hypr-isolado wait-gone rpv 15 >/dev/null || true
    printf '%3ss  %s\n' $((SECONDS - start)) "$(basename "$file")"
done
if [[ -s "$work/cache/rpv/vk-pipeline-cache.bin" ]]; then
    dest="${XDG_CACHE_HOME:-$HOME/.cache}/rpv"
    mkdir -p "$dest"
    cp "$work/cache/rpv/vk-pipeline-cache.bin" "$dest/vk-pipeline-cache.bin.tmp.$$"
    mv "$dest/vk-pipeline-cache.bin.tmp.$$" "$dest/vk-pipeline-cache.bin"
fi
echo "warm: ${#files[@]} kinds of video, cache $cache"
