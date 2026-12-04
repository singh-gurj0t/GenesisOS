"""Fits CMYK -> RGB to how Windows' PDF renderer (colour-managed) shows CMYK:
python cmyk_fit.py make <grid.pdf>   writes a page of 625 CMYK patches;
python cmyk_fit.py fit <render.png>  fits a cubic in c, m, y, k to the
                                     patches' colours in Windows' rendering
                                     of it (render_windows.ps1, 500 px
                                     wide) and prints Rust coefficients.
"""
import itertools
import sys

import numpy as np

LEVELS = [0.0, 0.25, 0.5, 0.75, 1.0]
CELL = 20  # points; the page is 25 x 25 cells


def patches():
    for i, (c, m, y, k) in enumerate(itertools.product(LEVELS, repeat=4)):
        yield i % 25, i // 25, (c, m, y, k)


def make(path):
    ops = []
    for col, row, (c, m, y, k) in patches():
        ops.append(f'{c} {m} {y} {k} k {col * CELL} {500 - (row + 1) * CELL} {CELL} {CELL} re f')
    content = '\n'.join(ops).encode()
    objects = [b'<< /Type /Catalog /Pages 2 0 R >>', b'<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
               b'<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 500] /Contents 4 0 R >>',
               b'<< /Length %d >>\nstream\n' % len(content) + content + b'\nendstream']
    out = b'%PDF-1.4\n'
    offsets = []
    for i, body in enumerate(objects):
        offsets.append(len(out))
        out += b'%d 0 obj\n' % (i + 1) + body + b'\nendobj\n'
    xref = len(out)
    out += b'xref\n0 %d\n0000000000 65535 f \n' % (len(objects) + 1)
    out += b''.join(b'%010d 00000 n \n' % o for o in offsets)
    out += b'trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n' % (len(objects) + 1, xref)
    open(path, 'wb').write(out)


def terms(c, m, y, k):
    vars_ = [c, m, y, k]
    out = [np.ones_like(c)]
    for degree in (1, 2, 3):
        for combo in itertools.combinations_with_replacement(range(4), degree):
            out.append(np.prod([vars_[i] for i in combo], axis=0))
    return np.stack(out, 1)


def fit(path):
    from PIL import Image
    im = Image.open(path).convert('RGB')
    scale = im.width / 500
    inputs, outputs = [], []
    for col, row, cmyk in patches():
        x, y = int((col + 0.5) * CELL * scale), int((row + 0.5) * CELL * scale)
        inputs.append(cmyk)
        outputs.append(im.getpixel((x, y)))
    inputs, outputs = np.array(inputs), np.array(outputs, dtype=float)
    a = terms(*inputs.T)
    names = ['1'] + ['*'.join('cmyk'[i] for i in combo) for d in (1, 2, 3) for combo in itertools.combinations_with_replacement(range(4), d)]
    for channel, label in enumerate('RGB'):
        coef, *_ = np.linalg.lstsq(a, outputs[:, channel], rcond=None)
        err = a @ coef - outputs[:, channel]
        print(f'// {label}: rms error {np.sqrt((err ** 2).mean()):.2f}, worst {np.abs(err).max():.1f} (of 255)')
        print(f'[{", ".join(f"{v:.4f}" for v in coef)}],')
    print('// terms:', ' '.join(names))


if __name__ == '__main__':
    {'make': make, 'fit': fit}[sys.argv[1]](sys.argv[2])
