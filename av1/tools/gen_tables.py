"""Extracts AV1's constants and constant tables from the AV1 specification's
source text into Rust.

Usage: python -I gen_tables.py <av1-spec dir> <out .rs file>

<av1-spec dir> is a checkout of https://github.com/AOMediaCodec/av1-spec (the
Markdown the published specification is built from). Nothing is typed by
hand:

* Constants come from the spec's symbol table (section 3, "Symbols and
  abbreviated terms") and from the value/name tables in the semantics
  (section 6: OBU types, frame types, block sizes, prediction modes,
  reference frames, transform sizes, ...).
* Tables are every C initializer `Name[ dims ] = { ... }` in the spec's code
  blocks (default CDFs, scans, quantizer lookups and matrices, filter taps,
  wedge codebooks, the film grain Gaussian sequence, ...). Symbolic entries
  are replaced by their constant values, the declared dimensions are
  evaluated, and the nesting and element count are checked against them.

Each table becomes a `pub static` with the smallest integer type that holds
its values (CDFs are always u16); each constant a `pub const ...: usize` (or
`isize` when negative)."""
import re, sys, os

spec, out_path = sys.argv[1], sys.argv[2]

def read(name):
    with open(os.path.join(spec, name), encoding="utf-8") as f:
        return f.read()

def unescape(s):
    return (s.replace("\\<", "<").replace("\\>", ">").replace("\\|", "|")
             .replace("\\*", "*").replace("\\_", "_").replace("\\-", "-"))

CONSTS = {}
SOURCES = {}

def define(name, value, where):
    if name in CONSTS and CONSTS[name] != value:
        raise SystemExit("conflicting values for %s: %s (%s) and %s (%s)" % (name, CONSTS[name], SOURCES[name], value, where))
    CONSTS[name] = value
    SOURCES[name] = where

def evaluate(expr):
    expr = unescape(expr).strip()
    if not re.fullmatch(r"[A-Za-z0-9_+\-*/()<> \t]*", expr):
        raise ValueError("bad expression: " + expr)
    def name(m):
        n = m.group(0)
        if n in CONSTS:
            return "(%d)" % CONSTS[n]
        raise KeyError(n)
    py = re.sub(r"\b[A-Za-z_][A-Za-z0-9_]*\b", name, expr)
    py = py.replace("/", "//")
    return int(eval(py, {"__builtins__": {}}, {}))

# 1. The symbol table (section 3). Some values refer to earlier symbols.
pending = []
for line in read("03.symbols.md").splitlines():
    m = re.match(r"\|\s*`([A-Z][A-Z0-9_]*)`\s*\|\s*([^|]+?)\s*\|", line)
    if m:
        pending.append((m.group(1), m.group(2)))
for _ in range(3):
    left = []
    for n, v in pending:
        try:
            define(n, evaluate(v), "symbols")
        except KeyError:
            left.append((n, v))
    pending = left
if pending:
    raise SystemExit("unresolved symbols: %r" % pending)

# 2. Value/name tables in the semantics. A row's name is the first cell that
# is an upper-case identifier, its value the integer cell just before it.
# Rows that pair several names (the CFL sign table) give conflicting values;
# for those, the two-cell rows win.
rows = {}
for line in read("07.bitstream.semantics.md").splitlines():
    if not line.startswith("|"):
        continue
    cells = [unescape(c).strip() for c in line.strip().strip("|").split("|")]
    cells = [c for c in cells if c != ""]
    for i in range(1, len(cells)):
        tok = cells[i].split()[0] if cells[i].split() else ""
        tok = tok.rstrip(".")
        if re.fullmatch(r"[A-Z][A-Z0-9_]*[A-Z0-9]", tok) and re.fullmatch(r"-?\d+", cells[i - 1]) and tok not in ("N", "Y"):
            rows.setdefault(tok, []).append((int(cells[i - 1]), len(cells)))
            break
for n, vals in rows.items():
    values = set(v for v, _ in vals)
    if len(values) > 1:
        values = set(v for v, k in vals if k == 2)
    if len(values) != 1:
        raise SystemExit("can't resolve %s: %r" % (n, vals))
    if n in CONSTS:
        continue
    define(n, values.pop(), "semantics")

# Name/value tables in the decoding process (wedge directions, the ADST's
# sine constants): rows `| NAME | value`.
for line in read("08.decoding.process.md").splitlines():
    m = re.match(r"\|\s*([A-Z][A-Z0-9_]*[A-Z0-9])\s*\|\s*(-?\d+)\s*\|?\s*$", line)
    if m:
        define(m.group(1), int(m.group(2)), "decoding process")

# 3. Tables: every `Name[ dims ] = { ... }` in a code block of the spec.
FILES = ["06.bitstream.syntax.md", "07.bitstream.semantics.md", "08.decoding.process.md",
         "09.parsing.process.md", "10.additional.tables.md"]
TABLES = {}
ORDER = []

def parse_init(text, i):
    """Parses a brace initializer starting at text[i] == '{'; returns (value, end)."""
    assert text[i] == "{"
    i += 1
    items = []
    tok = ""
    while True:
        c = text[i]
        if c == "{":
            v, i = parse_init(text, i)
            items.append(v)
            continue
        if c == "}" or c == ",":
            if tok.strip():
                parts = [p for p in tok.split("\n") if p.strip()]
                if len(parts) > 1:
                    # The spec's source misses a comma at a line end
                    # (Split_Tx_Size has "TX_32X32" then "TX_4X8,").
                    print("note: missing comma between %r" % [p.strip() for p in parts])
                    items.extend(evaluate(p) for p in parts)
                else:
                    items.append(evaluate(tok))
            tok = ""
            i += 1
            if c == "}":
                return items, i
            continue
        tok += c
        i += 1

def shape_ok(v, dims):
    if not dims:
        return isinstance(v, int)
    return isinstance(v, list) and len(v) == dims[0] and all(shape_ok(x, dims[1:]) for x in v)

for fname in FILES:
    text = unescape(read(fname))
    # Code blocks only (fenced by ~~~), with comments removed.
    for block in re.findall(r"~~~+[^\n]*\n(.*?)\n\s*~~~+", text, flags=re.S):
        block = re.sub(r"/\*.*?\*/", " ", block, flags=re.S)
        block = re.sub(r"//[^\n]*", " ", block)
        for m in re.finditer(r"\b([A-Z][a-z0-9]*(?:_[A-Za-z0-9]+)*)\s*((?:\[[^\]]*\]\s*)+)=\s*\{", block):
            name = m.group(1)
            dims = [evaluate(d) for d in re.findall(r"\[([^\]]*)\]", m.group(2))]
            value, _ = parse_init(block, m.end() - 1)
            if not shape_ok(value, dims):
                raise SystemExit("%s: initializer doesn't match dimensions %r" % (name, dims))
            if name in TABLES:
                if TABLES[name] != (dims, value):
                    raise SystemExit("table defined twice, differently: " + name)
                continue
            TABLES[name] = (dims, value)
            ORDER.append(name)

def flat(v):
    if isinstance(v, int):
        yield v
    else:
        for x in v:
            yield from flat(x)

def rust_type(name, values):
    if name.endswith("_Cdf"):
        assert min(values) >= 0 and max(values) <= 32768, name
        return "u16"
    lo, hi = min(values), max(values)
    for t, a, b in (("u8", 0, 255), ("i8", -128, 127), ("u16", 0, 65535), ("i16", -32768, 32767)):
        if lo >= a and hi <= b:
            return t
    return "i32"

def rust_value(v, indent):
    if isinstance(v[0], int):
        parts = [str(x) for x in v]
        lines, line = [], ""
        for p in parts:
            if len(line) + len(p) + 2 > 96:
                lines.append(line.rstrip())
                line = ""
            line += p + ", "
        lines.append(line.rstrip())
        if len(lines) == 1 and len(lines[0]) < 80:
            return "[" + lines[0].rstrip(",") + "]"
        pad = " " * (indent + 4)
        return "[\n" + "\n".join(pad + l for l in lines) + "\n" + " " * indent + "]"
    pad = " " * (indent + 4)
    return "[\n" + ",\n".join(pad + rust_value(x, indent + 4) for x in v) + ",\n" + " " * indent + "]"

out = []
out.append("// Generated by av1/tools/gen_tables.py from the AV1 specification's source")
out.append("// (https://github.com/AOMediaCodec/av1-spec). Don't edit by hand.")
out.append("#![allow(dead_code, non_upper_case_globals, clippy::all)]")
out.append("")
out.append("// Constants: section 3's symbol table and section 6's value tables.")
for n in sorted(CONSTS):
    v = CONSTS[n]
    out.append("pub const %s: %s = %d;" % (n, "usize" if v >= 0 else "isize", v))
out.append("")
for name in ORDER:
    dims, value = TABLES[name]
    t = rust_type(name, list(flat(value)))
    ty = t
    for d in reversed(dims):
        ty = "[%s; %d]" % (ty, d)
    out.append("pub static %s: %s = %s;" % (name, ty, rust_value(value, 0)))
    out.append("")
with open(out_path, "w", encoding="utf-8", newline="\n") as f:
    f.write("\n".join(out))
print("%d constants, %d tables -> %s" % (len(CONSTS), len(TABLES), out_path))
