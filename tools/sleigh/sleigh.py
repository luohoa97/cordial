"""The Christmas sleigh of Cordial's launcher: our own model in plain matte colours, made by this code alone.

blender -b -P sleigh.py -- OUT [PERCENT]    renders the layers into OUT, PERCENT of page size (200)

render.sh runs it. Lay on top of each other: back.png, a rider (santa.png or the player's character), front.png.
Also writes full.png (all in one, to check the layers), marks.png (dots at the seat and hands), shade.png
(back.png with Santa's shadow on it) and what pack.py needs to know in scene.json.

The finished layers are kept in crates/cordial-shell/src/sleigh/. A new slot.json also changes SLOT in
crates/cordial-shell/src/sleigh.rs, a new canvas SHAPE, and a new place.json ON_LOGO.
"""
import os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from kit import *
import openvdb

# Position
YAW = 68                    # 0 is head-on, 90 a flat side view
CLIMB = 3                   # degrees, nose up
CAMERA = dict(PITCH=8, DISTANCE=34, PX=35.2, AT=(858, 668))   # AT: where the middle of the sleigh's underside is on the page
CANVAS = 364, 434, 660, 320  # left, top, width and height on the 1024x754 page
SLED = .93                  # the sled's size, the rider and the reindeer keep theirs
SEAT, RIDER_SIZE = (0, .7, 1.4), .96    # where the rider sits
# to the sleigh's left, forward, up, size, head turned to the viewer, nose up
LEAD = (-1.2, 9.1, 1.25, 1.3, 30, 4)
SECOND = (1.2, 5.8, 1.0, 1.3, 36, 1)
# Light: power, size, place (right, away, up), colour
LIGHTS = [(2600, 9, (7, -16, 15), (1, .95, .88)), (700, 12, (-18, -14, 5), (.9, .95, 1)), (1300, 8, (-6, 12, 12), (.75, .88, 1))]
SKY = .75
# The legs' bones in degrees from straight down, + is forward: front left, front right, hind left, hind right.
# A front leg has two, a hind leg three: thigh, shin, and the part below the hock.
GALLOP = ((66, 24), (30, -62), (-12, -72, -50), (16, -58, -22))
LEAP = ((32, -58), (70, 32), (14, -60, -26), (36, -44, -12))

BROWN, TAN, DARK = "8A5230", "D8B38A", "33211A"
RED, WOOD, SEATING = matte("red", "8E1420", .6), matte("wood", "94602F", .65), matte("seat", "2B0D14", .8)
STRAP, GOLD, BONE = matte("strap", "B3202A", .6), matte("gold", "E2A93B", .45), matte("antler", "CBA271", .65)
HOOF, EYE, WHITE = matte("hoof", DARK, .5), matte("eye", "17100E", .2), matte("white", "F4F1EA", .6)
PINK, NOSE, GREEN = matte("pink", "D98A84", .7), matte("nose", "D01F28", .4), matte("fir", "2B6B3A", .75)
DEEP, SKIN, BLACK = matte("inside", "0B0506", 1), matte("skin", "E3AE8E", .6), matte("black", "1C1A1C", .5)
BLUE, GLOW, EAR = matte("blue", "2C5FB0", .6), matte("glow", "FFC45A", .5, glow=1.6), matte("ear", BROWN, .7)
LIGHTBULBS = [matte("bulb", c, .4, glow=.35) for c in ("E8332C", "FFC23A", "3D7BE8")]
FUR = matte("coat", "FFFFFF", .7)
tint = FUR.node_tree.nodes.new("ShaderNodeAttribute")
tint.attribute_name = "tint"
FUR.node_tree.links.new(tint.outputs[0], FUR.node_tree.nodes["Principled BSDF"].inputs["Base Color"])


def cone(X, a, b, ra, rb):
    """Distance to a ball at a that runs into a ball at b."""
    a, b = np.array(a), np.array(b)
    d = b - a
    t = np.clip(((X - a) @ d) / (d @ d), 0, 1)
    return np.linalg.norm(X - a - t[..., None] * d, axis=-1) - (ra + (rb - ra) * t)


def melt(a, b, k):
    """The union of two shapes with a soft fillet of about k."""
    h = np.clip(.5 + .5 * (b - a) / k, 0, 1)
    return b + (a - b) * h - k * h * (1 - h)


def blend(parent, mat, cones, colour=None, cell=.024):
    """One smooth skin over (a, b, ra, rb, fillet) cones."""
    ends = np.array([[c[0], c[1]] for c in cones]).reshape(-1, 3)
    fat = max(max(c[2:4]) for c in cones) + 4 * cell
    low, high = ends.min(0) - fat, ends.max(0) + fat
    n = np.ceil((high - low) / cell).astype(int)
    X = low + np.stack(np.meshgrid(*map(np.arange, n), indexing="ij"), -1) * cell
    D = None
    for a, b, ra, rb, k in cones:
        d = cone(X, a, b, ra, rb)
        D = d if D is None else melt(D, d, k)
    g = openvdb.FloatGrid(1.0)
    g.copyFromArray(D.astype(np.float32))
    pts, quads = g.convertToQuads(0.0)
    ob = solid(parent, mat, low + pts * cell, quads.tolist())
    bm = bmesh.new()
    bm.from_mesh(ob.data)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    bm.to_mesh(ob.data)
    bm.free()
    ob.data.shade_smooth()
    if colour:
        V = np.array([v.co[:] for v in ob.data.vertices])
        t = ob.data.attributes.new("tint", "FLOAT_COLOR", "POINT")
        t.data.foreach_set("color", np.c_[colour(V), np.ones(len(V))].astype(np.float32).ravel())
    return ob


def reindeer(parent, stride, turn, nose):
    neck = Vector((0, -1.3, .95))
    spin = Matrix.Translation(neck) @ Matrix.Rotation(math.radians(turn), 4, "Z") @ Matrix.Rotation(math.radians(-4), 4, "X")
    H = lambda x, f, z: spin @ Vector((x, -f, z))           # a place on the head, from the top of the neck
    B = lambda x, f, z: Vector((x, -f, z))
    cones = [(B(0, .55, .0), B(0, -.2, .06), .57, .47, .1),                 # chest
             (B(0, -.2, .06), B(0, -.68, .06), .47, .5, .2),                # hips
             (B(0, .78, .2), neck, .42, .28, .25),                          # neck
             (H(0, .08, .3), H(0, .22, .27), .43, .39, .12),                # skull
             (H(0, .4, .16), H(0, .78, .08), .27, .215, .16),               # muzzle
             (B(0, -1.08, .3), B(0, -1.38, .54), .13, .09, .1)]              # tail
    hooves = []
    for bones, side, hind in zip(stride, (1, -1, 1, -1), (0, 0, 1, 1)):
        p, size, soft = B(side * .28, -.68 if hind else .64, -.02 if hind else -.12), .4 if hind else .28, .14
        for a, (long, thin) in zip(bones, ((.42, .27), (.66, .135), (.56, .11)) if hind else ((.76, .15), (.76, .11))):
            way = Vector((side * .05, -math.sin(math.radians(a)), -math.cos(math.radians(a)))).normalized()
            cones.append((p, p + way * long, size, thin, soft))
            p, size, soft = p + way * long, thin, .04
        hooves.append((p, way))
    inv = np.array(spin.inverted())

    def colour(V):
        c = np.tile(linear(BROWN), (len(V), 1))
        h = V @ inv[:3, :3].T + inv[:3, 3]
        far = lambda P, at, by: np.linalg.norm((P - np.array(at)) / np.array(by), axis=1)
        # how far inside each pale patch, as 0 to 1 over the width of an edge
        pale = [.40 - far(h, (0, -.80, 0), (1, 1.05, .8)), .42 - far(V, (0, -1.22, .28), (.62, 1, 1.25)),
                np.minimum(np.minimum(V[:, 1] - 1.1, V[:, 2] - .1), .27 + (V[:, 1] - 1.08) * .78 - V[:, 2])]
        pale += [np.minimum((V - np.array(p)) @ np.array(d) + .16, .34 - far(V, p, (1, 1, 1))) for p, d in hooves]
        k = np.clip(np.max(pale, 0) / .024 + .5, 0, 1)[:, None]
        c = c * (1 - k) + np.array(linear(TAN)) * k
        return c
    body = blend(parent, FUR, cones, colour)
    for foot, d in hooves:
        # a short dark cone, wider at the ground, with a soft edge
        ring, R = [], d.to_track_quat("-Z", "Y").to_matrix()
        for r, z in ((0, .02), (.13, .02), (.15, 0), (.19, -.2), (.175, -.235), (0, -.235)):
            ring.append([foot + d * .03 + R @ Vector((r * math.cos(a), r * 1.12 * math.sin(a), z)) for a in (math.tau * i / 28 for i in range(28))])
        hoof = solid(parent, HOOF, [p for q in ring for p in q],
                     [(j * 28 + i, (j + 1) * 28 + i, (j + 1) * 28 + (i + 1) % 28, j * 28 + (i + 1) % 28) for j in range(5) for i in range(28)])
        hoof.data.set_sharp_from_angle(angle=math.radians(50))
    head = group(parent)
    head.matrix_basis = spin
    skull = tree_of(body)
    ball(head, nose, (.27, .23, .23), (0, -.985, .17))
    for s in (1, -1):
        # the eye lies on the skull, turned the way the skull is there
        look = Vector((s * .86, -.5, .1)).normalized()
        at, out = skull.ray_cast(spin @ Vector((0, -.2, .3)), spin.to_3x3() @ look)[:2]
        eye = group(parent)
        eye.matrix_basis = Matrix.Translation(at) @ (spin.to_3x3() @ (spin.to_3x3().inverted() @ out).to_track_quat("Z", "Y").to_matrix()).to_4x4()
        ball(eye, EYE, (.19, .25, .09), (0, 0, 0))
        ball(eye, WHITE, (.065, .075, .03), (.035 * s, .055, .038))
        ear = group(head, (s * .36, .06, .48), (0, s * 62, s * -14))
        ball(ear, EAR, (.27, .15, .56), (0, 0, .24))
        ball(ear, PINK, (.17, .06, .40), (0, -.06, .25))
        A = lambda x, f, z: Vector((s * x, -f, z))
        beam = smooth([A(.16, .04, .6), A(.27, -.10, .92), A(.50, -.18, 1.2), A(.60, -.10, 1.5), A(.52, .06, 1.78)], steps=8)
        thick = lambda i: .095 - .035 * i / (len(beam) - 1)
        blend(head, BONE, [(a, b, thick(i), thick(i + 1), .002) for i, (a, b) in enumerate(zip(beam, beam[1:]))]
              + [(beam[8], A(.25, .24, 1.1), .07, .05, .05), (beam[16], A(.78, -.24, 1.42), .07, .05, .05),
                 (beam[22], A(.72, .16, 1.68), .065, .045, .05)], cell=.016)
    # collar with a bell, a strap around the barrel
    tree = tree_of(body)
    tilt = Vector((0, -.55, .83))
    line = girdle(tree, (0, -1.13, .62), tilt, .01)
    strap(parent, STRAP, line, tilt, .17, .06)
    low = min(line, key=lambda p: p.y)
    ball(parent, GOLD, .27, low + Vector((0, -.05, -.16)))
    belt = girdle(tree, (0, -.12, 0), (0, 1, .06), .008)
    strap(parent, STRAP, belt, (0, 1, .06), .13, .045)
    ties = {}
    for s in (1, -1):
        ties[s] = tree.ray_cast(Vector((0, -.12, .1)), Vector((s, 0, 0)))[0] + Vector((s * .04, 0, 0))
        ball(parent, GOLD, .13, ties[s])
        ties[s, "neck"] = max(line, key=lambda p: p.x * s)
        ties[s, "rump"] = tree.ray_cast(Vector((0, .75, .15)), Vector((s, 0, 0)))[0] + Vector((s * .05, 0, 0))
    return ties


# --- the sleigh. Side views as (forward, up)
HALF, THICK = 2.15, .2
TOPLINE = [(-3.05, 3.45), (-2.65, 3.1), (-2.1, 2.7), (-1.3, 2.25), (-.3, 1.98), (.8, 1.88), (1.8, 1.95), (2.6, 2.2), (3.1, 2.55)]
FRONT = [(3.42, 2.0), (3.45, 1.3), (3.2, .6), (2.55, .14), (1.6, 0)]
BACK = [(-1.6, 0), (-2.45, .15), (-2.95, .75), (-3.15, 1.8), (-3.2, 2.8)]
RUNNER = [(-3.45, -.8), (-3.0, -1.08), (-1.5, -1.15), (1.5, -1.15), (2.8, -1.12), (3.65, -.85), (4.05, -.3), (3.85, .22), (3.4, .22), (3.25, -.12), (3.5, -.3), (3.65, -.15)]
yz = lambda line, x: [(x, -p[0], p[1]) for p in line]


def roll(parent, mat, f, z, r, half):
    """A round bar across the sleigh."""
    n = 40
    V = [(x, -f + q * math.cos(a), z + q * math.sin(a)) for x, q in ((-half, r - .05), (-half + .05, r), (half - .05, r), (half, r - .05))
         for a in (math.tau * i / n for i in range(n))]
    F = [(j * n + i, j * n + (i + 1) % n, (j + 1) * n + (i + 1) % n, (j + 1) * n + i) for j in range(3) for i in range(n)]
    ob = solid(parent, mat, V, F + [list(range(n))[::-1], [3 * n + i for i in range(n)]])
    ob.data.set_sharp_from_angle(angle=math.radians(40))


def garland(root, points, size=.24):
    """A fir garland of overlapping toothed cones, with coloured bulbs."""
    line = smooth(points, steps=40)
    far = np.r_[0, np.cumsum([(b - a).length for a, b in zip(line, line[1:])])]
    at = lambda d: Vector([np.interp(d, far, [p[i] for p in line]) for i in range(3)])
    n, count = 18, int(far[-1] / .17)
    for k in range(count):
        p, d = at(k * .17), (at(k * .17 + .05) - at(k * .17 - .05)).normalized()
        a = d.orthogonal().normalized()
        b = d.cross(a)
        tooth = lambda i: (1.0 if i % 2 else .72) * size
        V = [p + d * .16] + [p - d * (.08 if i % 2 else .02) + (a * math.cos(math.tau * i / n + k) + b * math.sin(math.tau * i / n + k)) * tooth(i) for i in range(n)]
        ob = solid(root, GREEN, V + [p - d * .02], [(0, i + 1, (i + 1) % n + 1) for i in range(n)] + [(n + 1, (i + 1) % n + 1, i + 1) for i in range(n)])
        ob.data.shade_flat()
        if k % 3 == 1:
            ball(root, LIGHTBULBS[k // 3 % 3], .15, p + Vector((.21, -.03, (.10, -.12, 0)[k // 3 % 3])))


def gift(root, mat, ribbon, size, loc, turn):
    g = group(root, loc, (0, 0, turn))
    w, d, h = size
    box(g, mat, size, (0, 0, 0), bevel=.06)
    box(g, mat, (w + .1, d + .1, .24), (0, 0, h / 2 - .05), bevel=.05)
    for a, b in ((w + .14, .2), (.2, d + .14)):
        box(g, ribbon, (a, b, .28), (0, 0, h / 2 - .05), bevel=.03)
        box(g, ribbon, (a - .1, b - .03, h), (0, 0, -.02), bevel=.03)
    for s in (1, -1):
        ball(g, ribbon, (.42, .2, .26), (s * .2, 0, h / 2 + .2), (0, s * -25, 0))
    ball(g, ribbon, .17, (0, 0, h / 2 + .14))


root = group(rot=(-CLIMB, 0, -YAW))
sled = group(root, scale=SLED)
line = smooth(TOPLINE + FRONT + BACK, closed=True)
for x in (HALF, -HALF):
    draw_in("front" if x > 0 else "back")
    # the side: a flat red panel, framed in wood
    n = len(line)
    solid(sled, RED if x > 0 else DEEP, [(x + s * THICK / 2, -p.x, p.y) for s in (1, -1) for p in line],
          [list(range(n)), [n + i for i in range(n)][::-1]]).data.shade_flat()
    inlay = [((p.x + .1) * .85 - .1, (p.y - 1.1) * .74 + 1.05) for p in line]
    tube(sled, GOLD, [(x + math.copysign(THICK / 2, x), -f, z) for f, z in inlay], .035, closed=True, raw=True)
    plank(sled, WOOD, yz(line, x), .42, .24, closed=True)
    plank(sled, WOOD, yz(smooth(RUNNER), x), .34, .24, taper=lambda t: 1 - .3 * max(0, t - .6) / .4)
    for f, lean in ((-1.9, -.35), (1.9, .35)):
        plank(sled, WOOD, yz([(f, 0), (f + lean, -1.12)], x), .26, .3)
draw_in("back")
for f in (-2.25, 2.25):
    plank(sled, WOOD, [(-HALF, -f, -1.05), (HALF, -f, -1.05)], .24, .16, across=(0, 1, 0))
# the rolled front and back, with wooden ends
for name, f, z, r in (("front", 3.28, 2.62, .36), ("back", -3.15, 3.5, .34)):
    draw_in(name)
    roll(sled, RED, f, z, r, HALF - .1)
    for x in (HALF, -HALF):
        g = group(sled, (x, 0, 0))
        roll(g, WOOD, f, z, r + .1, .26)
        roll(g, GOLD, f, z, .13, .31)


def across(mat, points, thick=.16):
    """A board that follows a side view line, from wall to wall."""
    plank(sled, mat, yz(smooth(points), 0), HALF * 2 - .1, thick)


draw_in("front")
across(RED, [(3.1, 2.45), *FRONT, (0, 0)])
draw_in("back")
across(DEEP, [(0, 0), *BACK])
box(sled, DEEP, (HALF * 2 - .2, 1.7, 1.3), (0, .75, .85), bevel=.2)
for i in range(4):
    box(sled, SEATING, ((HALF * 2 - .2) / 4, .45, 2.3), ((i - 1.5) * (HALF * 2 - .2) / 4, 1.75, 2.35), (-12, 0, 0), bevel=.17)
gift(sled, GREEN, GOLD, (1.2, 1.0, 1.5), (1.15, 2.5, 3.3), 6)
gift(sled, BLUE, WHITE, (1.1, 1.0, 1.7), (-.2, 2.5, 3.5), -5)
gift(sled, WHITE, STRAP, (1.1, .9, 1.2), (-1.35, 2.5, 3.2), 10)
draw_in("front")
garland(sled, yz([(3.0, 2.3), (2.3, 1.55), (1.5, 1.35), (.7, 1.5), (0, 1.85), (-.7, 1.5), (-1.4, 1.5), (-2.0, 1.85), (-2.6, 2.75)], HALF + .28))
# a lantern on the front corner
g = group(sled, (HALF + .1, -3.75, 2.75))
tube(g, WOOD, [(0, .35, .25), (0, .3, .75), (0, 0, .95), (0, -.28, .8), (0, -.3, .62)], .055)
for size, z, mat in (((.16, .16, .1), .58, GOLD), ((.46, .46, .12), .5, GOLD), ((.34, .34, .5), .2, GLOW), ((.46, .46, .1), -.08, GOLD)):
    box(g, mat, size, (0, -.3, z), bevel=.04)
for a in (-1, 1):
    for b in (-1, 1):
        box(g, GOLD, (.06, .06, .5), (a * .17, -.3 + b * .17, .2), bevel=.02)

for (x, f, z, size, turn, up), stride, nose in ((LEAD, GALLOP, NOSE), (SECOND, LEAP, HOOF)):
    deer = group(root, (x, -f, z), (-up, 0, 0), size)
    ties = reindeer(deer, stride, turn, nose)
    for s in (1, -1):
        a, b, rump = (deer.matrix_basis @ ties[k] for k in (s, (s, "neck"), (s, "rump")))
        dash = Vector((x + s * .45, -3.4, 2.5))
        tube(root, STRAP, [b, (a + b) / 2 + Vector((s * .1, 0, -.08)), a, rump, (rump + dash) / 2 - Vector((0, 0, .2)), dash], .045)
        ball(root, GOLD, .2, dash)


# --- Santa. Sizes in studs, from the underside of his thighs, before RIDER_SIZE
HANDS = [Vector((s * 1.12, -1.75, 1.2)) for s in (-1, 1)]
draw_in("santa")
santa = group(root, SEAT, scale=RIDER_SIZE)
trunk = group(santa, (0, 0, .1), (5, 0, 0))
box(trunk, RED, (2, 1.1, 2), (0, 0, 1), bevel=.18)
box(trunk, WHITE, (.36, 1.18, 1.9), (0, -.02, 1.02), bevel=.08)
box(trunk, BLACK, (2.08, 1.22, .34), (0, 0, .5), bevel=.08)
box(trunk, GOLD, (.56, .2, .46), (0, -.6, .5), bevel=.07)
for s, hand in zip((-1, 1), HANDS):
    shoulder, elbow = Vector((s * 1.36, -.12, 1.72)), Vector((s * 1.42, -.62, .98))
    limb(santa, RED, shoulder + Vector((0, .1, .3)), elbow, .84)
    limb(santa, RED, elbow + (elbow - hand).normalized() * .25, hand.lerp(elbow, .42), .8)
    limb(santa, WHITE, hand.lerp(elbow, .5), hand.lerp(elbow, .24), .92, bevel=.12)
    box(santa, BLACK, (.62, .68, .62), hand, bevel=.24)
    knee = Vector((s * .56, -1.7, .5))
    limb(santa, RED, (s * .52, 0, .46), knee, .92)
    limb(santa, BLACK, knee, knee + Vector((0, -.35, -1.55)), .9)
head = group(santa, (0, -.2, 2.68), (2, 0, 28))
box(head, SKIN, (1.24, 1.2, 1.2), (0, 0, 0), bevel=.36)
box(head, WHITE, (1.36, .62, .78), (0, -.42, -.42), bevel=.28)
box(head, WHITE, (.92, .5, .6), (0, -.5, -.84), bevel=.24)
ball(head, SKIN, (.27, .24, .23), (0, -.7, 0))
for s in (-1, 1):
    box(head, WHITE, (.2, .7, .72), (s * .6, -.1, -.06), bevel=.09)
    ball(head, WHITE, (.54, .27, .24), (s * .22, -.74, -.17), (0, s * 14, 0))
    ball(head, EYE, (.15, .1, .27), (s * .27, -.585, .16))
box(head, WHITE, (1.5, 1.46, .4), (0, 0, .5), bevel=.19)
hat = [((0, .02, .7), .6), ((0, .1, 1.1), .46), ((.24, .22, 1.42), .3), ((.62, .36, 1.45), .2), ((.9, .42, 1.18), .14)]
blend(head, RED, [(a, b, ra, rb, .06) for (a, ra), (b, rb) in zip(hat, hat[1:])])
ball(head, WHITE, .42, (.98, .44, .98))
to_root = Matrix.Translation(SEAT) @ Matrix.Scale(RIDER_SIZE, 4)
hands = [to_root @ h for h in HANDS]
dash = [Vector((h.x * .35, -3.2, 2.7)) for h in hands]      # where the reins come out of the sleigh's front
for a, b in zip(dash, hands):
    tube(root, STRAP, [a, (a + b) / 2 - Vector((0, 0, .05)), b], .05)

# --- the pictures
out, percent = (sys.argv[sys.argv.index("--") + 1:] + ["200"])[:2]
cam = set_up(CAMERA, CANVAS, int(percent), LIGHTS, SKY, samples=96)
shoot(out + "/full.png", ("back", "santa", "front"))
shoot(out + "/back.png", ("back",), gone=("santa",))
shoot(out + "/shade.png", ("back",))
shoot(out + "/santa.png", ("santa",), cut=("back",))
shoot(out + "/front.png", ("front",), cut=("back",), gone=("santa",))

# The rider's own axes are x to his left, y up, z to his front, as in glTF. The model's are x left, y back, z up.
world, turn = root.matrix_world, Matrix(((1, 0, 0, 0), (0, 0, -1, 0), (0, 1, 0, 0), (0, 0, 0, 1)))
marks = {"seat": world @ Vector(SEAT), "right hand": world @ hands[0], "left hand": world @ hands[1],
         "right rein": world @ dash[0], "left rein": world @ dash[1]}
rows = lambda m: [list(r) for r in m]
json.dump(dict(canvas=CANVAS, camera=CAMERA, yaw=YAW, climb=CLIMB, rider_size=RIDER_SIZE,
               view=rows(cam.matrix_world.inverted()),
               projection=rows(cam.calc_matrix_camera(bpy.context.evaluated_depsgraph_get(), x=CANVAS[2], y=CANVAS[3])),
               rider=rows(world @ to_root @ turn), marks={k: list(v) for k, v in marks.items()},
               vertical_fov=2 * math.degrees(math.atan(CANVAS[3] / CAMERA["PX"] / 2 / CAMERA["DISTANCE"])),
               shift=[cam.data.shift_x, cam.data.shift_y], lights=LIGHTS, lit=LIT, sky=[SKY, linear(SKY_COLOUR)], rein=[linear("B3202A"), .05]),
          open(out + "/scene.json", "w"))
draw_in("marks")
for mark, colour in zip(marks.values(), ("FF0000", "00FF00", "0000FF", "FFFF00", "FF00FF")):
    ball(None, matte("mark", colour, 1, glow=3), .12, mark)
shoot(out + "/marks.png", ("marks",), gone=("back", "santa", "front"))
