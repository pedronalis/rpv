#!/usr/bin/env python3
"""Emit Rust CAVLC table source from the H.264 spec text dump (pdftotext -layout).

The dump lives in target/ref/h264-spec.txt (Rec. ITU-T H.264 08/2021, Tables
9-5, 9-7, 9-8, 9-9(a), 9-10).  Codes are transcribed verbatim (spaces inside a
code are removed); each table is checked for prefix freeness and completeness.
"""
import re
import sys

SPEC = "target/ref/h264-spec.txt"
OUT = "crates/rpv-h264sw/src/cavlc_tables.rs"


def rows(begin, end):
    with open(SPEC, "r", encoding="utf-8") as f:
        text = f.read().splitlines()
    start = next(i for i, l in enumerate(text) if begin in l)
    stop = next(i for i, l in enumerate(text[start:], start) if end in l)
    return text[start:stop]


def tokens(line):
    # columns are separated by 2+ spaces; codes may contain single spaces
    return [c.replace(" ", "") for c in re.split(r"\s{2,}", line.strip()) if c]


def check_prefix_free(name, codes):
    # codes: list of (value_tag, bitstring)
    bits = [b for _, b in codes]
    for i, (tag_i, b_i) in enumerate(codes):
        for j, (tag_j, b_j) in enumerate(codes):
            if i != j and b_j.startswith(b_i):
                sys.exit(f"{name}: {tag_j} {b_j} has prefix of {tag_i} {b_i}")


def emit_coeff_token():
    # Table 9-5 spans three page fragments with a (TO, TC) header pair.
    body = rows("TrailingOnes            TotalCoeff", "9.2.2")
    entries = {k: [] for k in range(5)}  # 0..3 classes, 4 = chroma DC (nC -1)
    for line in body:
        t = tokens(line)
        if len(t) < 8 or not t[0].isdigit() or not t[1].isdigit():
            continue
        if len(t) == 8:  # TO TC + 6 code columns
            to, tc = int(t[0]), int(t[1])
            cols = t[2:]
        elif len(t) == 7 and t[0].isdigit() and t[1].isdigit():
            continue
        else:
            continue
        for cls, code in zip(range(5), cols):
            if re.fullmatch(r"[01]+", code):
                entries[cls].append((to, tc, code))
    names = ["COEFF_TOKEN_N0", "COEFF_TOKEN_N2", "COEFF_TOKEN_N4",
             "COEFF_TOKEN_N8", "COEFF_TOKEN_CHROMA_DC"]
    out = []
    for cls in range(5):
        seen = {(to, tc): code for to, tc, code in entries[cls]}
        max_tc = 4 if cls == 4 else 16
        want = [(to, tc) for tc in range(max_tc + 1) for to in range(min(4, tc + 1))]
        for key in want:
            if key not in seen:
                sys.exit(f"class {cls}: missing {key}")
        codes = [(f"({to},{tc})", seen[(to, tc)]) for to, tc in want]
        check_prefix_free(names[cls], codes)
        label = "nC == -1 (chroma DC 4:2:0)" if cls == 4 else "column %d" % [0, 2, 4, 8][min(cls, 3)]
        out.append(f"/// Table 9-5, {label}: (TrailingOnes, TotalCoeff, code).")
        out.append(f"pub const {names[cls]}: [(u8, u8, &str); {len(want)}] = [")
        for to, tc in want:
            code = seen[(to, tc)]
            out.append(f"    ({to}, {tc}, \"{code}\"),")
        out.append("];\n")
    return out


def emit_total_zeros():
    cols = {}  # tzVlcIndex -> {tz: code}
    # Table 9-7: tzVlcIndex 1..=7 (tz + 7 code columns)
    body = rows("total_zeros                                             tzVlcIndex",
               "Table 9-8")
    for line in body:
        t = tokens(line)
        if len(t) != 8 or not t[0].isdigit():
            continue
        tz = int(t[0])
        for idx, code in zip(range(1, 8), t[1:]):
            if not re.fullmatch(r"[01]+", code):
                continue
            cols.setdefault(idx, {})[tz] = code
    # Table 9-8: tzVlcIndex 8..=15 (tz + 8 code columns)
    body = rows("     Table 9-8 – total_zeros tables for 4x4 blocks with tzVlcIndex 8 to 15",
               "Table 9-9")
    for line in body:
        t = tokens(line)
        if len(t) != 9 or not t[0].isdigit():
            continue
        tz = int(t[0])
        for idx, code in zip(range(8, 16), t[1:]):
            if not re.fullmatch(r"[01]+", code):
                continue
            cols.setdefault(idx, {})[tz] = code
    out = ["/// Tables 9-7 and 9-8: total_zeros for 4x4 blocks, index 1..=15."]
    out.append("pub const TOTAL_ZEROS: [[(u8, &str); 16]; 15] = [")
    for idx in range(1, 16):
        table = cols.get(idx)
        if not table:
            sys.exit(f"total_zeros: missing tzVlcIndex {idx}")
        codes = [(f"tz{tz}", code) for tz, code in sorted(table.items())]
        check_prefix_free(f"TOTAL_ZEROS[{idx}]", codes)
        maxtz = max(table)
        entries = [table.get(tz, "-") for tz in range(16)]
        if any(e == "-" for e in entries[: maxtz + 1]):
            sys.exit(f"total_zeros {idx}: hole below max")
        out.append("    [")
        for tz in range(maxtz + 1):
            out.append(f"        ({tz}, \"{table[tz]}\"),")
        for _ in range(maxtz + 1, 16):
            out.append("        (0, \"\"),")
        out.append("    ],")
    out.append("];\n")
    return out


def emit_chroma_dc_zeros():
    body = rows("(a) Chroma DC 2x2 block", "(b) Chroma DC 2x4 block")
    cols = {}
    for line in body:
        t = tokens(line)
        if len(t) != 4 or not t[0].isdigit():
            continue
        tz = int(t[0])
        for idx, code in zip(range(1, 4), t[1:]):
            if re.fullmatch(r"[01]+", code):
                cols.setdefault(idx, {})[tz] = code
    out = ["/// Table 9-9(a): total_zeros for the chroma DC 2x2 block, index 1..=3."]
    out.append("pub const CHROMA_DC_TOTAL_ZEROS: [[(u8, &str); 4]; 3] = [")
    for idx in range(1, 4):
        table = cols.get(idx)
        if not table:
            sys.exit(f"chroma dc zeros: missing {idx}")
        check_prefix_free(f"CHROMA_DC_TOTAL_ZEROS[{idx}]",
                          [(f"tz{tz}", c) for tz, c in table.items()])
        out.append("    [")
        for tz in range(max(table) + 1):
            out.append(f"        ({tz}, \"{table[tz]}\"),")
        for _ in range(max(table) + 1, 4):
            out.append("        (0, \"\"),")
        out.append("    ],")
    out.append("];\n")
    return out


def emit_run_before():
    body = rows("run_before   zerosLeft", "9.2.4")
    cols = {}
    header = next(l for l in body if re.search(r"\b1\s+2\s+3\s+4\s+5\s+6\s+>6\b", l))
    starts = [m.start() for m in re.finditer(r"\S+", header)][-7:]
    bounds = starts + [None]
    for line in body:
        t = tokens(line)
        if not t or not t[0].isdigit():
            continue
        run = int(t[0])
        if run > 14:
            continue
        for zl in range(7):
            cell = line[bounds[zl]:bounds[zl + 1]].replace(" ", "")
            if re.fullmatch(r"[01]+", cell):
                cols.setdefault(zl, {})[run] = cell
    out = ["/// Table 9-10: run_before per zerosLeft column (1..=6, then >6)."]
    out.append("pub const RUN_BEFORE: [[(u8, &str); 15]; 7] = [")
    for zl in range(7):
        table = cols.get(zl)
        if not table:
            sys.exit(f"run_before: missing zerosLeft {zl}")
        check_prefix_free(f"RUN_BEFORE[{zl}]",
                          [(f"r{r}", c) for r, c in table.items()])
        out.append("    [")
        for run in range(max(table) + 1):
            out.append(f"        ({run}, \"{table[run]}\"),")
        for _ in range(max(table) + 1, 15):
            out.append("        (0, \"\"),")
        out.append("    ],")
    out.append("];")
    return out


def main():
    out = ["// Generated from the Rec. ITU-T H.264 (08/2021) spec text dump by",
           "// scripts/gen-cavlc-tables.py; codes are the normative VLC bit",
           "// strings of Tables 9-5, 9-7, 9-8, 9-9(a), 9-10, validated for",
           "// prefix freeness and completeness by the generator.",
           "#![allow(clippy::all)]", ""]
    out += emit_coeff_token()
    out += emit_total_zeros()
    out += emit_chroma_dc_zeros()
    out += emit_run_before()
    import os
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    with open(OUT, "w", encoding="utf-8") as f:
        f.write("\n".join(out) + "\n")
    print(f"wrote {OUT}")


main()
