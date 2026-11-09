#!/usr/bin/env bash
# Install an already verified local release; DESTDIR supports staging without touching the desktop.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
prefix=${PREFIX:-"$HOME/.local"}
stage=${DESTDIR:-}
[[ $prefix = /* ]] || { echo 'PREFIX must be absolute' >&2; exit 2; }
for binary in rpv rpv-timing-check rpv-pktcmp; do
    [[ -x target/release/$binary ]] || { echo "Build target/release/$binary first" >&2; exit 1; }
done
install -d "$stage$prefix/bin" "$stage$prefix/share/applications" "$stage$prefix/share/rpv"
for binary in rpv rpv-timing-check rpv-pktcmp; do
    install -m 755 "target/release/$binary" "$stage$prefix/bin/$binary"
done
# Desktop Exec arguments use their own quoting, independent of shell quoting.
executable="$prefix/bin/rpv"
executable=${executable//\\/\\\\}
executable=${executable//\"/\\\"}
executable=${executable//\$/\\\$}
executable=${executable//\`/\\\`}
executable=${executable//%/%%}
cat > "$stage$prefix/share/applications/rpv.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=rpv
Comment=Video player
Exec="$executable" %f
Icon=video-x-generic
Terminal=false
Categories=AudioVideo;Video;Player;
MimeType=video/x-matroska;video/webm;video/mp4;video/quicktime;audio/mp4;audio/x-matroska;video/x-msvideo;video/vnd.avi;video/avi;video/msvideo;video/mp2t;video/mpeg;video/x-mpeg;video/x-ms-wmv;video/x-ms-asf;video/x-flv;video/ogg;
StartupNotify=false
DESKTOP
{
    git rev-parse HEAD
    git branch --show-current
    sha256sum target/release/rpv target/release/rpv-timing-check target/release/rpv-pktcmp
    git status --porcelain --untracked-files=no
} > "$stage$prefix/share/rpv/build-info.txt"
if [[ -z $stage ]] && command -v update-desktop-database >/dev/null; then
    update-desktop-database "$prefix/share/applications"
fi
printf 'Installed in %s%s; origin in share/rpv/build-info.txt\n' "$stage" "$prefix"
