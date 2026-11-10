#!/usr/bin/python3
"""Generate src/tables.rs and src/cdf.rs from the normative AV1 specification.

Usage: gen_tables.py <av1-spec checkout> <crate src dir>

Only constant data is transcribed (constants, enumerations, lookup tables and
default CDFs); the decoding processes are written by hand. The specification
source is github.com/AOMediaCodec/av1-spec; the commit used is recorded in the
generated header.
"""
import re
import subprocess
import sys
from pathlib import Path

spec = Path(sys.argv[1])
out = Path(sys.argv[2])
commit = subprocess.run(['git', '-C', str(spec), 'rev-parse', 'HEAD'], capture_output=True,
                        text=True, check=True).stdout.strip()

consts = {}
# Enumerations in the semantics: "| value | NAME".
for line in (spec / '07.bitstream.semantics.md').read_text().splitlines():
    m = re.match(r'^\|\s*-?\d+\s*\|\s*(-?\d+)\s*\|\s*([A-Z][A-Z0-9_]+)\s*(\||$)', line)
    if m:
        consts.setdefault(m.group(2), int(m.group(1)))
        continue
    m = re.match(r'^\|\s*(-?\d+)\s*\|\s*([A-Z][A-Z0-9_]+)\s*(\||$)', line)
    if m and not m.group(2).startswith('CFL_SIGN'):
        consts.setdefault(m.group(2), int(m.group(1)))
# Name-first tables in the decoding process: "| NAME | value".
for line in (spec / '08.decoding.process.md').read_text().splitlines():
    m = re.match(r'^\|\s*([A-Z][A-Z0-9_]+)\s*\|\s*(-?\d+)\s*\|?\s*$', line)
    if m:
        consts.setdefault(m.group(1), int(m.group(2)))
# Symbol table: "| `NAME` | value |" (values may be expressions).
pending = []
for line in (spec / '03.symbols.md').read_text().splitlines():
    m = re.match(r'^\|\s*`([A-Z][A-Z0-9_]+)`\s*\|\s*([^|]+)\|', line)
    if m:
        pending.append((m.group(1), m.group(2).strip()))


def evaluate(expr):
    expr = expr.replace('\\', '').strip()
    names = {k: v for k, v in consts.items()}
    py = re.sub(r'\b([A-Za-z_][A-Za-z0-9_]*)\b', lambda m: 'C["%s"]' % m.group(1), expr)
    py = py.replace('/', '//')
    return int(eval(py, {'C': names}))


for _ in range(4):
    for name, value in pending:
        try:
            consts[name] = evaluate(value)
        except KeyError:
            pass
for name, value in pending:
    if name not in consts:
        raise SystemExit('unresolved constant %s = %s' % (name, value))

SKIP = {'T', 'CurrFrame'}
tables = {}
order = []
files = ['06.bitstream.syntax.md', '07.bitstream.semantics.md', '08.decoding.process.md',
         '09.parsing.process.md', '10.additional.tables.md']
head = re.compile(r'^\s*([A-Z][A-Za-z0-9_]*)\s*((?:\[[^\]]*\]\s*)+)=\s*(.*)$')
for f in files:
    lines = (spec / f).read_text().splitlines()
    i = 0
    while i < len(lines):
        m = head.match(lines[i])
        if not m or m.group(1) in SKIP or '{' not in lines[i] + (lines[i + 1] if i + 1 < len(lines) else ''):
            i += 1
            continue
        name = m.group(1)
        dims = [d.strip() for d in re.findall(r'\[([^\]]*)\]', m.group(2))]
        text = m.group(3).split('//')[0]
        depth = text.count('{') - text.count('}')
        j = i
        while depth > 0 or '{' not in text:
            j += 1
            text += ' ' + lines[j].split('//')[0]
            depth = text.count('{') - text.count('}')
        i = j + 1
        text = re.sub(r'/\*.*?\*/', ' ', text)
        body = text[text.index('{'):text.rindex('}') + 1]
        tokens = re.findall(r'\{|\}|,|[^{},]+', body)
        stack = [[]]
        for tok in tokens:
            if tok == '{':
                stack.append([])
            elif tok == '}':
                done = stack.pop()
                stack[-1].append(done)
            elif tok == ',':
                pass
            else:
                tok = tok.strip()
                if tok:
                    try:
                        if re.fullmatch(r'[A-Za-z0-9_]+(\s+[A-Za-z0-9_]+)+', tok):
                            # Missing comma in the specification text.
                            stack[-1].extend(evaluate(t) for t in tok.split())
                        else:
                            stack[-1].append(evaluate(tok))
                    except Exception:
                        stack = None
                        break
        if stack is None:
            print('skipped non-table', name, file=sys.stderr)
            continue
        if len(stack) != 1 or len(stack[0]) != 1:
            print('skipped malformed', name, file=sys.stderr)
            continue
        value = stack[0][0]
        if name in tables:
            if tables[name][1] != value:
                raise SystemExit('conflicting definitions of ' + name)
            continue
        tables[name] = (dims, value)
        order.append(name)


def shape(v):
    if isinstance(v, list):
        inner = [shape(x) for x in v]
        if any(s != inner[0] for s in inner):
            return None
        return [len(v)] + inner[0]
    return []


def flat(v):
    return [y for x in v for y in flat(x)] if isinstance(v, list) else [v]


def reshape(values, dims):
    if not dims:
        return values[0]
    step = len(values) // dims[0]
    return [reshape(values[k * step:(k + 1) * step], dims[1:]) for k in range(dims[0])]


rust = ['// Generated by tools/gen_tables.py from the AV1 specification', '// (github.com/AOMediaCodec/av1-spec ' + commit + ').',
        '// Do not edit by hand.', '#![allow(dead_code, clippy::all)]', '']
for name in sorted(consts):
    rust.append('pub const %s: i32 = %d;' % (name, consts[name]))
rust.append('')
types = {}
for name in order:
    dims, value = tables[name]
    s = shape(value)
    declared = [evaluate(d) for d in dims if d]
    if s is None or (declared and len(s) < len(declared)):
        values = flat(value)
        total = 1
        for d in declared:
            total *= d
        if total != len(values):
            raise SystemExit('cannot shape %s: %s vs %d' % (name, declared, len(values)))
        value = reshape(values, declared)
        s = declared
    values = flat(value)
    lo, hi = min(values), max(values)
    if name.endswith('_Cdf'):
        ty = 'u16'
    elif lo >= 0 and hi < 256:
        ty = 'u8'
    elif lo >= -128 and hi < 128:
        ty = 'i8'
    elif lo >= 0 and hi < 65536:
        ty = 'u16'
    elif lo >= -32768 and hi < 32768:
        ty = 'i16'
    else:
        ty = 'i32'
    rty = ty
    for d in reversed(s):
        rty = '[%s; %d]' % (rty, d)
    types[name] = (ty, s)

    def emit(v):
        if isinstance(v, list):
            return '[' + ', '.join(emit(x) for x in v) + ']'
        return str(v)

    # A table whose upper-case name equals a symbol (Max_Tx_Depth versus
    # MAX_TX_DEPTH) keeps a _TABLE suffix.
    rname = name.upper() + ('_TABLE' if name.upper() in consts else '')
    rust.append('pub const %s: %s = %s;' % (rname, rty, emit(value)))
(out / 'tables.rs').write_text('\n'.join(rust) + '\n')

# CDF context: one field per default CDF. Coefficient CDFs drop the q-context
# dimension, motion vector CDFs gain the MvCtx (and component) dimensions.
coeff = ['Txb_Skip', 'Eob_Pt_16', 'Eob_Pt_32', 'Eob_Pt_64', 'Eob_Pt_128', 'Eob_Pt_256',
         'Eob_Pt_512', 'Eob_Pt_1024', 'Eob_Extra', 'Dc_Sign', 'Coeff_Base_Eob', 'Coeff_Base', 'Coeff_Br']
mv_comp = ['Mv_Class0_Bit', 'Mv_Class0_Hp', 'Mv_Sign', 'Mv_Bit', 'Mv_Hp']
mv_plain = ['Mv_Joint', 'Mv_Class', 'Mv_Fr', 'Mv_Class0_Fr']
fields = []
for name in order:
    if not name.startswith('Default_') or not name.endswith('_Cdf'):
        continue
    base = name[len('Default_'):-len('_Cdf')]
    ty, s = types[name]
    field = base.lower()
    if base in coeff:
        fields.append((field, s[1:], 'coeff', name))
    elif base in mv_comp:
        fields.append((field, [2, 2] + s, 'mvcomp', name))
    elif base in mv_plain:
        fields.append((field, [2] + s, 'mv', name))
    else:
        fields.append((field, s, 'plain', name))
        if base == 'Delta_Lf':
            fields.append(('delta_lf_multi', [consts['FRAME_LF_COUNT']] + s, 'multi', name))


def rtype(s):
    t = 'u16'
    for d in reversed(s):
        t = '[%s; %d]' % (t, d)
    return t


c = ['// Generated by tools/gen_tables.py; do not edit by hand.', '#![allow(dead_code, clippy::all)]',
     'use crate::tables::*;', '', '#[derive(Clone)]', 'pub struct Cdfs {']
for field, s, kind, name in fields:
    c.append('    pub %s: %s,' % (field, rtype(s)))
c += ['}', '', 'impl Cdfs {', '    /// Default CDFs, with coefficient CDFs for quantizer context `q`.',
      '    pub fn new(q: usize) -> Box<Self> {', '        Box::new(Self {']
for field, s, kind, name in fields:
    n = name.upper()
    if kind == 'coeff':
        c.append('            %s: %s[q],' % (field, n))
    elif kind == 'mvcomp':
        c.append('            %s: [[%s; 2]; 2],' % (field, n))
    elif kind in ('mv', 'multi'):
        c.append('            %s: [%s; %d],' % (field, n, s[0]))
    else:
        c.append('            %s: %s,' % (field, n))
c += ['        })', '    }', '    /// init_coeff_cdfs for quantizer context `q`.',
      '    pub fn init_coeff(&mut self, q: usize) {']
for field, s, kind, name in fields:
    if kind == 'coeff':
        c.append('        self.%s = %s[q];' % (field, name.upper()))
c += ['    }', '    /// Sets the adaptation counter (last entry) of every CDF to zero.',
      '    pub fn reset_counters(&mut self) {']
for field, s, kind, name in fields:
    expr = 'self.%s' % field
    indent = '        '
    lines = []
    for level in range(len(s) - 1):
        var = 'v%d' % level
        lines.append(indent + 'for %s in %s.iter_mut() {' % (var, expr))
        expr = var
        indent += '    '
    lines.append(indent + '%s[%d] = 0;' % (expr, s[-1] - 1))
    for level in range(len(s) - 1):
        indent = indent[:-4]
        lines.append(indent + '}')
    c += lines
c += ['    }', '}']
(out / 'cdf.rs').write_text('\n'.join(c) + '\n')
print('%d constants, %d tables, %d cdf fields, spec %s' % (len(consts), len(order), len(fields), commit))
