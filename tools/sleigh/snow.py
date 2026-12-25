"""The snow lying on Frostbite's logo: blender -b -P snow.py -- WORK OUT

Seen by the camera of crates/cordial-shell/src/character/look.rs, whose numbers these are, as are the outline's
in logo.rs. OUT/snow.png has the snow and its shadow on the logo, but no logo. It is kept in
crates/cordial-shell/src/sleigh/. A new CANVAS also changes SNOW_ON_LOGO in crates/cordial-shell/src/sleigh.rs.
"""
import os, random, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import kit
from kit import *

STUD, DEPTH, ROUND, FOOT, FAR = 46, 2.2, 9, (1000, 0), 1920
LEFT, TOP, SIDE, TILT = 390, 16, 1080, math.radians(13)
CANVAS = 420, -40, 1040, 860        # left, top, width and height on the page; the logo's square is LEFT, TOP, SIDE
UPPER = [((190, 228), .5), ((190, 90), 40), ((490, 90), 40), ((490, 228), .5),
         ((390, 228), .5), ((390, 190), 18), ((290, 190), 18), ((290, 228), .5)]
LOWER = [((680 - x, 480 - y), r) for (x, y), r in UPPER]


def ring(shape, inset):
    """The outline moved inwards, in the world. Clockwise, and every corner is a right angle."""
    out, unit = [], SIDE / 380
    for i, ((x, y), r) in enumerate(shape):
        a, b = shape[i - 1][0], shape[(i + 1) % len(shape)][0]
        e, f = (Vector((q[0] - p[0], q[1] - p[1])).normalized() for p, q in ((a, (x, y)), ((x, y), b)))
        x, y = x + inset * (-e[1] - f[1]), y + inset * (e[0] + f[0])
        r = max(r - inset if e[0] * f[1] - e[1] * f[0] > 0 else r + inset, .01)
        steps = max(4, round(20 * math.sqrt(r / 40)))
        for k in range(steps + 1):
            s, c = math.sin(math.pi / 2 * k / steps), math.cos(math.pi / 2 * k / steps)
            u = x + r * (f[0] - e[0] - c * f[0] + s * e[0]) - 340
            v = y + r * (f[1] - e[1] - c * f[1] + s * e[1]) - 240
            px = (190 + u * math.cos(TILT) - v * math.sin(TILT)) * unit + LEFT
            py = (190 + u * math.sin(TILT) + v * math.cos(TILT)) * unit + TOP
            out.append(((px - FOOT[0]) / STUD, (FOOT[1] - py) / STUD))
    return out


random.seed(4)
blobs = bpy.data.metaballs.new("snow")
blobs.resolution = blobs.render_resolution = .12
blobs.threshold = .3
blobs.materials.append(matte("snow", "EEF4FF", .8))
snow = bpy.data.objects.new("snow", blobs)
scene.collection.objects.link(snow)
layers["front"].append(snow)
BLUE = matte("logo", "0A84E8", .5)
turns = [math.radians(10 * i) for i in range(10)]
rows = [(0, -DEPTH)] + [(ROUND * (1 - math.cos(a)) * 380 / SIDE, ROUND / STUD * math.sin(a)) for a in turns]
for shape, thick in (UPPER, 1), (LOWER, .8):       # less under the upper half, or it fills the gap between them
    rings = [ring(shape, inset) for inset, _ in rows]
    n, last = len(rings[0]), len(rows) - 1
    points = [(x, -z, y) for r, (_, z) in zip(rings, rows) for x, y in r]
    faces = [(r * n + i, r * n + (i + 1) % n, (r + 1) * n + (i + 1) % n, (r + 1) * n + i) for r in range(last) for i in range(n)]
    solid(None, BLUE, points, faces + [[last * n + i for i in range(n)], list(range(n))[::-1]])
    edge = [Vector(p) for p in rings[0]]
    for p, q in zip(edge, edge[1:] + edge[:1]):
        along = q - p
        up = along.normalized().x if along.length > 1e-6 else 0     # snow lies where the outline faces up
        steps = max(1, round(along.length / .3)) if up > .55 else 0
        for k in range(steps):
            x, z = p + along * ((k + .5) / steps)
            for back in (.05, .7, 1.35, 1.95):
                some = random.uniform
                blob = blobs.elements.new()
                blob.co = x + some(-.1, .1), back + some(-.1, .1), z + .02 + some(-.04, .1)
                blob.radius = some(.5, .78) * (.6 + .4 * up) * thick

work, out = sys.argv[sys.argv.index("--") + 1:]
middle = Vector(((LEFT + SIDE / 2 - FOOT[0]) / STUD, 0, -(TOP + SIDE / 2) / STUD))
kit.LIT = tuple(middle)
LIGHTS = [(9000, 10, (12, -17, 18), (1, .96, .9)), (1800, 14, (-20, -17, 6), (.85, .92, 1))]
set_up(dict(PITCH=0, DISTANCE=FAR / STUD, PX=STUD, AT=FOOT), CANVAS, 100,
       [(power, size, tuple(middle + Vector(at)), colour) for power, size, at, colour in LIGHTS], .7, samples=32)


def shot(name, *seen, **how):
    path = os.path.abspath(f"{work}/{name}.png")
    shoot(path, *seen, **how)
    return np.array(bpy.data.images.load(path).pixels[:]).reshape(CANVAS[3], CANVAS[2], 4)


caps = shot("caps", ("front",), cut=("back",))
bare, under = shot("bare", ("back",), gone=("front",)), shot("under", ("back",))
shade = (1 - (under[..., :3].sum(2) + .02) / (bare[..., :3].sum(2) + .02)).clip(0, 1) * (bare[..., 3] > .99)
shade[shade < .02] = 0
alpha = caps[..., 3] + shade * (1 - caps[..., 3])
whole = np.dstack([caps[..., :3] * (caps[..., 3] / np.maximum(alpha, 1e-6))[..., None], alpha])
whole[alpha < 1 / 255] = 0
image = bpy.data.images.new("out", CANVAS[2], CANVAS[3], alpha=True)
image.pixels = whole.ravel().tolist()
image.filepath_raw, image.file_format = os.path.abspath(f"{out}/snow.png"), "PNG"
image.save()
rows, columns = np.where(alpha[::-1] > .02)
print("on the canvas:", columns.min(), rows.min(), columns.max(), rows.max(), "of", CANVAS[2:])
