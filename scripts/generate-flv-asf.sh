#!/bin/sh
# Generate the FLV and ASF/WMV fixtures compared against the FFmpeg bridge by
# crates/rpv-flv/tests/oracle.rs and crates/rpv-asf/tests/oracle.rs.
# FATE samples are fetched separately into target/fate (flv/ and asf/).
set -eu
cd "$(dirname "$0")/.."
mkdir -p test-data/flv-asf
ff() { nice -n 19 ffmpeg -hide_banner -loglevel error -y -threads 2 "$@"; }
src='-f lavfi -i testsrc2=size=320x240:rate=25:duration=3 -f lavfi -i sine=frequency=440:sample_rate=44100:duration=3'

ff $src -c:v libx264 -preset veryfast -g 25 -bf 2 -c:a aac -b:a 64k \
    -f flv -flvflags add_keyframe_index test-data/flv-asf/flv-h264-aac.flv
ff $src -c:v libx264 -preset veryfast -g 25 -bf 3 -c:a libmp3lame -b:a 64k \
    -f flv test-data/flv-asf/flv-h264-mp3.flv
ff $src -c:v libx265 -preset ultrafast -x265-params log-level=error -g 25 \
    -c:a aac -b:a 64k -f flv test-data/flv-asf/flv-hevc-aac.flv
ff $src -c:v flv -g 25 -c:a libmp3lame -b:a 64k -f flv \
    test-data/flv-asf/flv-h263-mp3.flv

ff $src -c:v wmv2 -b:v 500k -g 25 -c:a wmav2 -b:a 64k -f asf \
    test-data/flv-asf/asf-wmv2-wma2.wmv
ff $src -c:v wmv2 -b:v 500k -g 25 -c:a libmp3lame -b:a 64k -f asf \
    test-data/flv-asf/asf-wmv2-mp3.wmv
ff $src -c:v wmv1 -b:v 500k -g 25 -c:a wmav2 -b:a 64k -f asf \
    test-data/flv-asf/asf-wmv1-wma2.wmv
ff $src -c:v wmv2 -b:v 500k -g 25 -c:a wmav2 -b:a 64k -packet_size 1000 -f asf \
    test-data/flv-asf/asf-wmv2-wma2-small.wmv

# A tiny ASF packet whose payload is split into subpayloads (replicated data length
# one), the "compressed payload" form FFmpeg expands one frame per subpayload.
python3 - test-data/flv-asf/asf-subpayloads.wmv <<'PY'
import struct
import sys

# Stream Properties object for a 640x480 MP43 video stream (129 bytes, big enough for
# the demuxer to identify WMV video without decoding anything).
stream = bytes.fromhex(
    "9107dcb7b7a9cf118ee600c00c2053658100000000000000c0ef19bc4d5bcf11a8fd00805f5c442b"
    "0057fb20555bcf11a8fd00805f5c442b00000000000000003300000000000000010000000000"
    "80020000e00100000228002800000080020000e0010000010018004d50343300100e0000000000"
    "000000000000000000000000"
)
stream = bytearray(stream)
struct.pack_into("<H", stream, 24 + 48, 1)

def obj(guid, body):
    return guid + struct.pack("<Q", 24 + len(body)) + body

packet_length = 37
properties = bytearray(80)
struct.pack_into("<Q", properties, 32, 1)
struct.pack_into("<Q", properties, 40, 1_000_000)
struct.pack_into("<I", properties, 64, 0x02)
for offset in (68, 72):
    struct.pack_into("<I", properties, offset, packet_length)
struct.pack_into("<I", properties, 76, 128_000)
file_properties = obj(
    bytes.fromhex("a1dcab8c47a9cf118ee400c00c205365"), properties
)

subpayloads = [bytes([1, 2, 3, 4, 5]), bytes(range(6)), bytes(range(7))]
payload = b"".join(bytes([len(part)]) + part for part in subpayloads)
packet = bytes([0x21, 0x09, packet_length])
packet += struct.pack("<I", 1000) + struct.pack("<H", 0) + bytes([0x41])
packet += bytes([0x81]) + struct.pack("<H", 500) + bytes([1, 100, len(payload)])
packet += payload
assert len(packet) == packet_length

data_object = (
    bytes.fromhex("3626b2758e66cf11a6d900aa0062ce6c")
    + struct.pack("<Q", 24 + 26 + len(packet))
    + bytes(16)
    + struct.pack("<Q", 1)
    + bytes([1, 1])
    + packet
)
header_body = file_properties + bytes(stream)
header = (
    bytes.fromhex("3026b2758e66cf11a6d900aa0062ce6c")
    + struct.pack("<Q", 30 + len(header_body))
    + struct.pack("<I", 2)
    + bytes([1, 1])
    + header_body
)
out = bytearray(header + data_object)
struct.pack_into("<Q", out, 54 + 16, len(out))
open(sys.argv[1], "wb").write(out)
PY

flv_size=$(stat -c%s test-data/flv-asf/flv-h264-aac.flv)
head -c $((flv_size * 2 / 3)) test-data/flv-asf/flv-h264-aac.flv \
    > test-data/flv-asf/flv-truncated.flv
asf_size=$(stat -c%s test-data/flv-asf/asf-wmv2-wma2.wmv)
head -c $((asf_size / 2)) test-data/flv-asf/asf-wmv2-wma2.wmv \
    > test-data/flv-asf/asf-truncated.wmv
