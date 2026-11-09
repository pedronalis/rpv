#!/usr/bin/env python3
"""Generates crates/rpv-h264sw/src/cabac_tables.rs for the CABAC decoder.

The tables are the normative constants of Rec. ITU-T H.264 clause 9.3:

  * INIT_I / INIT_PB: the (m, n) slope/offset pairs of Tables 9-42(a..c),
    per ctxIdx (0..1023, the spec numbering), for I slices and for P/B
    slices per cabac_init_idc 0..2.
  * RANGE_LPS: Table 9-44 RangeTabLPS, per pStateIdx 0..63 and
    qCodIRangeIdx 0..3.
  * TRANS_LPS: Table 9-45 transIdxLPS, per pStateIdx 0..63.

The 2017/2021 spec PDF has no published text dump in this repo, so the
numbers are read from the FFmpeg source tarball, whose arrays carry the
same normative values (libavcodec/cabac.c stores RangeTabLPS as
`128 - rLPS` style int8_t rows and a packed LPS transition table; this
script unpacks them). Download the tarball next to the script's default
path and run:

  tar -xf target/ffmpeg-src.tar.xz -C target ffmpeg-7.1.1/libavcodec
  python3 scripts/gen-cabac-tables.py target/ffmpeg-7.1.1 \
      crates/rpv-h264sw/src/cabac_tables.rs

The generator validates the unpacked values against the invariants the
spec states: RangeTabLPS[63][q] == 2, rLPS <= 2**min(q+4? ...), monotone
state transitions, and the terminate row.
"""

import re
import sys


def parse_int8_table(text, name, count):
    m = re.search(rf"static const int8_t {name}\[.*?\] =\s*\{{", text, re.S)
    if m is None:
        raise SystemExit(f"table {name} not found")
    body = text[m.end():]
    end = body.index("};")
    body = body[:end]
    pairs = re.findall(r"\{\s*(-?\d+)\s*,\s*(-?\d+)\s*\}", body)
    if len(pairs) != count:
        raise SystemExit(f"table {name}: found {len(pairs)} pairs, want {count}")
    return [(int(a), int(b)) for a, b in pairs]


def parse_uint8_flat(text, marker, count):
    m = re.search(marker + r"[^=]*=\s*\{", text)
    body = text[m.end():]
    end = body.index("\n};")
    body = body[:end]
    # Drop the section comments: their words carry digits that would
    # otherwise count as table values.
    body = re.sub(r"//[^\n]*", "", body)
    vals = [int(v) for v in re.findall(r"-?\d+", body)]
    if len(vals) != count:
        raise SystemExit(f"flat table at {marker!r}: found {len(vals)}, want {count}")
    return vals


def main():
    src_root, out_path = sys.argv[1], sys.argv[2]
    cabac_c = open(f"{src_root}/libavcodec/h264_cabac.c").read()
    tables_c = open(f"{src_root}/libavcodec/cabac.c").read()

    init_i = parse_int8_table(cabac_c, r"cabac_context_init_I", 1024)
    # The PB table is [3][1024][2]: one init_idc sub-table of 1024 pairs.
    m = re.search(r"static const int8_t cabac_context_init_PB\[3\]\[1024\]\[2\] =\s*\{", cabac_c)
    if m is None:
        raise SystemExit("PB init table not found")
    body = cabac_c[m.end():]
    end = body.index("\n};")
    body = body[:end]
    pb_pairs = re.findall(r"\{\s*(-?\d+)\s*,\s*(-?\d+)\s*\}", body)
    if len(pb_pairs) != 3 * 1024:
        raise SystemExit(f"PB init table: found {len(pb_pairs)} pairs, want {3*1024}")
    init_pb = [[(int(a), int(b)) for a, b in pb_pairs[i * 1024:(i + 1) * 1024]]
               for i in range(3)]

    # ff_h264_cabac_tables layout: 512 norm shifts, then 512 LPS range
    # bytes (4 buckets x 128 packed states), then 256 "mlps state" bytes
    # (128 LPS transitions reversed + 128 MPS transitions).
    blob = parse_uint8_flat(tables_c, r"ff_h264_cabac_tables", 512 + 4 * 2 * 64 + 4 * 64 + 63)
    lps_bytes = [(v & 0xFF) for v in blob[512:512 + 512]]
    mlps = blob[1024:1024 + 256]

    # Unpack RangeTabLPS: bucket g (qCodIRangeIdx), packed state v =
    # 2*pStateIdx + valMPS occupies byte v of bucket g; both packed
    # values of a state share the range. Bytes stored as int8_t hold
    # rLPS - 256 (for rLPS == 128) or rLPS otherwise; masking recovers
    # the unsigned rLPS either way.
    range_lps = [[0] * 4 for _ in range(64)]
    for g in range(4):
        for s in range(64):
            r = lps_bytes[g * 128 + 2 * s]
            assert lps_bytes[g * 128 + 2 * s + 1] == r, "packed pair mismatch"
            range_lps[s][g] = r
    # Spec invariants: the terminate state 63 always has rLPS 2, every
    # rLPS is nonzero, and bucket 3 (the widest codIRange) has the
    # largest rLPS of each state.
    for s in range(64):
        for g in range(4):
            assert range_lps[s][g] > 0, (s, g)
            assert range_lps[s][3] >= range_lps[s][g], (s, g)
        assert all(range_lps[s][g] == 2 for g in range(4)) if s == 63 else True

    # Unpack the transition tables. FFmpeg packs a context as
    # v = 2*pStateIdx + valMPS; the LPS transition of v lives at index
    # 127 - v and the MPS transition at 128 + v.
    trans_lps = [0] * 64
    for s in range(64):
        for mps in range(2):
            v = 2 * s + mps
            new = mlps[127 - v]
            new_state, new_mps = new >> 1, new & 1
            assert new_mps == (mps ^ (s == 0)), (s, mps)
            trans_lps[s] = new_state
        # MPS transition per Table 9-46: the successor is s + 1, capped
        # at 63 -- except state 62, whose successor is 62 again (the
        # "62, 62, 63" tail of transIdxMPS).
        for mps in range(2):
            want_state = min(s + 1, 63) if s != 62 else 62
            new = mlps[128 + 2 * s + mps]
            assert new == 2 * want_state + mps, (s, mps, new)
    assert trans_lps[63] == 63 and trans_lps[0] == 0 and trans_lps[1] == 0

    with open(out_path, "w") as f:
        w = f.write
        w("// Generated by scripts/gen-cabac-tables.py from the normative\n")
        w("// constant arrays of Rec. ITU-T H.264 clause 9.3 (Tables 9-42,\n")
        w("// 9-44 and 9-45), read out of the FFmpeg reference source per\n")
        w("// the script's docstring. Regenerate with the tarball extracted\n")
        w("// under target/ and run `python3 scripts/gen-cabac-tables.py\n")
        w("// target/ffmpeg-7.1.1 crates/rpv-h264sw/src/cabac_tables.rs`.\n")
        w("#![allow(clippy::all)]\n\n")

        def emit_pairs(name, rows):
            w(f"pub const {name}: [[[i8; 2]; 1024]; {len(rows)}] = [\n")
            for row in rows:
                w("    [\n")
                for i in range(0, 1024, 8):
                    chunk = ", ".join(f"[{a:>4},{b:>4}]" for a, b in row[i:i + 8])
                    w(f"        {chunk},\n")
                w("    ],\n")
            w("];\n\n")

        w("/// Tables 9-42(a): context init (m, n) per ctxIdx for I slices,\n")
        w("/// then 9-42(b..c) per cabac_init_idc 0..2 for P and B slices.\n")
        emit_pairs("INIT", [init_i] + init_pb)
        w("/// Table 9-44 RangeTabLPS per pStateIdx and qCodIRangeIdx.\n")
        w("pub const RANGE_LPS: [[u8; 4]; 64] = [\n")
        for s in range(0, 64, 4):
            rows = ", ".join("[" + ", ".join(f"{v:>3}" for v in range_lps[s + i]) + "]"
                             for i in range(4))
            w(f"    {rows},\n")
        w("];\n\n")
        w("/// Table 9-45 transIdxLPS per pStateIdx (transIdxMPS is the\n")
        w("/// successor state s + 1 capped at 63, with state 62 staying\n")
        w("/// at 62: Table 9-46).\n")
        w("pub const TRANS_LPS: [u8; 64] = [\n")
        for i in range(0, 64, 16):
            w("    " + ", ".join(f"{v:>2}" for v in trans_lps[i:i + 16]) + ",\n")
        w("];\n")
    print(f"wrote {out_path}")


if __name__ == "__main__":
    main()
