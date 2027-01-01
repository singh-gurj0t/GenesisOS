# FreeType and HarfBuzz, called straight from the DLLs QEMU installs with
# itself (C:\Program Files\qemu: libfreetype-6.dll, libharfbuzz-0.dll), so
# the reference data needs nothing downloaded. Used by make_raster.py and
# make_shaping.py.

import ctypes as C
import os

QEMU = os.environ.get("GENESIS_QEMU_DIR", r"C:\Program Files\qemu")
os.add_dll_directory(QEMU)
ft = C.CDLL(os.path.join(QEMU, "libfreetype-6.dll"))
hb = C.CDLL(os.path.join(QEMU, "libharfbuzz-0.dll"))

# FreeType's `long` is 32 bits on Windows, as C's is.
FT_Long = C.c_long
FT_Pos = C.c_long
FT_Fixed = C.c_long


class FT_Generic(C.Structure):
    _fields_ = [("data", C.c_void_p), ("finalizer", C.c_void_p)]


class FT_BBox(C.Structure):
    _fields_ = [("xMin", FT_Pos), ("yMin", FT_Pos), ("xMax", FT_Pos), ("yMax", FT_Pos)]


class FT_Vector(C.Structure):
    _fields_ = [("x", FT_Pos), ("y", FT_Pos)]


class FT_Bitmap(C.Structure):
    _fields_ = [
        ("rows", C.c_uint),
        ("width", C.c_uint),
        ("pitch", C.c_int),
        ("buffer", C.POINTER(C.c_ubyte)),
        ("num_grays", C.c_ushort),
        ("pixel_mode", C.c_ubyte),
        ("palette_mode", C.c_ubyte),
        ("palette", C.c_void_p),
    ]


class FT_Glyph_Metrics(C.Structure):
    _fields_ = [(n, FT_Pos) for n in ("width", "height", "horiBearingX", "horiBearingY", "horiAdvance", "vertBearingX", "vertBearingY", "vertAdvance")]


class FT_GlyphSlotRec(C.Structure):
    _fields_ = [
        ("library", C.c_void_p),
        ("face", C.c_void_p),
        ("next", C.c_void_p),
        ("glyph_index", C.c_uint),
        ("generic", FT_Generic),
        ("metrics", FT_Glyph_Metrics),
        ("linearHoriAdvance", FT_Fixed),
        ("linearVertAdvance", FT_Fixed),
        ("advance", FT_Vector),
        ("format", C.c_int),
        ("bitmap", FT_Bitmap),
        ("bitmap_left", C.c_int),
        ("bitmap_top", C.c_int),
    ]


class FT_FaceRec(C.Structure):
    _fields_ = [
        ("num_faces", FT_Long),
        ("face_index", FT_Long),
        ("face_flags", FT_Long),
        ("style_flags", FT_Long),
        ("num_glyphs", FT_Long),
        ("family_name", C.c_char_p),
        ("style_name", C.c_char_p),
        ("num_fixed_sizes", C.c_int),
        ("available_sizes", C.c_void_p),
        ("num_charmaps", C.c_int),
        ("charmaps", C.c_void_p),
        ("generic", FT_Generic),
        ("bbox", FT_BBox),
        ("units_per_EM", C.c_ushort),
        ("ascender", C.c_short),
        ("descender", C.c_short),
        ("height", C.c_short),
        ("max_advance_width", C.c_short),
        ("max_advance_height", C.c_short),
        ("underline_position", C.c_short),
        ("underline_thickness", C.c_short),
        ("glyph", C.POINTER(FT_GlyphSlotRec)),
    ]


FT_LOAD_NO_HINTING = 2
FT_LOAD_RENDER = 4
FT_LOAD_NO_BITMAP = 8

_lib = C.c_void_p()
assert ft.FT_Init_FreeType(C.byref(_lib)) == 0
ft.FT_New_Face.argtypes = [C.c_void_p, C.c_char_p, FT_Long, C.POINTER(C.POINTER(FT_FaceRec))]
ft.FT_Set_Char_Size.argtypes = [C.POINTER(FT_FaceRec), FT_Long, FT_Long, C.c_uint, C.c_uint]
ft.FT_Load_Glyph.argtypes = [C.POINTER(FT_FaceRec), C.c_uint, C.c_int32]
ft.FT_Set_Transform.argtypes = [C.POINTER(FT_FaceRec), C.c_void_p, C.POINTER(FT_Vector)]
ft.FT_Set_Var_Design_Coordinates.argtypes = [C.POINTER(FT_FaceRec), C.c_uint, C.POINTER(FT_Fixed)]


def freetype_version():
    a, b, c = C.c_int(), C.c_int(), C.c_int()
    ft.FT_Library_Version(_lib, C.byref(a), C.byref(b), C.byref(c))
    return f"{a.value}.{b.value}.{c.value}"


class FtFace:
    def __init__(self, path):
        self.face = C.POINTER(FT_FaceRec)()
        err = ft.FT_New_Face(_lib, path.encode(), 0, C.byref(self.face))
        assert err == 0, (path, err)

    def set_weight(self, weight, variable=True):
        if variable:
            coords = (FT_Fixed * 1)(int(weight) << 16)
            assert ft.FT_Set_Var_Design_Coordinates(self.face, 1, coords) == 0

    def render(self, gid, size64, xoff64=0):
        """Unhinted anti-aliased bitmap: (left, top, width, height, bytes)."""
        assert ft.FT_Set_Char_Size(self.face, 0, size64, 72, 72) == 0
        delta = FT_Vector(xoff64, 0)
        ft.FT_Set_Transform(self.face, None, C.byref(delta))
        err = ft.FT_Load_Glyph(self.face, gid, FT_LOAD_NO_HINTING | FT_LOAD_NO_BITMAP | FT_LOAD_RENDER)
        assert err == 0, err
        slot = self.face.contents.glyph.contents
        bm = slot.bitmap
        rows, width, pitch = bm.rows, bm.width, bm.pitch
        data = bytearray()
        for r in range(rows):
            data += bytes(bm.buffer[r * pitch + c] for c in range(width))
        return slot.bitmap_left, slot.bitmap_top, width, rows, bytes(data)


# --- HarfBuzz ---------------------------------------------------------------

class hb_glyph_info_t(C.Structure):
    _fields_ = [("codepoint", C.c_uint32), ("mask", C.c_uint32), ("cluster", C.c_uint32), ("var1", C.c_uint32), ("var2", C.c_uint32)]


class hb_glyph_position_t(C.Structure):
    _fields_ = [("x_advance", C.c_int32), ("y_advance", C.c_int32), ("x_offset", C.c_int32), ("y_offset", C.c_int32), ("var", C.c_uint32)]


class hb_variation_t(C.Structure):
    _fields_ = [("tag", C.c_uint32), ("value", C.c_float)]


hb.hb_blob_create_from_file.restype = C.c_void_p
hb.hb_blob_create_from_file.argtypes = [C.c_char_p]
hb.hb_face_create.restype = C.c_void_p
hb.hb_face_create.argtypes = [C.c_void_p, C.c_uint]
hb.hb_font_create.restype = C.c_void_p
hb.hb_font_create.argtypes = [C.c_void_p]
hb.hb_font_set_variations.argtypes = [C.c_void_p, C.POINTER(hb_variation_t), C.c_uint]
hb.hb_buffer_create.restype = C.c_void_p
hb.hb_buffer_add_utf8.argtypes = [C.c_void_p, C.c_char_p, C.c_int, C.c_uint, C.c_int]
hb.hb_buffer_guess_segment_properties.argtypes = [C.c_void_p]
hb.hb_buffer_set_direction.argtypes = [C.c_void_p, C.c_int]
hb.hb_buffer_set_script.argtypes = [C.c_void_p, C.c_uint32]
hb.hb_buffer_set_cluster_level.argtypes = [C.c_void_p, C.c_int]
hb.hb_shape.argtypes = [C.c_void_p, C.c_void_p, C.c_void_p, C.c_uint]
hb.hb_buffer_get_glyph_infos.restype = C.POINTER(hb_glyph_info_t)
hb.hb_buffer_get_glyph_infos.argtypes = [C.c_void_p, C.POINTER(C.c_uint)]
hb.hb_buffer_get_glyph_positions.restype = C.POINTER(hb_glyph_position_t)
hb.hb_buffer_get_glyph_positions.argtypes = [C.c_void_p, C.POINTER(C.c_uint)]
hb.hb_buffer_destroy.argtypes = [C.c_void_p]
hb.hb_version_string.restype = C.c_char_p
hb.hb_buffer_get_direction.argtypes = [C.c_void_p]
hb.hb_buffer_get_script.argtypes = [C.c_void_p]
hb.hb_buffer_get_script.restype = C.c_uint32


def harfbuzz_version():
    return hb.hb_version_string().decode()


def tag(s):
    return int.from_bytes(s.encode(), "big")


class HbFont:
    def __init__(self, path):
        blob = hb.hb_blob_create_from_file(path.encode())
        self.face = hb.hb_face_create(blob, 0)
        self.font = hb.hb_font_create(self.face)  # scale = units per em

    def set_weight(self, weight):
        v = (hb_variation_t * 1)(hb_variation_t(tag("wght"), float(weight)))
        hb.hb_font_set_variations(self.font, v, 1)

    def shape(self, text):
        """[(glyph, cluster (byte offset), x_advance, y_advance, x_offset, y_offset)] in font units."""
        buf = hb.hb_buffer_create()
        data = text.encode("utf-8")
        hb.hb_buffer_add_utf8(buf, data, len(data), 0, len(data))
        hb.hb_buffer_guess_segment_properties(buf)
        hb.hb_shape(self.font, buf, None, 0)
        n = C.c_uint()
        infos = hb.hb_buffer_get_glyph_infos(buf, C.byref(n))
        pos = hb.hb_buffer_get_glyph_positions(buf, C.byref(n))
        out = [(infos[i].codepoint, infos[i].cluster, pos[i].x_advance, pos[i].y_advance, pos[i].x_offset, pos[i].y_offset) for i in range(n.value)]
        hb.hb_buffer_destroy(buf)
        return out
