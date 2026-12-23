"""Translates libvpx's 1-D inverse transforms (vpx_dsp/inv_txfm.c) into Rust.

Usage: python -I gen_txfm.py <libvpx dir> <out .rs file>

The C is regular enough to translate statement by statement. Every variable
becomes an i64, and each assignment narrows the value the way the C type it
is stored in would (int16_t, int, tran_low_t), so the arithmetic is the
reference decoder's, overflow behaviour included."""
import re, sys, os

root, out_path = sys.argv[1], sys.argv[2]
FUNCS = ["idct4_c", "iadst4_c", "idct8_c", "iadst8_c", "idct16_c", "iadst16_c", "idct32_c"]

with open(os.path.join(root, "vpx_dsp/inv_txfm.c"), encoding="utf-8") as f:
    text = f.read()
text = re.sub(r"/\*.*?\*/", " ", text, flags=re.S)
text = re.sub(r"//[^\n]*", " ", text)

with open(os.path.join(root, "vpx_dsp/txfm_common.h"), encoding="utf-8") as f:
    consts = dict(re.findall(r"static const tran_coef_t (\w+) = (\d+);", f.read()))


def body(name):
    m = re.search(r"\nvoid " + name + r"\(const tran_low_t \*input, tran_low_t \*output\) \{", text)
    i = m.end()
    depth = 1
    j = i
    while depth:
        if text[j] == "{":
            depth += 1
        elif text[j] == "}":
            depth -= 1
        j += 1
    return text[i : j - 1]


NARROW = {"int16_t": "i16", "int": "i32", "tran_low_t": "i32", "tran_high_t": None}


def balanced(s, i):
    """Index just past the parenthesised group starting at s[i] == '('."""
    depth = 0
    for j in range(i, len(s)):
        if s[j] == "(":
            depth += 1
        elif s[j] == ")":
            depth -= 1
            if depth == 0:
                return j + 1
    raise SystemExit("unbalanced: " + s)


def expr(s):
    s = s.strip()
    # Casts of a parenthesised expression or of a single operand.
    out = ""
    i = 0
    while i < len(s):
        m = re.match(r"\((int16_t|int|tran_low_t|tran_high_t)\)\s*", s[i:])
        if m:
            j = i + m.end()
            ty = NARROW[m.group(1)]
            if s[j] == "(":
                k = balanced(s, j)
                inner = expr(s[j + 1 : k - 1])
                i = k
            else:
                m2 = re.match(r"[A-Za-z_]\w*(\[[^\]]*\])?", s[j:])
                k = j + m2.end()
                if k < len(s) and s[k] == "(":
                    # A cast of a call: take the call whole.
                    k = balanced(s, k)
                inner = expr(s[j:k])
                i = k
            out += "(%s as %s as i64)" % (inner, ty) if ty else "(%s)" % inner
            continue
        m = re.match(r"(WRAPLOW|dct_const_round_shift)\(", s[i:])
        if m:
            j = i + m.end() - 1
            k = balanced(s, j)
            fn = "wraplow" if m.group(1) == "WRAPLOW" else "round_shift"
            out += "%s(%s)" % (fn, expr(s[j + 1 : k - 1]))
            i = k
            continue
        m = re.match(r"input\[(\d+)\]", s[i:])
        if m:
            out += "(input[%s] as i64)" % m.group(1)
            i += m.end()
            continue
        m = re.match(r"[A-Za-z_]\w*", s[i:])
        if m:
            word = m.group(0)
            out += consts.get(word, word) if word in consts else word
            i += m.end()
            continue
        out += s[i]
        i += 1
    return out


def translate(name):
    lines = []
    types = {}
    for stmt in re.split(r";", body(name)):
        stmt = " ".join(stmt.split())
        if not stmt:
            continue
        m = re.match(r"^if \(!\((.*)\)\) \{ memset\(output, 0, (\d+) \* sizeof\(\*output\)\)$", stmt)
        if m:
            lines.append("if (%s) == 0 {" % m.group(1).replace(" ", "").replace("|", " | "))
            lines.append("    output[..%s].fill(0);" % m.group(2))
            continue
        if stmt == "return":
            lines.append("    return;")
            continue
        if stmt == "}":
            lines.append("}")
            continue
        if stmt.startswith("} "):
            lines.append("}")
            stmt = stmt[2:]
        m = re.match(r"^(const )?(int16_t|int|tran_high_t|tran_low_t) (.*)$", stmt)
        if m:
            ty = m.group(2)
            for decl in m.group(3).split(","):
                decl = decl.strip()
                m2 = re.match(r"^(\w+)\[(\d+)\]$", decl)
                if m2:
                    types[m2.group(1)] = ty
                    lines.append("let mut %s = [0i64; %s];" % (m2.group(1), m2.group(2)))
                    continue
                m2 = re.match(r"^(\w+)(?: = (.*))?$", decl)
                types[m2.group(1)] = ty
                init = m2.group(2)
                value = narrow(expr(init), ty) if init else "0"
                lines.append("let mut %s: i64 = %s;" % (m2.group(1), value))
            continue
        m = re.match(r"^(\w+)(\[\d+\])? = (.*)$", stmt)
        if not m:
            raise SystemExit("can't translate in %s: %r" % (name, stmt))
        var, index, rhs = m.group(1), m.group(2) or "", m.group(3)
        if var == "output":
            lines.append("output%s = (%s) as i32;" % (index, expr(rhs)))
        else:
            lines.append("%s%s = %s;" % (var, index, narrow(expr(rhs), types[var])))
    fn = name[:-2]
    out = ["#[allow(unused_assignments, unused_mut, unused_parens, clippy::all)]",
           "pub fn %s(input: &[i32], output: &mut [i32]) {" % fn]
    out += ["    " + l for l in lines]
    out.append("}")
    return "\n".join(out)


def narrow(e, ty):
    t = NARROW[ty]
    return e if t is None else "((%s) as %s as i64)" % (e, t)


result = [
    "//! VP9's 1-D inverse transforms, translated statement by statement from",
    "//! libvpx's vpx_dsp/inv_txfm.c (Copyright (c) 2015 The WebM project authors,",
    "//! BSD licence) by `video/tools/gen_txfm.py`. Don't edit by hand.",
    "",
    "#[inline(always)]",
    "fn wraplow(x: i64) -> i64 {",
    "    x as i32 as i64",
    "}",
    "",
    "#[inline(always)]",
    "fn round_shift(x: i64) -> i64 {",
    "    (x + (1 << 13)) >> 14",
    "}",
    "",
]
for f in FUNCS:
    result.append(translate(f))
    result.append("")
with open(out_path, "w", encoding="utf-8", newline="\n") as f:
    f.write("\n".join(result))
print("wrote", out_path)
