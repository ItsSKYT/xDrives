"""Rysuje logo i ikony dyskow: python icons.py (wymaga Pillow). Wynik jest w repozytorium, budowanie go nie potrzebuje."""
import os
from PIL import Image, ImageDraw, ImageFont, ImageChops

HERE = os.path.dirname(os.path.abspath(__file__))
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]
K = 8  # nadprobkowanie


class Pen:
    """Rysowanie w ukladzie 0..100."""
    def __init__(self, n):
        self.n, self.s = n, n * K / 100
        self.im = Image.new('RGBA', (n * K, n * K))

    def mask(self, f):
        m = Image.new('L', self.im.size)
        f(ImageDraw.Draw(m), self.s)
        return m

    def grid(self, v):
        """Wspolrzedna dociagnieta do calego piksela."""
        return round(v * self.n / 100) * 100 / self.n

    def fill(self, m, top, bottom=None):
        g = Image.linear_gradient('L').resize(self.im.size)
        a, b = Image.new('RGB', self.im.size, top), Image.new('RGB', self.im.size, bottom or top)
        c = Image.composite(b, a, g).convert('RGBA')
        c.putalpha(m)
        self.im = Image.alpha_composite(self.im, c)

    def cut(self, m):
        self.im.putalpha(ImageChops.subtract(self.im.getchannel('A'), m))

    def done(self):
        return self.im.convert('RGBa').resize((self.n, self.n), Image.BOX).convert('RGBA')


def rect(x0, y0, x1, y1, r):
    return lambda d, s: d.rounded_rectangle([x0 * s, y0 * s, x1 * s - 1, y1 * s - 1], r * s, fill=255)


def dot(x, y, r):
    return lambda d, s: d.ellipse([(x - r) * s, (y - r) * s, (x + r) * s, (y + r) * s], fill=255)


def line(pts, w):
    def f(d, s):
        p = [(x * s, y * s) for x, y in pts]
        d.line(p, 255, round(w * s), 'curve')
        for x, y in pts:
            dot(x, y, w / 2)(d, s)
    return f


def logo(n):
    p = Pen(n)
    small = n <= 24
    e = 0 if small else 4
    r = 22
    p.fill(p.mask(rect(e, e, 100 - e, 100 - e, r)), '#5c5c5c', '#3a3a3a')
    b = e + max(1.6, 100 / n)
    p.fill(p.mask(rect(b, b, 100 - b, 100 - b, r - b + e)), '#303030', '#141414')
    # Dwa skrzyzowane dyski: kazdy to kapsula z dioda na koncu.
    a, z, w = (27, 73, 15) if small else (30, 70, 15)
    back, front = [(a, a), (z, z)], [(a, z), (z, a)]
    body = p.mask(line(back, w))
    gap = p.mask(line(front, w + (10 if small else 9)))
    p.fill(ImageChops.subtract(body, gap), '#b8b8b8', '#989898')
    p.fill(p.mask(line(front, w)), '#ffffff', '#dedede')
    if not small:
        p.fill(p.mask(dot(z, a, 3.4)), '#1c1c1c')
        p.fill(p.mask(dot(z, z, 3.4)), '#1c1c1c')
    return p.done()


def g_sftp(w): return [line([(33, 24), (46, 38), (33, 52)], w), line([(54, 53), (69, 53)], w)]
def g_ftp(w): return [line([(38, 54), (38, 24)], w), line([(28, 33), (38, 23), (48, 33)], w),
                      line([(63, 23), (63, 53)], w), line([(53, 44), (63, 54), (73, 44)], w)]


def g_dav(w):
    def ring(x0, y0, x1, y1):
        h = w / 2
        return lambda d, s: d.ellipse([(x0 - h) * s, (y0 - h) * s, (x1 + h) * s, (y1 + h) * s], outline=255, width=round(w * s))
    return [ring(31, 19, 69, 57), ring(42, 19, 58, 57), line([(31, 38), (69, 38)], w)]


def g_ftps(w):
    def arc(d, s):
        h = w / 2
        d.arc([(39 - h) * s, (19 - h) * s, (61 + h) * s, (41 + h) * s], 180, 360, 255, round(w * s))
    return [arc, line([(39, 30), (39, 38)], w), line([(61, 30), (61, 38)], w), rect(31, 36, 69, 60, 5)]


def g_smb(w): return [line([(50, 24), (50, 38)], w), line([(32, 52), (32, 38), (68, 38), (68, 52)], w),
                      rect(42, 17, 58, 31, 3), rect(24, 47, 40, 61, 3), rect(60, 47, 76, 61, 3)]


def g_s3(w): return [line([(30, 23), (70, 23), (64, 56), (36, 56), (30, 23)], w), line([(33, 38), (67, 38)], w * .8)]


def cloud(letter):
    def g(w):
        return [dot(37, 46, 13), dot(52, 35, 16), dot(66, 47, 12), rect(34, 40, 68, 59, 6)]
    g.letter = letter
    return g


DRIVES = {'sftp': g_sftp, 'webdav': g_dav, 'ftp': g_ftp, 'ftps': g_ftps, 'smb': g_smb, 's3': g_s3,
          'gdrive': cloud('G'), 'onedrive': cloud('O'), 'dropbox': cloud('D')}


def drive(n, glyph):
    p = Pen(n)
    small = n <= 24
    x, top, bot = p.grid(3 if small else 7), p.grid(3 if small else 7), p.grid(97 if small else 93)
    o = 100 / n if small else max(1.8, 100 / n)
    full = p.mask(rect(x, top, 100 - x, bot, 14))
    inner = p.mask(rect(x + o, top + o, 100 - x - o, bot - o, 14 - o))
    p.fill(full, '#6e6e6e', '#4a4a4a')
    p.fill(inner, '#f4f4f4', '#c6c6c6')
    # Dolny pasek z dioda: po nim widac, ze to dysk.
    y = p.grid(70)
    p.fill(ImageChops.multiply(full, p.mask(rect(0, y, 100, 100, 0))), '#4c4c4c', '#262626')
    m = (y + bot) / 2
    if small:
        a = p.grid(m - 50 / n)
        p.fill(p.mask(rect(p.grid(75), a, p.grid(75) + 100 / n, a + 100 / n, 0)), '#ffffff')
    else:
        p.fill(p.mask(dot(80, m, 3.6)), '#ffffff')
        p.fill(p.mask(line([(21, m), (44, m)], 3)), '#7d7d7d')
    w = 10 if n <= 20 else 8.5 if small else 7
    g = Image.new('L', p.im.size)
    for f in glyph(w):
        g = ImageChops.lighter(g, p.mask(f))
    if glyph is g_ftps and not small:
        g = ImageChops.subtract(g, p.mask(dot(50, 48, 4)))
    ch = getattr(glyph, 'letter', None)
    if ch and n >= 32:
        t = p.mask(lambda d, s: d.text((51 * s, 46.5 * s), ch, 255, ImageFont.truetype('segoeuib.ttf', round(23 * s)), anchor='mm'))
        g = ImageChops.subtract(g, t)
    p.fill(g, '#2b2b2b')
    return p.done()


def save(path, f):
    ims = [f(n) for n in SIZES]
    ims[-1].save(path, format='ICO', sizes=[(n, n) for n in SIZES], append_images=ims[:-1])


if __name__ == '__main__':
    save(f'{HERE}/icon.ico', logo)
    logo(36).save(f'{HERE}/icon.png')
    for k, g in DRIVES.items():
        save(f'{HERE}/drives/{k}.ico', lambda n: drive(n, g))
    logo(256).save(f'{HERE}/icon256.png')
    # Zasobnik Linuksa: surowe piksele ARGB.
    a = logo(48)
    open(f'{HERE}/tray.argb', 'wb').write(b''.join(bytes((q[3], q[0], q[1], q[2])) for q in a.getdata()))
    # macOS: ikona programu ma margines, a w pasku menu jest jednobarwny szablon.
    a = logo(824).resize((824, 824))
    m = Image.new('RGBA', (1024, 1024)); m.paste(a, (100, 100))
    m.save(f'{HERE}/icon.icns')
    p = Pen(36)
    body, gap = p.mask(line([(18, 18), (82, 82)], 20)), p.mask(line([(18, 82), (82, 18)], 34))
    p.fill(ImageChops.subtract(body, gap), '#000000')
    p.fill(p.mask(line([(18, 82), (82, 18)], 20)), '#000000')
    p.done().save(f'{HERE}/menubar.png')
