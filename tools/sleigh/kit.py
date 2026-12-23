"""For sleigh.py, inside Blender: simple shapes, matte materials, camera, light and the layers. Units are studs.
Models face -Y, their left side is +X, and the root is turned so that they fly to the picture's left."""
import json, math, os, sys
import bmesh, bpy
import numpy as np
from mathutils import Matrix, Vector
from mathutils.bvhtree import BVHTree

bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.context.scene
layers = {"back": [], "santa": [], "front": [], "marks": []}
current = "back"


def draw_in(name):
    """The picture that whatever is made from now on belongs to."""
    global current
    current = name


def linear(c):
    return [v / 12.92 if v <= .04045 else ((v + .055) / 1.055) ** 2.4 for v in (int(c[i:i + 2], 16) / 255 for i in (0, 2, 4))]


def matte(name, colour, rough=.6, glow=0):
    m = bpy.data.materials.new(name)
    m.use_nodes = True
    s = m.node_tree.nodes["Principled BSDF"]
    s.inputs["Base Color"].default_value = (*linear(colour), 1)
    s.inputs["Roughness"].default_value = rough
    s.inputs["Specular IOR Level"].default_value = .3
    s.inputs["Emission Color"].default_value = (*linear(colour), 1)
    s.inputs["Emission Strength"].default_value = glow
    return m


# --- shapes
def group(parent=None, loc=(0, 0, 0), rot=(0, 0, 0), scale=1):
    ob = bpy.data.objects.new("group", None)
    scene.collection.objects.link(ob)
    ob.parent, ob.location, ob.scale = parent, loc, (scale,) * 3
    ob.rotation_euler = [math.radians(a) for a in rot]
    return ob


def add(data, mat, parent, loc=(0, 0, 0), rot=(0, 0, 0)):
    ob = bpy.data.objects.new(data.name, data)
    scene.collection.objects.link(ob)
    ob.parent, ob.location = parent, loc
    ob.rotation_euler = [math.radians(a) for a in rot]
    if mat:
        data.materials.append(mat)
    layers[current].append(ob)
    return ob


def solid(parent, mat, verts, faces, **k):
    me = bpy.data.meshes.new("mesh")
    me.from_pydata([tuple(v) for v in verts], [], faces)
    me.shade_smooth()
    return add(me, mat, parent, **k)


def box(parent, mat, size, loc, rot=(0, 0, 0), bevel=.1):
    x, y, z = (s / 2 for s in size)
    ob = solid(parent, mat, [(a * x, b * y, c * z) for c in (-1, 1) for a, b in ((-1, -1), (1, -1), (1, 1), (-1, 1))],
               [(3, 2, 1, 0), (4, 5, 6, 7), (0, 1, 5, 4), (1, 2, 6, 5), (2, 3, 7, 6), (3, 0, 4, 7)], loc=loc, rot=rot)
    mod = ob.modifiers.new("bevel", "BEVEL")
    mod.width, mod.segments, mod.harden_normals = min(bevel, min(size) * .49), 4, True
    return ob


def ball(parent, mat, size, loc, rot=(0, 0, 0)):
    me, bm = bpy.data.meshes.new("ball"), bmesh.new()
    bmesh.ops.create_uvsphere(bm, u_segments=40, v_segments=24, radius=.5)
    bm.to_mesh(me)
    bm.free()
    me.shade_smooth()
    ob = add(me, mat, parent, loc, rot)
    ob.scale = size if hasattr(size, "__len__") else (size,) * 3
    return ob


def smooth(points, closed=False, steps=10):
    """Catmull-Rom curve through the points."""
    n = len(points)
    at = (lambda i: points[i % n]) if closed else (lambda i: points[max(0, min(n - 1, i))])
    out = []
    for i in range(n if closed else n - 1):
        p = [Vector(at(i + k)) for k in (-1, 0, 1, 2)]
        for t in (s / steps for s in range(steps)):
            out.append(.5 * (2 * p[1] + (p[2] - p[0]) * t + (2 * p[0] - 5 * p[1] + 4 * p[2] - p[3]) * t * t
                             + (3 * p[1] - p[0] - 3 * p[2] + p[3]) * t ** 3))
    return out if closed else out + [Vector(points[-1])]


def tube(parent, mat, points, radius, closed=False, raw=False):
    line = points if raw else smooth(points, closed)
    c = bpy.data.curves.new("tube", "CURVE")
    c.dimensions, c.bevel_depth, c.bevel_resolution, c.use_fill_caps = "3D", radius, 5, True
    s = c.splines.new("POLY")
    s.points.add(len(line) - 1)
    for p, q in zip(s.points, line):
        p.co = (*q, 1)
    s.use_cyclic_u, s.use_smooth = closed, True
    return add(c, mat, parent)


def plank(parent, mat, line, width, height, closed=False, across=(1, 0, 0), taper=None):
    """A flat bar with soft edges along a line. `width` is its size in the direction `across`."""
    line, across = [Vector(p) for p in line], Vector(across)
    r, n, taper = min(width, height) * .28, len(line), taper or (lambda t: 1)
    section = [(sx * (width / 2 - r) + r * math.cos(a), sy * (height / 2 - r) + r * math.sin(a))
               for i, (sx, sy) in enumerate(((1, 1), (-1, 1), (-1, -1), (1, -1))) for a in (math.pi / 2 * (i + k / 4) for k in range(5))]
    m, verts = len(section), []
    for i, p in enumerate(line):
        d = (line[(i + 1) % n if closed else min(i + 1, n - 1)] - line[(i - 1) if closed else max(i - 1, 0)]).normalized()
        side = (across - d * across.dot(d)).normalized()
        up, s = d.cross(side), taper(i / (n - 1))
        verts += [p + side * a + up * b * s for a, b in section]
    faces = [(i * m + k, i * m + (k + 1) % m, (i + 1) % n * m + (k + 1) % m, (i + 1) % n * m + k)
             for i in range(n if closed else n - 1) for k in range(m)]
    if not closed:
        faces += [list(range(m))[::-1], [(n - 1) * m + k for k in range(m)]]
    ob = solid(parent, mat, verts, faces)
    ob.data.set_sharp_from_angle(angle=math.radians(50))
    return ob


def girdle(tree, middle, normal, off=.0, count=64):
    """The line around a body where a plane cuts it, seen from `middle`: for straps and collars."""
    middle, normal = Vector(middle), Vector(normal).normalized()
    a = normal.orthogonal().normalized()
    b, line = normal.cross(a), []
    for i in range(count):
        d = a * math.cos(math.tau * i / count) + b * math.sin(math.tau * i / count)
        hit = tree.ray_cast(middle, d)[0]
        line.append(hit + d * off if hit else None)
    known = [i for i in range(count) if line[i]]
    return [line[i] or line[min(known, key=lambda k: abs(k - i))] for i in range(count)]


def strap(parent, mat, line, normal, width, thick):
    return plank(parent, mat, line, width, thick, closed=True, across=normal)


def tree_of(ob):
    dg = bpy.context.evaluated_depsgraph_get()
    return BVHTree.FromObject(ob, dg)


# --- the pictures
def limb(parent, mat, a, b, thick, bevel=.16):
    """A box from a to b."""
    a, b = Vector(a), Vector(b)
    ob = box(parent, mat, (thick, thick, (b - a).length), (a + b) / 2, bevel=bevel)
    ob.rotation_euler = (b - a).to_track_quat("Z", "Y").to_euler()
    return ob


def set_up(camera, canvas, percent, lights, sky, samples):
    """camera: PITCH, DISTANCE, PX (page pixels per stud at the root), AT (the root's page pixel).
    canvas: left, top, width and height on the page. Returns the camera."""
    pitch, distance = math.radians(camera["PITCH"]), camera["DISTANCE"]
    left, top, width, height = canvas
    cam = bpy.data.objects.new("camera", bpy.data.cameras.new("camera"))
    scene.collection.objects.link(cam)
    scene.camera = cam
    cam.location = (0, -math.cos(pitch) * distance, math.sin(pitch) * distance)
    cam.rotation_euler = (math.pi / 2 - pitch, 0, 0)
    cam.data.sensor_fit = "HORIZONTAL"
    cam.data.angle = 2 * math.atan(width / camera["PX"] / 2 / distance)
    cam.data.shift_x = .5 - (camera["AT"][0] - left) / width
    cam.data.shift_y = (camera["AT"][1] - top - height / 2) / width
    for power, size, loc, colour in lights:
        l = bpy.data.lights.new("light", "AREA")
        l.energy, l.size, l.color = power, size, colour
        o = bpy.data.objects.new("light", l)
        scene.collection.objects.link(o)
        o.location = loc
        o.rotation_euler = (Vector(LIT) - o.location).to_track_quat("-Z", "Y").to_euler()
    scene.world = bpy.data.worlds.new("world")
    scene.world.use_nodes = True
    bg = scene.world.node_tree.nodes["Background"].inputs
    bg[0].default_value, bg[1].default_value = (*linear(SKY_COLOUR), 1), sky
    r = scene.render
    r.engine, scene.cycles.device, scene.cycles.samples = "CYCLES", "CPU", samples
    scene.cycles.use_denoising, scene.cycles.max_bounces, r.use_persistent_data = True, 4, True
    r.film_transparent, scene.view_settings.view_transform = True, "Khronos PBR Neutral"
    r.resolution_x, r.resolution_y, r.resolution_percentage = width, height, percent
    r.image_settings.file_format, r.image_settings.color_mode = "PNG", "RGBA"
    bpy.context.view_layer.update()
    return cam


LIT, SKY_COLOUR = (-3, 0, 1), "F2F4FA"      # what the lights point at


def shoot(path, seen, cut=(), gone=()):
    """Renders the layers `seen`. Those in `cut` hide them without being seen, those in `gone` are not
    there at all, and the others are only noticed by their shadow and the light they throw back."""
    for name, obs in layers.items():
        for ob in obs:
            ob.hide_render = name in gone
            ob.visible_camera = name in seen or name in cut
            ob.is_holdout = name in cut
    scene.render.filepath = os.path.abspath(path)
    bpy.ops.render.render(write_still=True)
