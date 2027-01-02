"""A 50 ml luxury perfume bottle to real measurements, for Tequila: OREN
Ambre Nuit, an amber sun in a block of crystal, cut to throw light.

    blender -b --factory-startup --python bottle.py -- OUT.glb [--exploded]

Built in millimetres, exported in metres, standing on z = 0 (glTF's y).

- Glass: a polished arch 72 x 36 x 79 mm, cut flat on top where the cap
  sits, with a 4 mm bevel round its front and a 2 mm one round its back. In it
  a round hollow 56 mm across and 23 deep, over 19 mm of solid glass, heavy
  flint the way a luxury bottle is. An FEA 15 neck with an 8 mm bore. One
  watertight solid, and optics as much as a bottle:
  - its back is cut with 36 rays from edge to edge, each a V of two flat
    facets 14 degrees off the back's plane: 72 small prisms, which break the
    light into its colours and send each facet's part its own way;
  - its front swells over the hollow into a lens 54 mm across, which gathers
    what the prisms send into a ring on the table, a dash for every facet.
  Flat facets, not grooves: a groove's round floor spreads what it gets, and
  the first tries threw a smear.
- Liquid: 50 ml, filled to the shoulder, with the meniscus a real liquid pulls
  up the walls (1.1 mm), and 0.15 mm into the glass all round, so Tequila's
  medium stack puts the glass-to-liquid boundary exactly on the cavity's wall.
- Hardware: a polished ring on the glass, a crimped collar with two fine
  grooves, the pump's housing in the neck, the spray actuator with its orifice,
  a 3 mm dip tube of the clear sort that goes unseen in the perfume, and a
  solid cap 30 mm across, milled with 36 flutes, an onyx disc let into its top.
- Plate and Print: the name in dark ink on a gold plate at the foot. On the
  glass itself it was lost among the cuts.
"""
import math
import sys

import bmesh
import bpy
from mathutils import Matrix, Vector

argv = sys.argv[sys.argv.index('--') + 1:]
OUT = argv[0]
EXPLODED = '--exploded' in argv

bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.context.scene


def material(name, color):
    m = bpy.data.materials.new(name)
    m.diffuse_color = (*color, 1.0)
    return m


MATS = {name: material(name, c) for name, c in (
    ('Glass', (0.9, 0.95, 0.95)), ('Liquid', (0.85, 0.45, 0.12)), ('Collar', (0.9, 0.75, 0.4)),
    ('Actuator', (0.9, 0.75, 0.4)), ('Cap', (0.9, 0.75, 0.4)), ('Ring', (0.9, 0.75, 0.4)), ('Onyx', (0.02, 0.02, 0.02)),
    ('Plate', (0.9, 0.75, 0.4)), ('Pump', (0.9, 0.9, 0.9)), ('Dip tube', (0.95, 0.95, 0.95)), ('Print', (0.03, 0.02, 0.02)))}


def new_object(name, mesh):
    ob = bpy.data.objects.new(name, mesh)
    scene.collection.objects.link(ob)
    return ob


def finish(ob, name, mat, smooth_angle):
    """`ob` as a part of the product: its name, its material and its edges."""
    mesh = ob.data
    ob.name = mesh.name = name
    mesh.materials.clear()
    mesh.materials.append(MATS[mat])
    for p in mesh.polygons:
        p.use_smooth = True
    mesh.set_sharp_from_angle(angle=math.radians(smooth_angle))
    return ob


def made(name, verts, faces):
    """A mesh of `verts` and `faces`, closed up and turned outwards."""
    bm = bmesh.new()
    points = [bm.verts.new(v) for v in verts]
    for f in faces:
        bm.faces.new([points[i] for i in f])
    bmesh.ops.remove_doubles(bm, verts=bm.verts, dist=1e-5)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    open_edges = sum(1 for e in bm.edges if not e.is_manifold)
    if open_edges:
        raise SystemExit(f'{name}: {open_edges} open edges')
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    return new_object(name, mesh)


def boolean(target, tool, op):
    mod = target.modifiers.new(op, 'BOOLEAN')
    mod.operation = op
    mod.solver = 'EXACT'
    mod.object = tool
    mesh = bpy.data.meshes.new_from_object(target.evaluated_get(bpy.context.evaluated_depsgraph_get()))
    old = target.data
    target.modifiers.clear()
    target.data = mesh
    bpy.data.meshes.remove(old)
    bpy.data.objects.remove(tool)
    return target


def revolve(name, profile, segments=192, about='Z', at=(0, 0, 0)):
    """A solid of revolution from a closed (r, h) profile, round Z or Y."""
    n, verts, faces = len(profile), [], []
    for j in range(segments):
        a = 2 * math.pi * j / segments
        for r, h in profile:
            x, y, z = (r * math.cos(a), r * math.sin(a), h) if about == 'Z' else (r * math.cos(a), h, r * math.sin(a))
            verts.append((x + at[0], y + at[1], z + at[2]))
    for j in range(segments):
        for i in range(n):
            a, b = j * n, (j + 1) % segments * n
            k = (i + 1) % n
            if profile[i][0] == 0.0 and profile[k][0] == 0.0:
                continue
            quad = [a + i, b + i, b + k, a + k]
            if profile[i][0] == 0.0:
                quad = [a + i, b + k, a + k]
            elif profile[k][0] == 0.0:
                quad = [a + i, b + i, a + k]
            faces.append(quad)
    return made(name, verts, faces)


def arc(cx, cz, r, a0, a1, n=10):
    return [(cx + r * math.cos(a0 + (a1 - a0) * i / n), cz + r * math.sin(a0 + (a1 - a0) * i / n)) for i in range(n + 1)]


def eased(points, radius, steps=6):
    """An open line of points with every corner between its ends rounded."""
    out = [points[0]]
    for before, corner, after in zip(points, points[1:], points[2:]):
        b, c, a = Vector(before), Vector(corner), Vector(after)
        u, v = (b - c).normalized(), (a - c).normalized()
        half = u.angle(v) / 2
        centre = c + (u + v).normalized() * (radius / math.sin(half))
        start, end = c + u * (radius / math.tan(half)) - centre, c + v * (radius / math.tan(half)) - centre
        turn = start.angle(end)
        for i in range(steps + 1):
            t = i / steps
            out.append(tuple(centre + (start * math.sin((1 - t) * turn) + end * math.sin(t * turn)) / math.sin(turn)))
    return out + [points[-1]]


# ---- glass --------------------------------------------------------------
HALF_W, HALF_D = 36.0, 18.0
CENTRE = 47.0                       # of the arch and of the cavity in it
LAND = 16.5                         # half the flat cut on top
TOP = CENTRE + math.sqrt(HALF_W ** 2 - LAND ** 2)
CAV_R, CAV_D, CAV_ROUND = 28.0, 11.5, 8.5
RAYS, FACET = 36, math.radians(14.0)
LENS_R, LENS_BEND = 27.0, 70.0
NECK_R, BORE_R = 7.5, 4.0
NECK_TOP = TOP + 6.0


def outline(inset):
    """The arch seen from the front, `inset` in from its edge: always the same
    number of points, each where its neighbours across the bevel want it."""
    a, base, top = HALF_W - inset, inset, TOP - inset
    foot, brow = 5.0 - 0.55 * inset, 1.2
    x = math.sqrt((a - brow) ** 2 - (top - brow - CENTRE) ** 2)
    turn = math.atan2(top - brow - CENTRE, x)
    right = [(0.0, base), *arc(a - foot, base + foot, foot, -math.pi / 2, 0, 16), *arc(0.0, CENTRE, a, 0.0, turn, 72),
             *arc(x, top - brow, brow, turn, math.pi / 2, 8)[1:]]
    return right + [(-x, z) for x, z in reversed(right[1:])]


def block():
    """The outside of the glass, rays and all."""
    edge = eased([(9.0, -HALF_D), (4.0, -HALF_D), (0.0, -HALF_D + 4.0), (0.0, HALF_D - 2.0), (2.0, HALF_D), (3.0, HALF_D)], 0.35)[1:]
    verts, faces = [], []
    for inset, y in edge:
        verts += [(x, y, z) for x, z in outline(inset)]
    n = len(outline(0.0))
    for k in range(len(edge) - 1):
        for i in range(n):
            j = (i + 1) % n
            faces.append((k * n + i, k * n + j, (k + 1) * n + j, (k + 1) * n + i))
    faces += [tuple(range(n))[::-1], tuple((len(edge) - 1) * n + i for i in range(n))]
    return made('Glass', verts, faces)


def star():
    """All that is in front of the sunburst: flat facets in pairs, every ridge
    and every valley running out from the middle, each a small prism."""
    wide = 90.0
    deep = wide * math.pi / RAYS * math.tan(FACET)
    rim = [(math.pi / 2 + math.pi * i / RAYS, deep * (i % 2)) for i in range(2 * RAYS)]
    back = HALF_D - 0.02
    verts = [(0.0, back, CENTRE), *[(wide * math.cos(a), back - d, CENTRE + wide * math.sin(a)) for a, d in rim], *[(wide * math.cos(a), -60.0, CENTRE + wide * math.sin(a)) for a, _ in rim]]
    n = len(rim)
    faces = [(0, 1 + i, 1 + (i + 1) % n) for i in range(n)] + [(1 + i, 1 + n + i, 1 + n + (i + 1) % n, 1 + (i + 1) % n) for i in range(n)]
    return made('Star', verts, faces + [tuple(1 + n + i for i in range(n))])


def lens():
    """The dome on the front, a magnifying glass over the hollow."""
    rise = LENS_BEND - math.sqrt(LENS_BEND ** 2 - LENS_R ** 2)
    most = math.asin(LENS_R / LENS_BEND)
    dome = [(LENS_BEND * math.sin(most * i / 48), -HALF_D - rise + LENS_BEND * (1 - math.cos(most * i / 48))) for i in range(49)]
    return revolve('Lens', [*dome, (LENS_R, -HALF_D + 2.0), (0.0, -HALF_D + 2.0)], segments=288, about='Y', at=(0, 0, CENTRE))


def cavity(grow=0.0):
    """The round hollow: a disc standing on edge, its rim well rounded."""
    r, d, e = CAV_R + grow, CAV_D + grow, CAV_ROUND + grow
    profile = [(0.0, -d), *arc(r - e, -d + e, e, -math.pi / 2, 0, 20), *arc(r - e, d - e, e, 0, math.pi / 2, 20), (0.0, d)]
    return revolve('Cavity', profile, segments=288, about='Y', at=(0, 0, CENTRE))


glass = block()
boolean(glass, star(), 'INTERSECT')
boolean(glass, lens(), 'UNION')
# The neck, with a small fillet down to the glass and the crimp bead at the
# top (FEA 15), turned as one profile.
boolean(glass, revolve('Neck', [(0.0, TOP - 1.0), (NECK_R + 1.2, TOP - 1.0), *arc(NECK_R + 1.2, TOP + 1.2, 1.2, -math.pi / 2, -math.pi, 6),
                                (NECK_R, NECK_TOP - 1.6), (NECK_R + 0.35, NECK_TOP - 1.2), (NECK_R + 0.35, NECK_TOP - 0.5),
                                *arc(NECK_R - 0.15, NECK_TOP - 0.5, 0.5, 0.0, math.pi / 2, 5)[1:], (0.0, NECK_TOP)]), 'UNION')
# The bore flares into the hollow as blown glass does.
crown = CENTRE + CAV_R
hollow = cavity()
boolean(hollow, revolve('Bore', [(0.0, crown - 6.0), (6.6, crown - 6.0), (6.6, crown - 1.15), *arc(BORE_R + 2.6, crown + 1.5, 2.6, -math.pi / 2, -math.pi, 10),
                                 (BORE_R, NECK_TOP + 1.0), (0.0, NECK_TOP + 1.0)], segments=128), 'UNION')
boolean(glass, hollow, 'DIFFERENCE')
finish(glass, 'Glass', 'Glass', 12)

# ---- liquid -------------------------------------------------------------
FILL = CENTRE + 21.5
OVERLAP = 0.15


def from_the_wall(x, y):
    """How far into the hollow a place on the liquid's surface is."""
    qx, qy = math.hypot(x, FILL - CENTRE) - (CAV_R - CAV_ROUND), abs(y) - (CAV_D - CAV_ROUND)
    return -(math.hypot(max(qx, 0), max(qy, 0)) + min(max(qx, qy), 0) - CAV_ROUND)


liquid = cavity(OVERLAP)
# The surface: a fine grid lifted where it meets the wall, closed into a
# block below; what of the hollow lies under it is the liquid.
nx, ny = 180, 110
wide, deep = 20.5, CAV_D + 1.0
verts = [(-wide + 2 * wide * i / nx, -deep + 2 * deep * j / ny, 0.0) for i in range(nx + 1) for j in range(ny + 1)]
verts = [(x, y, FILL + 1.1 * math.exp(-max(from_the_wall(x, y), 0.0) / 0.85)) for x, y, _ in verts]
faces = [(i * (ny + 1) + j, (i + 1) * (ny + 1) + j, (i + 1) * (ny + 1) + j + 1, i * (ny + 1) + j + 1) for i in range(nx) for j in range(ny)]
ring = ([i * (ny + 1) for i in range(nx)] + [nx * (ny + 1) + j for j in range(ny)]
        + [i * (ny + 1) + ny for i in range(nx, 0, -1)] + [j for j in range(ny, 0, -1)])
# Out and down round the hollow, wide of it.
skirt = len(verts)
for i in ring:
    x, y, z = verts[i]
    verts.append((x * 1.6, y * 1.25, FILL - 0.2))
floor = len(verts)
for i in ring:
    x, y, z = verts[i]
    verts.append((x * 1.6, y * 1.25, 5.0))
m = len(ring)
for i in range(m):
    j = (i + 1) % m
    faces += [(ring[i], ring[j], skirt + j, skirt + i), (skirt + i, skirt + j, floor + j, floor + i)]
faces.append(tuple(floor + i for i in range(m)))
boolean(liquid, made('Surface', verts, faces), 'INTERSECT')
finish(liquid, 'Liquid', 'Liquid', 30)

# ---- ring, collar, pump, actuator, dip tube -----------------------------
CAP_R, CAP_Z0, CAP_H = 15.0, TOP + 2.9, 27.0
ring_r = CAP_R + 0.5
finish(revolve('Ring', [(NECK_R + 1.3, TOP + 0.05), (ring_r - 0.3, TOP + 0.05), *arc(ring_r - 0.3, TOP + 0.35, 0.3, -math.pi / 2, 0, 5)[1:],
                        *arc(ring_r - 0.7, TOP + 1.7, 0.7, 0, math.pi / 2, 10), (NECK_R + 1.3, TOP + 2.4)], segments=256), 'Ring', 'Ring', 40)

COLLAR_R, COLLAR_Z0, COLLAR_Z1 = 9.0, TOP + 2.45, TOP + 9.0
finish(revolve('Collar', [(NECK_R + 0.4, COLLAR_Z0), (COLLAR_R - 0.4, COLLAR_Z0), *arc(COLLAR_R - 0.4, COLLAR_Z0 + 0.4, 0.4, -math.pi / 2, 0, 6)[1:],
                          *[(COLLAR_R - d, COLLAR_Z0 + z) for z, d in ((1.6, 0), (1.8, 0.18), (2.1, 0.18), (2.3, 0), (3.4, 0), (3.6, 0.18), (3.9, 0.18), (4.1, 0))],
                          *arc(COLLAR_R - 1.0, COLLAR_Z1 - 1.0, 1.0, 0, math.pi / 2, 8), (2.9, COLLAR_Z1), (2.9, COLLAR_Z1 - 0.6), (NECK_R + 0.4, COLLAR_Z1 - 0.6)]),
       'Collar', 'Collar', 40)

# The pump's housing, hung in the neck: a body, a step, and the spigot the
# dip tube goes on.
low = crown - 7.0
finish(revolve('Pump', [(0.0, low), (1.15, low), (1.15, low + 3.0), (2.1, low + 4.0), (3.55, low + 4.6), (3.55, NECK_TOP + 0.3), (6.6, NECK_TOP + 0.3),
                        (6.6, NECK_TOP + 1.0), (0.0, NECK_TOP + 1.0)], segments=96), 'Pump', 'Pump', 40)

ACT_R, ACT_Z0, ACT_Z1 = 5.5, COLLAR_Z1 + 0.8, COLLAR_Z1 + 9.8
actuator = revolve('Actuator', [(0.0, COLLAR_Z1 - 0.3), (2.6, COLLAR_Z1 - 0.3), (2.6, ACT_Z0), (ACT_R - 0.5, ACT_Z0),
                                *arc(ACT_R - 0.5, ACT_Z0 + 0.5, 0.5, -math.pi / 2, 0, 5)[1:], *arc(ACT_R - 1.2, ACT_Z1 - 1.2, 1.2, 0, math.pi / 2, 8),
                                (ACT_R * 0.6, ACT_Z1 - 0.25), (0.0, ACT_Z1 - 0.35)], segments=160)
# The orifice: a small dimple with the spray hole in it, facing front.
for radius, near, far in ((0.35, -ACT_R - 1, -ACT_R + 5.0), (1.3, -ACT_R - 1, -ACT_R + 0.25)):
    boolean(actuator, revolve('Hole', [(0.0, near), (radius, near), (radius, far), (0.0, far)], segments=64, about='Y', at=(0, 0, ACT_Z1 - 3.0)), 'DIFFERENCE')
finish(actuator, 'Actuator', 'Actuator', 40)

# The dip tube: straight down, leaning at last to the low side of the hollow.
pts = [Vector((0, 0, low + 2.5)), Vector((0, 0, low - 6)), Vector((0.5, 0.2, CENTRE)), Vector((2.6, 0.8, CENTRE - 18)), Vector((4.2, 1.2, CENTRE - 25.6))]
samples = []
for k in range(len(pts) - 1):
    p0, p1, p2, p3 = pts[max(k - 1, 0)], pts[k], pts[k + 1], pts[min(k + 2, len(pts) - 1)]
    for s in range(24):
        x = s / 24
        samples.append(0.5 * ((2 * p1) + (-p0 + p2) * x + (2 * p0 - 5 * p1 + 4 * p2 - p3) * x * x + (-p0 + 3 * p1 - 3 * p2 + p3) * x ** 3))
samples.append(pts[-1])
verts, faces, normal, side = [], [], None, 24
for n, q in enumerate(samples):
    tangent = (samples[min(n + 1, len(samples) - 1)] - samples[max(n - 1, 0)]).normalized()
    normal = tangent.orthogonal().normalized() if normal is None else (normal - tangent * normal.dot(tangent)).normalized()
    binormal = tangent.cross(normal)
    for radius in (1.5, 1.16):
        verts += [tuple(q + (normal * math.cos(2 * math.pi * i / side) + binormal * math.sin(2 * math.pi * i / side)) * radius) for i in range(side)]
for n in range(len(samples) - 1):
    a, b = 2 * side * n, 2 * side * (n + 1)
    for i in range(side):
        j = (i + 1) % side
        faces += [(a + i, a + j, b + j, b + i), (a + side + j, a + side + i, b + side + i, b + side + j)]
last = 2 * side * (len(samples) - 1)
for i in range(side):
    j = (i + 1) % side
    faces += [(i, side + i, side + j, j), (last + j, last + side + j, last + side + i, last + i)]
finish(made('Dip tube', verts, faces), 'Dip tube', 'Dip tube', 50)

# ---- cap ----------------------------------------------------------------
# Milled: 36 flutes with the round ends a ball cutter leaves, between two
# polished bands, and hollow over the actuator.
flutes, across, ball, cut = 36, 18, 1.30, 0.80
half = math.pi * CAP_R / flutes
foot, head = CAP_Z0 + 3.0, CAP_Z0 + CAP_H - 3.0
levels = sorted({*(foot + ball * (1 - math.cos(math.pi / 2 * i / 9)) for i in range(10)), *(head - ball * (1 - math.cos(math.pi / 2 * i / 9)) for i in range(10)),
                 *(foot + ball + (head - foot - 2 * ball) * i / 8 for i in range(9))})
count = flutes * across
inside = [(10.4, CAP_Z0), (CAP_R - 0.5, CAP_Z0), *arc(CAP_R - 0.5, CAP_Z0 + 0.5, 0.5, -math.pi / 2, 0, 6)[1:]]
outside = [*arc(CAP_R - 1.1, CAP_Z0 + CAP_H - 1.1, 1.1, 0, math.pi / 2, 10), (11.3, CAP_Z0 + CAP_H), (11.0, CAP_Z0 + CAP_H - 0.3), (11.0, CAP_Z0 + CAP_H - 1.2), (0.0, CAP_Z0 + CAP_H - 1.2)]
rows = [(r, z, False) for r, z in inside] + [(CAP_R, z, True) for z in levels] + [(r, z, False) for r, z in outside]
verts, faces = [], []
for r, z, fluted in rows:
    for i in range(count):
        a, s = 2 * math.pi * i / count, half * (2 * ((i % across) / across) - 1)
        away = math.hypot(s, max(foot + ball - z, z - (head - ball), 0.0))
        deep = max(0.0, math.sqrt(max(0.0, ball * ball - away * away)) - (ball - cut)) if fluted else 0.0
        verts.append(((r - deep) * math.cos(a), (r - deep) * math.sin(a), z))
for k in range(len(rows) - 1):
    for i in range(count):
        j = (i + 1) % count
        if rows[k + 1][0] == 0.0:
            faces.append((k * count + i, k * count + j, (k + 1) * count + i))
        else:
            faces.append((k * count + i, k * count + j, (k + 1) * count + j, (k + 1) * count + i))
# Up the inside and across.
base = len(verts)
for i in range(count):
    a = 2 * math.pi * i / count
    verts.append((10.4 * math.cos(a), 10.4 * math.sin(a), CAP_Z0 + CAP_H - 4.0))
for i in range(count):
    j = (i + 1) % count
    faces.append((j, i, base + i, base + j))
faces.append(tuple(base + i for i in range(count)))
finish(made('Cap', verts, faces), 'Cap', 'Cap', 32)
finish(revolve('Onyx', [(0.0, CAP_Z0 + CAP_H - 1.15), (10.95, CAP_Z0 + CAP_H - 1.15), (10.95, CAP_Z0 + CAP_H - 0.25), *arc(10.65, CAP_Z0 + CAP_H - 0.25, 0.3, 0, math.pi / 2, 5)[1:],
                        (0.0, CAP_Z0 + CAP_H + 0.05)]), 'Onyx', 'Onyx', 40)

# ---- print --------------------------------------------------------------
PLATE_W, PLATE_Z0, PLATE_Z1, PLATE_DEEP = 40.0, 5.6, 17.4, 0.7
corners = [(sx * (PLATE_W / 2 - 1.4) + 1.4 * math.cos(a), cz + 1.4 * math.sin(a))
           for sx, cz, a0 in ((1, PLATE_Z0 + 1.4, -math.pi / 2), (1, PLATE_Z1 - 1.4, 0.0), (-1, PLATE_Z1 - 1.4, math.pi / 2), (-1, PLATE_Z0 + 1.4, math.pi))
           for a in (a0 + math.pi / 2 * i / 10 for i in range(11))]
middle = ((PLATE_Z0 + PLATE_Z1) / 2)
verts, faces, n = [], [], len(corners)
for inset, y in ((0.0, -HALF_D + 0.1), (0.0, -HALF_D - PLATE_DEEP + 0.25), (0.07, -HALF_D - PLATE_DEEP + 0.07), (0.25, -HALF_D - PLATE_DEEP)):
    verts += [(x * (1 - inset / (PLATE_W / 2)), y, middle + (z - middle) * (1 - inset / (PLATE_Z1 - middle))) for x, z in corners]
for k in range(3):
    faces += [(k * n + i, k * n + (i + 1) % n, (k + 1) * n + (i + 1) % n, (k + 1) * n + i) for i in range(n)]
finish(made('Plate', verts, faces + [tuple(range(n))[::-1], tuple(3 * n + i for i in range(n))]), 'Plate', 'Plate', 30)

FRONT = -HALF_D - PLATE_DEEP - 0.005


def text(body, size, x, z, spacing=1.0):
    """Lettering in Blender's own font (Inter, under the Open Font License),
    so that what ships with Tequila is free to ship."""
    curve = bpy.data.curves.new('Text', 'FONT')
    curve.body, curve.size, curve.align_x, curve.space_character, curve.extrude = body, size, 'CENTER', spacing, 0.015
    ob = new_object('Text', curve)
    ob.rotation_euler = (math.radians(90), 0, 0)
    ob.location = (x, FRONT - 0.015, z)
    bpy.context.view_layer.update()
    mesh = bpy.data.meshes.new_from_object(ob.evaluated_get(bpy.context.evaluated_depsgraph_get()))
    mesh.transform(ob.matrix_world)
    bpy.data.objects.remove(ob)
    return mesh


def stroke(bm, path, width, closed=False):
    """A line of even width through `path`, cut square at its ends."""
    n = len(path)
    left, right = [], []
    for i, p in enumerate(path):
        before = path[i - 1] if i or closed else None
        after = path[(i + 1) % n] if i < n - 1 or closed else None
        u = (Vector(p) - Vector(before)).normalized() if before else None
        v = (Vector(after) - Vector(p)).normalized() if after else None
        u, v = u or v, v or u
        across = Vector((-(u.y + v.y), u.x + v.x)).normalized()
        across *= width / 2 / across.dot(Vector((-u.y, u.x)))
        left.append(Vector(p) + across)
        right.append(Vector(p) - across)
    rings = [[bm.verts.new((q.x, y, q.y)) for q in side] for y in (FRONT, FRONT - 0.03) for side in (left, right)]
    for i in range(n if closed else n - 1):
        j = (i + 1) % n
        for a, b in ((0, 1), (1, 3), (3, 2), (2, 0)):
            bm.faces.new((rings[a][i], rings[a][j], rings[b][j], rings[b][i]))
    if not closed:
        for i in (0, n - 1):
            bm.faces.new((rings[0][i], rings[1][i], rings[3][i], rings[2][i]))


bm = bmesh.new()
# The name, drawn: a round O like the sun above it, R, an E of three bars and N.
tall, line, z = 4.4, 0.66, 11.1
mid = z + tall / 2
stroke(bm, [(-12.0 + tall / 2 * math.cos(a), mid + tall / 2 * math.sin(a)) for a in (2 * math.pi * i / 72 for i in range(72))], line, closed=True)
bowl = tall * 0.285
stroke(bm, [(-5.4, z - line / 2), (-5.4, z + tall), (-3.7, z + tall), *[(-3.7 + bowl * math.cos(a), z + tall - bowl + bowl * math.sin(a)) for a in (math.pi / 2 - math.pi * i / 24 for i in range(1, 25))],
            (-5.4 + line / 2, z + tall - 2 * bowl)], line)
stroke(bm, [(-4.1, z + tall - 2 * bowl), (-2.1, z - line / 2)], line)
for h in (0.0, 0.5, 1.0):
    stroke(bm, [(2.2, z + tall * h), (5.4, z + tall * h)], line)
stroke(bm, [(9.8, z - line / 2), (9.8, z + tall + line / 2)], line)
stroke(bm, [(9.8, z + tall), (13.5, z)], line)
stroke(bm, [(13.5, z - line / 2), (13.5, z + tall + line / 2)], line)
mesh = text('AMBRE NUIT', 2.2, 0.0, 7.5, 1.7)
bm.from_mesh(mesh)
bpy.data.meshes.remove(mesh)
bmesh.ops.remove_doubles(bm, verts=bm.verts, dist=1e-4)
bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
mesh = bpy.data.meshes.new('Print')
bm.to_mesh(mesh)
bm.free()
finish(new_object('Print', mesh), 'Print', 'Print', 20)

if EXPLODED:
    lift = {'Cap': 46.0, 'Onyx': 54.0, 'Actuator': 26.0, 'Collar': 17.0, 'Ring': 9.0, 'Pump': 5.0, 'Dip tube': 5.0}
    for ob in scene.collection.objects:
        if ob.name in lift:
            ob.data.transform(Matrix.Translation((0, 0, lift[ob.name])))


def volume(ob):
    bm = bmesh.new()
    bm.from_mesh(ob.data)
    v, loose = bm.calc_volume(), sum(1 for e in bm.edges if not e.is_manifold)
    bm.free()
    return v / 1000, loose


for ob in list(scene.collection.objects):
    v, loose = volume(ob)
    print(f'{ob.name}: {len(ob.data.polygons)} faces, {v:.1f} ml, {loose} open edges')
    ob.data.transform(Matrix.Scale(0.001, 4))
print(f'fill line {FILL:.1f} mm, the cut on top at {TOP:.1f}, {CAP_Z0 + CAP_H:.0f} mm tall in all')
bpy.ops.export_scene.gltf(filepath=OUT, export_format='GLB', export_yup=True, export_normals=True,
                          export_materials='EXPORT')
print('wrote', OUT)
