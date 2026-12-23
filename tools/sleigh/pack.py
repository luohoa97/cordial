"""Finishes the layers that sleigh.py renders: python3 pack.py RAW OUT

Puts the shadow on the page into back.png and Santa's shadow on the sleigh into santa.png, clears what
front.png hides, shrinks the files, and writes slot.json, camera.json and place.json. Then checks that the
layers add up to the render of the whole scene, and that camera.json's numbers meet its dots.
"""
import json
import math
import os
import sys

import numpy as np
from PIL import Image, ImageFilter

SHADOW = dict(offset=(-6, 30), blur=15, dark=.42)       # on the page, in page pixels
FADE = 20, 10, 14, 24                                   # it ends before the canvas does: left, top, right, bottom
STEP = 2                                                # colours are rounded to this, for smaller files
# Roblox's 720x720 picture: the middle between the feet, its pixels per stud. In the seat it is a bit smaller
# than the 3D character and sits higher (in studs), or its feet would hang out under the sleigh.
FEET, STUD, SHRINK, LIFT = (362.3, 539.9), 74.9, .88, .5

raw, out = sys.argv[1:]
os.makedirs(out, exist_ok=True)
scene = json.load(open(f"{raw}/scene.json"))
left, top, width, height = scene["canvas"]


def load(path):
    return np.array(Image.open(path).convert("RGBA")).astype(float)


layers = {n: load(f"{raw}/{n}.png") for n in ("back", "santa", "front")}
k = layers["back"].shape[1] / width                     # picture pixels per page pixel


def blur(alpha, radius):
    return np.array(Image.fromarray(alpha.round().astype(np.uint8)).filter(ImageFilter.GaussianBlur(radius * k))).astype(float)


def over(a, b):
    """Picture a on picture b, both with straight alpha."""
    fa, fb = a[..., 3:] / 255, b[..., 3:] / 255
    both = fa + fb * (1 - fa)
    return np.dstack([(a[..., :3] * fa + b[..., :3] * fb * (1 - fa)) / np.maximum(both, 1e-6), both * 255])


def black(alpha):
    return np.dstack([np.zeros((*alpha.shape, 3)), alpha])


# --- shadows
shape = over(layers["front"], layers["back"])[..., 3]
dx, dy = (round(v * k) for v in SHADOW["offset"])
moved = np.zeros_like(shape)
moved[dy:, :dx] = shape[:-dy, -dx:]
y, x = np.mgrid[0:shape.shape[0], 0:shape.shape[1]] / k
edge = np.minimum.reduce([x / FADE[0], y / FADE[1], (width - 1 / k - x) / FADE[2], (height - 1 / k - y) / FADE[3]]).clip(0, 1)
page_shadow = black(blur(moved, SHADOW["blur"]) * SHADOW["dark"] * edge ** 2 * (3 - 2 * edge))

light, dim = (p[..., :3].sum(2) + 6 for p in (layers["back"], load(f"{raw}/shade.png")))
shade = blur(255 * (1 - dim / light).clip(0, 1) * (layers["back"][..., 3] > 254), .4)
shade = black(np.where(shade > 5, shade, 0))

whole = over(load(f"{raw}/full.png"), page_shadow)
layers["back"] = over(layers["back"], page_shadow)
layers["santa"] = over(layers["santa"], shade)

# --- the files. What front.png hides goes, except near its edge, where scaling would show the hole.
covered = np.array(Image.fromarray((layers["front"][..., 3] >= 254.5).astype(np.uint8)).filter(ImageFilter.MinFilter(9))) > 0
for name, px in layers.items():
    px = px.round().clip(0, 255)
    if name != "front":
        px[covered] = 0
    px[px[..., 3] == 0] = 0
    px[..., :3] = (px[..., :3] / STEP).round() * STEP
    layers[name] = px
    Image.fromarray(px.astype(np.uint8)).save(f"{out}/{name}.png", optimize=True)

# --- the numbers
view, projection, rider = (np.array(scene[n]) for n in ("view", "projection", "rider"))


def canvas_at(point):
    """Where a point of the scene is on the canvas, in parts of its width and height."""
    p = projection @ view @ np.array([*point, 1])
    return (p[0] / p[3] + 1) / 2, (1 - p[1] / p[3]) / 2


def save(name, data):
    with open(f"{out}/{name}.json", "w") as f:
        f.write(json.dumps(data, indent=1) + "\n")


save("place", dict(x=left, y=top, width=width, height=height))

seat = scene["marks"]["seat"]
depth = -(view @ np.array([*seat, 1]))[2]
stud = scene["camera"]["PX"] * scene["camera"]["DISTANCE"] / depth * scene["rider_size"]       # page pixels, at the seat
sx, sy = canvas_at(seat)
size = 720 / STUD * stud * SHRINK
slot = dict(x=sx - FEET[0] / 720 * size / width, y=sy - (LIFT * stud + (FEET[1] - 2 * STUD) / 720 * size) / height,
            width=size / width, height=size / height)
save("slot", {n: round(v, 4) for n, v in slot.items()})

lights = []
for power, _, place, colour in scene["lights"]:
    way, axis = np.array(place) - seat, np.array(place) - scene["lit"]
    far = np.linalg.norm(way)
    strength = power / (math.pi * far) ** 2 * (way @ axis) / far / np.linalg.norm(axis)
    lights.append(dict(direction=(way / far).round(4).tolist(), colour=colour, strength=round(strength, 3)))
to_rider = np.linalg.inv(rider)
save("camera", dict(
    about=[
        "World axes, right-handed, one unit is a stud: x to the picture's right, y away from the viewer, z up. The camera is level with x.",
        "Rider axes: x to the rider's left, y up, z to the rider's front. The origin is on the seat, under the thighs below the hip joints.",
        "Matrices are lists of rows, for column vectors: clip = projection * view * rider * point.",
        "Clip space is OpenGL's (x right, y up, z from -1 near to 1 far). The camera looks along its own -z.",
        "Roblox's avatar.obj has y up and its front at -z: turn it by 180 degrees about y first.",
        "view is made of pitch (down) and distance (to the world's origin), rider of yaw (0 would face the viewer), climb and scale.",
        "projection is made of vertical_fov, the canvas and shift (parts of the canvas width, as in Blender).",
        "canvas is in page pixels, place.json puts it on the page. points_on_canvas are parts of its width and height, from the top left.",
        "Lights: direction points to the light, in world axes. Colours are linear. A matt surface that faces the light gives off",
        "its colour * light colour * strength, and everywhere its colour * ambient. Blender then applied Khronos PBR Neutral.",
    ],
    canvas=[width, height], yaw=scene["yaw"], climb=scene["climb"], pitch=scene["camera"]["PITCH"], distance=scene["camera"]["DISTANCE"],
    vertical_fov=scene["vertical_fov"], shift=scene["shift"], near=.1, far=1000, view=scene["view"], projection=scene["projection"],
    rider=scene["rider"], rider_scale=scene["rider_size"], points_in_world=scene["marks"],
    points_for_rider={n: (to_rider @ [*p, 1])[:3].round(4).tolist() for n, p in scene["marks"].items()},
    points_on_canvas={n: [round(v, 5) for v in canvas_at(p)] for n, p in scene["marks"].items()},
    reins=dict(colour=scene["rein"][0], radius=scene["rein"][1]),
    lights=lights, ambient=[round(c * scene["sky"][0], 4) for c in scene["sky"][1]]))

# --- the checks
stack = over(layers["front"], over(layers["santa"], layers["back"]))
for page in (0x22, 0x22, 0x26), (0xfa,) * 3:
    page = np.dstack([np.full(shape.shape, v, float) for v in (*page, 255)])
    off = np.abs(over(stack, page) - over(whole, page))[..., :3].max(2)
    print(f"layers against the whole render: largest {off.max():.0f} of 255, mean {off.mean():.2f}, over 16: {(off > 16).mean():.3%}")
    assert off.mean() < 1 and (off > 16).mean() < .002
Image.fromarray((off * 8).clip(0, 255).astype(np.uint8)).save(f"{raw}/difference.png")

saved = json.load(open(f"{out}/camera.json"))
dots = load(f"{raw}/marks.png")
for (name, at), colour in zip(saved["points_on_canvas"].items(), ((1, 0, 0), (0, 1, 0), (0, 0, 1), (1, 1, 0), (1, 0, 1))):
    middle = dots[..., :3].mean(2, keepdims=True)
    mine = (((dots[..., :3] > middle) == colour).all(2)) * (dots[..., 3] > 127)
    ys, xs = np.where(mine)
    miss = math.dist(((xs.mean() + .5) / k, (ys.mean() + .5) / k), (at[0] * width, at[1] * height))
    print(f"{name}: {miss:.2f} page pixels between camera.json and the render")
    assert miss < 1
solid = np.where(over(layers["santa"], over(layers["front"], layers["back"]))[..., 3] > 200)
print(f"on the page: x {left + solid[1].min() / k:.0f} to {left + solid[1].max() / k:.0f}, y {top + solid[0].min() / k:.0f} to {top + solid[0].max() / k:.0f}")
sizes = [os.path.getsize(f"{out}/{n}.png") // 1000 for n in layers]
print("back, santa, front:", sizes, "kB, together", sum(sizes))
