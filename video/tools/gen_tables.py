"""Extracts VP9's constant tables from the libvpx source into Rust.

Usage: python -I gen_tables.py <libvpx dir> <out .rs file>

Each table is parsed from its C initializer (nested braces kept, so arrays
that C pads with zeros, like the coefficient probabilities' band 0, come out
right), symbolic names are replaced by their enum values, and the result is
checked against the declared Rust dimensions."""
import re, sys, os

root, out_path = sys.argv[1], sys.argv[2]

ENUMS = {}
for i, n in enumerate("BLOCK_4X4 BLOCK_4X8 BLOCK_8X4 BLOCK_8X8 BLOCK_8X16 BLOCK_16X8 BLOCK_16X16 BLOCK_16X32 BLOCK_32X16 BLOCK_32X32 BLOCK_32X64 BLOCK_64X32 BLOCK_64X64 BLOCK_INVALID".split()):
    ENUMS[n] = i
for i, n in enumerate("TX_4X4 TX_8X8 TX_16X16 TX_32X32 TX_SIZES".split()):
    ENUMS[n] = i
ENUMS["TX_INVALID"] = 4
for i, n in enumerate("PARTITION_NONE PARTITION_HORZ PARTITION_VERT PARTITION_SPLIT PARTITION_INVALID".split()):
    ENUMS[n] = i
for i, n in enumerate("DC_PRED V_PRED H_PRED D45_PRED D135_PRED D117_PRED D153_PRED D207_PRED D63_PRED TM_PRED NEARESTMV NEARMV ZEROMV NEWMV".split()):
    ENUMS[n] = i
for i, n in enumerate("MV_JOINT_ZERO MV_JOINT_HNZVZ MV_JOINT_HZVNZ MV_JOINT_HNZVNZ".split()):
    ENUMS[n] = i
for i in range(11):
    ENUMS["MV_CLASS_%d" % i] = i
for i, n in enumerate("EIGHTTAP EIGHTTAP_SMOOTH EIGHTTAP_SHARP".split()):
    ENUMS[n] = i
for i, n in enumerate("BOTH_ZERO ZERO_PLUS_PREDICTED BOTH_PREDICTED NEW_PLUS_NON_INTRA BOTH_NEW INTRA_PLUS_NON_INTRA BOTH_INTRA".split()):
    ENUMS[n] = i
ENUMS["INVALID_CASE"] = 9
for i, n in enumerate("DCT_DCT ADST_DCT DCT_ADST ADST_ADST".split()):
    ENUMS[n] = i


def strip_comments(s):
    s = re.sub(r"/\*.*?\*/", " ", s, flags=re.S)
    s = re.sub(r"//[^\n]*", " ", s)
    # vp9_inter_mode_tree numbers inter modes from NEARESTMV.
    return re.sub(r"INTER_OFFSET\((\w+)\)", lambda m: str(ENUMS[m.group(1)] - ENUMS["NEARESTMV"]), s)


def initializer(text, name):
    """The text between the braces of `name ... = { ... };`."""
    m = re.search(r"\b" + re.escape(name) + r"\b[^=;]*=\s*\{", text)
    if not m:
        raise SystemExit("not found: " + name)
    i = m.end() - 1
    depth = 0
    for j in range(i, len(text)):
        if text[j] == "{":
            depth += 1
        elif text[j] == "}":
            depth -= 1
            if depth == 0:
                return text[i : j + 1]
    raise SystemExit("unbalanced: " + name)


def parse(s):
    """Nested lists of ints from a C brace initializer."""
    tokens = re.findall(r"\{|\}|,|[^{},\s][^{},]*", s)
    pos = 0

    def value(tok):
        tok = tok.strip()
        tok = re.sub(r"(?<=[0-9a-fA-F])(ULL|UL|LL|U|L)\b", "", tok)
        neg = tok.startswith("-")
        body = tok[1:].strip() if neg else tok
        if body in ENUMS:
            v = ENUMS[body]
        else:
            v = int(body, 0)
        return -v if neg else v

    def node():
        nonlocal pos
        if tokens[pos] == "{":
            pos += 1
            items = []
            while tokens[pos] != "}":
                if tokens[pos] == ",":
                    pos += 1
                    continue
                items.append(node())
            pos += 1
            return items
        tok = tokens[pos]
        pos += 1
        return value(tok)

    return node()


def flatten(x):
    if isinstance(x, list):
        for y in x:
            yield from flatten(y)
    else:
        yield x


def shape(x, dims):
    """Fits a parsed initializer to `dims`, padding with zeros like C does,
    either keeping the braces' nesting or, for a flat initializer, filling in
    order."""
    if not dims:
        if isinstance(x, list):
            if len(x) != 1:
                raise SystemExit("scalar expected")
            return shape(x[0], dims)
        return x
    if isinstance(x, list) and all(not isinstance(y, list) for y in x) and len(dims) > 1:
        flat = list(x)
        total = 1
        for d in dims:
            total *= d
        if len(flat) > total:
            raise SystemExit("too many values")
        flat += [0] * (total - len(flat))

        def build(off, ds):
            if len(ds) == 1:
                return flat[off : off + ds[0]]
            step = 1
            for d in ds[1:]:
                step *= d
            return [build(off + k * step, ds[1:]) for k in range(ds[0])]

        return build(0, dims)
    if not isinstance(x, list):
        raise SystemExit("list expected")
    if len(x) > dims[0]:
        raise SystemExit("too many entries: %d > %d" % (len(x), dims[0]))
    items = [shape(y, dims[1:]) for y in x]
    while len(items) < dims[0]:
        items.append(shape([0], dims[1:]) if len(dims) > 1 else 0)
    return items


def zeros(dims):
    return 0 if not dims else [zeros(dims[1:]) for _ in range(dims[0])]


def rust_value(v, elem, indent):
    if isinstance(v, list):
        if all(not isinstance(y, list) for y in v):
            fmt = (lambda n: "0x%x" % n) if elem in ("u64",) and any(abs(n) > 65535 for n in v) else str
            parts = [fmt(n) for n in v]
            lines, line = [], ""
            for p in parts:
                if len(line) + len(p) + 2 > 92:
                    lines.append(line.rstrip())
                    line = ""
                line += p + ", "
            lines.append(line.rstrip())
            if len(lines) == 1:
                return "[" + lines[0].rstrip(",") + "]"
            pad = " " * (indent + 4)
            return "[\n" + "\n".join(pad + l for l in lines) + "\n" + " " * indent + "]"
        pad = " " * (indent + 4)
        return "[\n" + "\n".join(pad + rust_value(y, elem, indent + 4) + "," for y in v) + "\n" + " " * indent + "]"
    return str(v)


def rust_type(elem, dims):
    t = elem
    for d in reversed(dims):
        t = "[%s; %d]" % (t, d)
    return t


sources = {}


def src(rel):
    if rel not in sources:
        with open(os.path.join(root, rel), encoding="utf-8") as f:
            sources[rel] = strip_comments(f.read())
    return sources[rel]


out = []
out.append("//! VP9's constant tables, generated from the libvpx source (the reference")
out.append("//! decoder; Copyright (c) 2010 The WebM project authors, BSD licence) by")
out.append("//! `video/tools/gen_tables.py`. Don't edit by hand.")
out.append("")
out.append("#![allow(clippy::all)]")
out.append("")


def table(rel, cname, rname, elem, dims, check=None):
    v = shape(parse(initializer(src(rel), cname)), dims)
    if check:
        check(v)
    out.append("// %s: %s" % (rel.replace("\\", "/"), cname))
    out.append("pub static %s: %s = %s;" % (rname, rust_type(elem, dims), rust_value(v, elem, 0)))
    out.append("")
    return v


E = "vp9/common/vp9_entropy.c"
table(E, "vp9_cat1_prob", "CAT1_PROB", "u8", [1])
table(E, "vp9_cat2_prob", "CAT2_PROB", "u8", [2])
table(E, "vp9_cat3_prob", "CAT3_PROB", "u8", [3])
table(E, "vp9_cat4_prob", "CAT4_PROB", "u8", [4])
table(E, "vp9_cat5_prob", "CAT5_PROB", "u8", [5])
table(E, "vp9_cat6_prob", "CAT6_PROB", "u8", [14])
table(E, "vp9_coefband_trans_8x8plus", "COEFBAND_8X8PLUS", "u8", [1024])
table(E, "vp9_coefband_trans_4x4", "COEFBAND_4X4", "u8", [16])
table(E, "vp9_pareto8_full", "PARETO8_FULL", "u8", [255, 8])
for n in ("4x4", "8x8", "16x16", "32x32"):
    table(E, "default_coef_probs_" + n, "DEFAULT_COEF_PROBS_" + n.upper(), "u8", [2, 2, 6, 6, 3])

M = "vp9/common/vp9_entropymode.c"
table(M, "vp9_kf_y_mode_prob", "KF_Y_MODE_PROB", "u8", [10, 10, 9])
table(M, "vp9_kf_uv_mode_prob", "KF_UV_MODE_PROB", "u8", [10, 9])
table(M, "default_if_y_probs", "DEFAULT_IF_Y_PROBS", "u8", [4, 9])
table(M, "default_if_uv_probs", "DEFAULT_IF_UV_PROBS", "u8", [10, 9])
table(M, "vp9_kf_partition_probs", "KF_PARTITION_PROBS", "u8", [16, 3])
table(M, "default_partition_probs", "DEFAULT_PARTITION_PROBS", "u8", [16, 3])
table(M, "default_inter_mode_probs", "DEFAULT_INTER_MODE_PROBS", "u8", [7, 3])
table(M, "default_intra_inter_p", "DEFAULT_INTRA_INTER_P", "u8", [4])
table(M, "default_comp_inter_p", "DEFAULT_COMP_INTER_P", "u8", [5])
table(M, "default_comp_ref_p", "DEFAULT_COMP_REF_P", "u8", [5])
table(M, "default_single_ref_p", "DEFAULT_SINGLE_REF_P", "u8", [5, 2])
table(M, "default_skip_probs", "DEFAULT_SKIP_PROBS", "u8", [3])
table(M, "default_switchable_interp_prob", "DEFAULT_SWITCHABLE_INTERP_PROB", "u8", [4, 2])
tx = parse(initializer(src(M), "default_tx_probs"))
# struct tx_probs { p32x32[2][3]; p16x16[2][2]; p8x8[2][1]; }
out.append("// %s: default_tx_probs (struct tx_probs: p32x32, p16x16, p8x8)" % M)
out.append("pub static DEFAULT_TX_PROBS_32X32: [[u8; 3]; 2] = %s;" % rust_value(shape(tx[0], [2, 3]), "u8", 0))
out.append("pub static DEFAULT_TX_PROBS_16X16: [[u8; 2]; 2] = %s;" % rust_value(shape(tx[1], [2, 2]), "u8", 0))
out.append("pub static DEFAULT_TX_PROBS_8X8: [[u8; 1]; 2] = %s;" % rust_value(shape(tx[2], [2, 1]), "u8", 0))
out.append("")

V = "vp9/common/vp9_entropymv.c"
nmv = parse(initializer(src(V), "default_nmv_context"))
# nmv_context { joints[3]; comps[2] } ; nmv_component { sign; classes[10];
# class0[1]; bits[10]; class0_fp[2][3]; fp[3]; class0_hp; hp; }
out.append("// %s: default_nmv_context" % V)
out.append("pub static DEFAULT_MV_JOINTS: [u8; 3] = %s;" % rust_value(shape(nmv[0], [3]), "u8", 0))
for k, comp in enumerate(nmv[1]):
    fields = [("SIGN", "u8", []), ("CLASSES", "u8", [10]), ("CLASS0", "u8", [1]), ("BITS", "u8", [10]),
              ("CLASS0_FP", "u8", [2, 3]), ("FP", "u8", [3]), ("CLASS0_HP", "u8", []), ("HP", "u8", [])]
    if len(comp) != len(fields):
        raise SystemExit("nmv component layout changed")
    for (fname, elem, dims), val in zip(fields, comp):
        out.append("pub static DEFAULT_MV_%s_%d: %s = %s;" % (fname, k, rust_type(elem, dims), rust_value(shape(val, dims), elem, 0)))
out.append("")

S = "vp9/common/vp9_scan.c"
for n, size in (("4x4", 16), ("8x8", 64), ("16x16", 256), ("32x32", 1024)):
    kinds = ("default", "col", "row") if n != "32x32" else ("default",)
    for kind in kinds:
        table(S, "%s_scan_%s" % (kind, n), "%s_SCAN_%s" % (kind.upper(), n.upper()), "i16", [size])
        table(S, "%s_scan_%s_neighbors" % (kind, n), "%s_SCAN_%s_NEIGHBORS" % (kind.upper(), n.upper()), "i16", [(size + 1) * 2])

Q = "vp9/common/vp9_quant_common.c"
table(Q, "dc_qlookup", "DC_QLOOKUP", "i16", [256])
table(Q, "ac_qlookup", "AC_QLOOKUP", "i16", [256])

C = "vp9/common/vp9_common_data.c"
table(C, "size_group_lookup", "SIZE_GROUP_LOOKUP", "u8", [13])
table(C, "subsize_lookup", "SUBSIZE_LOOKUP", "u8", [4, 13])
table(C, "max_txsize_lookup", "MAX_TXSIZE_LOOKUP", "u8", [13])
table(C, "uv_txsize_lookup", "UV_TXSIZE_LOOKUP", "u8", [13, 4, 2, 2])
table(C, "ss_size_lookup", "SS_SIZE_LOOKUP", "u8", [13, 2, 2])
table(C, "partition_context_lookup", "PARTITION_CONTEXT_LOOKUP", "u8", [13, 2])
table(C, "num_8x8_blocks_wide_lookup", "NUM_8X8_WIDE", "u8", [13])
table(C, "num_8x8_blocks_high_lookup", "NUM_8X8_HIGH", "u8", [13])
table(C, "num_4x4_blocks_wide_lookup", "NUM_4X4_WIDE", "u8", [13])
table(C, "num_4x4_blocks_high_lookup", "NUM_4X4_HIGH", "u8", [13])
table(C, "b_width_log2_lookup", "B_WIDTH_LOG2", "u8", [13])
table(C, "b_height_log2_lookup", "B_HEIGHT_LOG2", "u8", [13])

F = "vp9/common/vp9_filter.c"
table(F, "sub_pel_filters_8", "SUB_PEL_FILTERS_8", "i16", [16, 8])
table(F, "sub_pel_filters_8lp", "SUB_PEL_FILTERS_8LP", "i16", [16, 8])
table(F, "sub_pel_filters_8s", "SUB_PEL_FILTERS_8S", "i16", [16, 8])
table(F, "bilinear_filters", "BILINEAR_FILTERS", "i16", [16, 8])

L = "vp9/common/vp9_loopfilter.c"
table(L, "left_64x64_txform_mask", "LEFT_64X64_TXFORM_MASK", "u64", [4])
table(L, "above_64x64_txform_mask", "ABOVE_64X64_TXFORM_MASK", "u64", [4])
table(L, "left_prediction_mask", "LEFT_PREDICTION_MASK", "u64", [13])
table(L, "above_prediction_mask", "ABOVE_PREDICTION_MASK", "u64", [13])
table(L, "size_mask", "SIZE_MASK", "u64", [13])
table(L, "left_64x64_txform_mask_uv", "LEFT_64X64_TXFORM_MASK_UV", "u16", [4])
table(L, "above_64x64_txform_mask_uv", "ABOVE_64X64_TXFORM_MASK_UV", "u16", [4])
table(L, "left_prediction_mask_uv", "LEFT_PREDICTION_MASK_UV", "u16", [13])
table(L, "above_prediction_mask_uv", "ABOVE_PREDICTION_MASK_UV", "u16", [13])
table(L, "size_mask_uv", "SIZE_MASK_UV", "u16", [13])

R = "vp9/common/vp9_mvref_common.h"
table(R, "mv_ref_blocks", "MV_REF_BLOCKS", "i8", [13, 8, 2])  # {row, col}
table(R, "mode_2_counter", "MODE_2_COUNTER", "u8", [14])
table(R, "counter_to_context", "COUNTER_TO_CONTEXT", "u8", [19])
table(R, "idx_n_column_to_subblock", "IDX_N_COLUMN_TO_SUBBLOCK", "u8", [4, 2])
table("vp9/common/vp9_reconintra.c", "intra_mode_to_tx_type_lookup", "INTRA_MODE_TO_TX_TYPE", "u8", [10])
table(L, "mode_lf_lut", "MODE_LF_LUT", "u8", [14])

table("vp9/decoder/vp9_dsubexp.c", "inv_map_table", "INV_MAP_TABLE", "u8", [255])

# Trees: tree[i] > 0 is the index of the next pair of entries, <= 0 a leaf
# holding -value.
table(M, "vp9_intra_mode_tree", "INTRA_MODE_TREE", "i8", [18])
table(M, "vp9_inter_mode_tree", "INTER_MODE_TREE", "i8", [6])
table(M, "vp9_partition_tree", "PARTITION_TREE", "i8", [6])
table(M, "vp9_switchable_interp_tree", "SWITCHABLE_INTERP_TREE", "i8", [4])
table("vp9/common/vp9_seg_common.c", "vp9_segment_tree", "SEGMENT_TREE", "i8", [14])
table(V, "vp9_mv_joint_tree", "MV_JOINT_TREE", "i8", [6])
table(V, "vp9_mv_class_tree", "MV_CLASS_TREE", "i8", [20])
table(V, "vp9_mv_class0_tree", "MV_CLASS0_TREE", "i8", [2])
table(V, "vp9_mv_fp_tree", "MV_FP_TREE", "i8", [6])

with open(out_path, "w", encoding="utf-8", newline="\n") as f:
    f.write("\n".join(out))
print("wrote", out_path, len(out), "lines")
