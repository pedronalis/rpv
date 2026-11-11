#!/bin/sh
V=$(cd "$(dirname "$0")" && pwd)
python3 "$V/build.py"
for n in "$@"; do
  nice -n 19 timeout 60 google-chrome --headless=new --disable-gpu --hide-scrollbars --user-data-dir=$V/.chrome --window-size=2560,1440 --virtual-time-budget=4000 --screenshot=$V/$n.png "file://$V/$n.html" >/dev/null 2>&1
  ls -la $V/$n.png
done
