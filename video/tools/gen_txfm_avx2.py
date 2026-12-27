"""Compiles libvpx's 1-D inverse transforms (vpx_dsp/inv_txfm.c) into AVX2
assembly that runs 8 of them side by side, one per 32-bit lane.

Usage: python -I gen_txfm_avx2.py <libvpx dir> <out .rs file>

Each function becomes `<name>_x8(input, output)`: vector k (32 bytes at
offset 4 * n * k, for a transform of n points) holds element k of 8
transforms, so that 8 columns of an n by n block of 32-bit values in rows
are 8 transforms as they lie. Every C statement is
compiled in order: variables live in the stack frame, expressions are
evaluated in YMM registers, multiplications by the cospi/sinpi constants
use `vpmulld`, `dct_const_round_shift` is an add and a shift, and casts to
int16_t (and stores into int16_t arrays) sign-extend the low 16 bits. In
32-bit lanes this is exactly libvpx's arithmetic without high bit depth
(tran_high_t = int32), which gives the same frames as with it on every
valid stream (both pass the same MD5s)."""
import os
import re
import sys

root, out_path = sys.argv[1], sys.argv[2]
FUNCS = ["idct8_c", "iadst8_c", "idct16_c", "iadst16_c", "idct32_c"]

with open(os.path.join(root, "vpx_dsp/inv_txfm.c"), encoding="utf-8") as f:
    text = f.read()
text = re.sub(r"/\*.*?\*/", " ", text, flags=re.S)
text = re.sub(r"//[^\n]*", " ", text)
# idct16_c indexes its input as [16 / 2] and so on.
text = re.sub(r"\[(\d+) / (\d+)\]", lambda m: "[%d]" % (int(m.group(1)) // int(m.group(2))), text)
with open(os.path.join(root, "vpx_dsp/txfm_common.h"), encoding="utf-8") as f:
    CONSTS = {k: int(v) for k, v in re.findall(r"static const tran_coef_t (\w+) = (\d+);", f.read())}


def body(name):
    m = re.search(r"\nvoid " + name + r"\(const tran_low_t \*input, tran_low_t \*output\) \{", text)
    i = j = m.end()
    depth = 1
    while depth:
        depth += {"{": 1, "}": -1}.get(text[j], 0)
        j += 1
    return text[i:j - 1]


# ---- Parsing expressions into trees ----

TOKEN = re.compile(r"\s*(\d+|[A-Za-z_]\w*|[()\[\]+\-*|!,])")


def tokens(s):
    out, pos = [], 0
    s = s.strip()
    while pos < len(s):
        m = TOKEN.match(s, pos)
        if not m:
            sys.exit("can't tokenize: " + s[pos:])
        out.append(m.group(1))
        pos = m.end()
    return out


class Parser:
    def __init__(self, toks):
        self.t, self.i = toks, 0

    def peek(self):
        return self.t[self.i] if self.i < len(self.t) else None

    def take(self, want=None):
        tok = self.t[self.i]
        if want and tok != want:
            sys.exit("expected %s, got %s" % (want, tok))
        self.i += 1
        return tok

    def expr(self):
        node = self.term()
        while self.peek() in ("+", "-"):
            op = self.take()
            node = (op, node, self.term())
        return node

    def term(self):
        node = self.unary()
        while self.peek() == "*":
            self.take()
            node = ("*", node, self.unary())
        return node

    def unary(self):
        if self.peek() == "-":
            self.take()
            inner = self.unary()
            if inner[0] == "const":
                return ("const", -inner[1])
            return ("neg", inner)
        if self.peek() == "(" and self.t[self.i + 1] in ("int16_t", "int", "tran_low_t", "tran_high_t") and self.t[self.i + 2] == ")":
            self.take("(")
            ty = self.take()
            self.take(")")
            return ("cast", ty, self.unary())
        return self.primary()

    def primary(self):
        tok = self.take()
        if tok == "(":
            node = self.expr()
            self.take(")")
            return node
        if tok.isdigit():
            return ("const", int(tok))
        if tok in CONSTS:
            return ("const", CONSTS[tok])
        if tok in ("WRAPLOW", "dct_const_round_shift"):
            self.take("(")
            arg = self.expr()
            self.take(")")
            return ("wrap", arg) if tok == "WRAPLOW" else ("round", arg)
        if self.peek() == "[":
            self.take("[")
            idx = int(self.take())
            self.take("]")
            return ("var", tok, idx)
        return ("var", tok, None)


# ---- Code generation ----

class Gen:
    def __init__(self, name):
        self.name = name
        # Vectors are a row of the n by n block apart.
        self.stride = 4 * int(re.search(r"\d+", name).group())
        self.last_read = -1
        self.first_write = None
        self.lines = []
        self.slots = {}  # (var, index) -> stack offset
        self.types = {}
        self.frame = 0
        self.free = list(range(12))  # ymm0-11 for values; 12-15 scratch

    def slot(self, var, idx):
        key = (var, idx)
        if key not in self.slots:
            self.slots[key] = self.frame
            self.frame += 32
        return self.slots[key]

    def addr(self, var, idx):
        if var == "input":
            self.last_read = len(self.lines)
            return "[rdi + %d]" % (self.stride * idx)
        if var == "output":
            if self.first_write is None:
                self.first_write = len(self.lines)
            return "[rsi + %d]" % (self.stride * idx)
        return "[rsp + %d]" % self.slot(var, idx)

    def reg(self):
        return self.free.pop(0)

    def release(self, r):
        self.free.insert(0, r)

    def emit(self, s):
        self.lines.append(s)

    def gen(self, node):
        kind = node[0]
        if kind == "var":
            r = self.reg()
            self.emit("vmovdqu ymm%d, %s" % (r, self.addr(node[1], node[2])))
            return r
        if kind == "const":
            r = self.reg()
            self.emit("vmovdqu ymm%d, %s" % (r, konst(node[1])))
            return r
        if kind == "neg":
            r = self.gen(node[1])
            self.emit("vpxor ymm12, ymm12, ymm12")
            self.emit("vpsubd ymm%d, ymm12, ymm%d" % (r, r))
            return r
        if kind == "cast":
            r = self.gen(node[2])
            if node[1] == "int16_t":
                self.emit("vpslld ymm%d, ymm%d, 16" % (r, r))
                self.emit("vpsrad ymm%d, ymm%d, 16" % (r, r))
            return r
        if kind == "wrap":
            return self.gen(node[1])
        if kind == "round":
            r = self.gen(node[1])
            self.emit("vpaddd ymm%d, ymm%d, %s" % (r, r, konst(8192)))
            self.emit("vpsrad ymm%d, ymm%d, 14" % (r, r))
            return r
        op, a, b = node
        if op == "*":
            # One side is a constant in this code.
            if a[0] == "const":
                a, b = b, a
            if b[0] != "const":
                sys.exit("product of two variables in " + self.name)
            r = self.gen(a)
            self.emit("vpmulld ymm%d, ymm%d, %s" % (r, r, konst(b[1])))
            return r
        r = self.gen(a)
        instr = "vpaddd" if op == "+" else "vpsubd"
        if b[0] == "var":
            self.emit("%s ymm%d, ymm%d, %s" % (instr, r, r, self.addr(b[1], b[2])))
        else:
            q = self.gen(b)
            self.emit("%s ymm%d, ymm%d, ymm%d" % (instr, r, r, q))
            self.release(q)
        return r

    def statement(self, stmt):
        stmt = " ".join(stmt.split())
        if not stmt or stmt in ("return", "}"):
            return
        if stmt.startswith("if ("):
            return  # the all-zero early return: computing gives zeros too
        if stmt.startswith("memset"):
            return
        m = re.match(r"^(const )?(int16_t|int|tran_high_t|tran_low_t) (.*)$", stmt)
        if m:
            ty = m.group(2)
            for decl in m.group(3).split(","):
                decl = decl.strip()
                m2 = re.match(r"^(\w+)\[(\d+)\]$", decl)
                if m2:
                    self.types[m2.group(1)] = ty
                    continue
                m2 = re.match(r"^(\w+)(?: = (.*))?$", decl)
                self.types[m2.group(1)] = ty
                if m2.group(2):
                    self.assign(m2.group(1), None, m2.group(2))
            return
        m = re.match(r"^(\w+)(?:\[(\d+)\])? = (.*)$", stmt)
        if not m:
            sys.exit("can't compile in %s: %r" % (self.name, stmt))
        self.assign(m.group(1), int(m.group(2)) if m.group(2) else None, m.group(3))

    def assign(self, var, idx, rhs):
        tree = Parser(tokens(rhs)).expr()
        r = self.gen(tree)
        if self.types.get(var) == "int16_t" and tree[:2] != ("cast", "int16_t"):
            self.emit("vpslld ymm%d, ymm%d, 16" % (r, r))
            self.emit("vpsrad ymm%d, ymm%d, 16" % (r, r))
        self.emit("vmovdqu %s, ymm%d" % (self.addr(var, idx), r))
        self.release(r)
        assert len(self.free) == 12, self.name


CONST_LIST = []


def konst(value):
    if value not in CONST_LIST:
        CONST_LIST.append(value)
    return "[rip + {k} + %d]" % (32 * CONST_LIST.index(value))


fns = []
for name in FUNCS:
    g = Gen(name)
    src = body(name)
    # Split into statements; blocks of the early return are skipped above.
    for stmt in src.replace("{", ";").replace("}", ";").split(";"):
        g.statement(stmt)
    # Every input is read before the first output is written, so the
    # transform can work in place.
    assert g.first_write is not None and g.last_read < g.first_write, name
    frame = (g.frame + 31) // 32 * 32
    asm = ['"push rbp"', '"mov rbp, rsp"', '"sub rsp, %d"' % frame, '"and rsp, -32"']
    asm += ['"%s"' % line for line in g.lines]
    asm += ['"vzeroupper"', '"mov rsp, rbp"', '"pop rbp"', '"ret"']
    fns.append((name[:-2] + "_x8", asm))

out = [
    "//! VP9's 1-D inverse transforms in AVX2 assembly, eight at a time (one",
    "//! per 32-bit lane), compiled statement by statement from libvpx's",
    "//! vpx_dsp/inv_txfm.c (Copyright (c) 2015 The WebM project authors, BSD",
    "//! licence) by `video/tools/gen_txfm_avx2.py`. Don't edit by hand.",
    "",
    "use core::arch::naked_asm;",
    "",
    "/// The constants, each in all 8 lanes (read by the assembly).",
    "#[repr(align(32))]",
    "#[allow(dead_code)]",
    "pub struct Consts(pub [i32; %d]);" % (8 * len(CONST_LIST)),
    "",
    "pub static K: Consts = Consts([%s]);" % ", ".join(str(v) for v in CONST_LIST for _ in range(8)),
    "",
]
for fname, asm in fns:
    out.append("/// Vector k (32 bytes at %d * k) of `input` and `output` holds element k" % (4 * int(re.search(r"\d+", fname).group())))
    out.append("/// of 8 transforms. `input` and `output` may be the same.")
    out.append("///")
    out.append("/// # Safety")
    out.append("/// AVX2 must be available, and both must hold the transform's vectors.")
    out.append("#[unsafe(naked)]")
    out.append("pub unsafe extern \"sysv64\" fn %s(input: *const i32, output: *mut i32) {" % fname)
    out.append("    naked_asm!(")
    for line in asm:
        out.append("        %s," % line)
    out.append("        k = sym K,")
    out.append("    );")
    out.append("}")
    out.append("")
with open(out_path, "w", encoding="utf-8", newline="\n") as f:
    f.write("\n".join(out))
print("wrote", out_path, sum(len(a) for _, a in fns), "instructions")
