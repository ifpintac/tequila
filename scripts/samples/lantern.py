"""ORVEL, a cordless scent lantern, built as a product is, for Tequila: one
believable thing with something in it for every part of a renderer to get
right.

    blender -b --factory-startup --python lantern.py -- OUT.glb

Built in millimetres, exported in metres, standing on z = 0 (glTF's y); the
front is -Y. 92 mm across the base and 238 mm to the top of its handle, the
size of a small table lantern.

- Base: a rubber foot, a spun aluminium body with a woven band let into it
  and a polished badge on that, a USB-C port at the back. A knurled ring
  turns to dim the light, against a scale printed on the ring below.
- Reservoir: amber glass 4.5 mm thick with a heavy bottom, open down its
  middle for the light, 135 ml of oil in it with the meniscus oil has, two
  cotton wicks, the name printed on the front in white. The oil is 0.15 mm
  into the glass all round, so Tequila puts the boundary between the two on
  the glass's wall.
- Light: six warm lamps up a frosted glass tube.
- Lens: a square block of crystal, 20 mm thick round its bore, its corners
  and edges cut to prisms.
- Between glass and metal, seals of clear silicone.
- Cap: a polished chimney on posts, and a stopper cut from crystal.
- Handle: polished steel turning on two shoulder screws, its grip of leather
  folded round and sewn, the cut edge painted.

Every lathed part has the normals of the curve it was turned from, not of its
facets, so glass bends light as its true shape would.
"""
import math
import sys

import bmesh
import bpy
import numpy as np
from mathutils import Matrix, Vector

OUT = sys.argv[sys.argv.index('--') + 1]
TAU = 2 * math.pi

bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.context.scene

PALETTE = {
    'Rubber': (0.03,) * 3, 'Plate': (0.05,) * 3, 'Aluminium': (0.75,) * 3, 'Deck': (0.75,) * 3, 'Knurled': (0.6,) * 3,
    'Fabric': (0.35, 0.33, 0.30), 'Badge': (0.8,) * 3, 'Silicone': (0.9,) * 3, 'Amber glass': (0.7, 0.35, 0.08),
    'Oil': (0.9, 0.7, 0.3), 'Wick': (0.85, 0.82, 0.74), 'Crystal': (0.95,) * 3, 'Frosted glass': (0.9,) * 3,
    'Light': (1.0, 0.8, 0.5), 'Polished': (0.8,) * 3, 'Steel': (0.7,) * 3, 'Washer': (0.04,) * 3,
    'Leather': (0.45, 0.2, 0.08), 'Edge paint': (0.12, 0.05, 0.03), 'Thread': (0.85, 0.75, 0.55),
    'Print white': (0.9,) * 3, 'Print dark': (0.05,) * 3, 'Indicator': (0.6, 1.0, 0.7), 'Port metal': (0.6,) * 3,
    'Port plastic': (0.03,) * 3, 'Contacts': (0.9, 0.7, 0.3),
}
MATS = {}
for _name, _c in PALETTE.items():
    MATS[_name] = bpy.data.materials.new(_name)
    MATS[_name].diffuse_color = (*_c, 1.0)


# ---- building parts ---------------------------------------------------------------
class Part:
    """Points and faces, added a grid at a time, with normals if they are known."""

    def __init__(self):
        self.points, self.normals, self.faces, self.count = [], [], [], 0

    def add(self, pts, normals=None):
        pts = np.asarray(pts, dtype=float)
        flat = pts.reshape(-1, 3)
        ids = np.arange(self.count, self.count + len(flat)).reshape(pts.shape[:-1])
        self.points.append(flat)
        self.normals.append(None if normals is None else np.asarray(normals, dtype=float).reshape(-1, 3))
        self.count += len(flat)
        return ids

    def strip(self, a, b, closed=True):
        n = len(a)
        for i in range(n if closed else n - 1):
            j = (i + 1) % n
            self.faces.append((int(a[i]), int(a[j]), int(b[j]), int(b[i])))

    def grid(self, ids, closed_u=True, closed_v=False):
        for a, b in zip(ids, ids[1:]):
            self.strip(a, b, closed_u)
        if closed_v:
            self.strip(ids[-1], ids[0], closed_u)

    def cap(self, loop):
        self.faces.append(tuple(int(i) for i in loop))

    def loft(self, rows, start=False, end=False):
        ids = self.add(np.asarray(rows))
        self.grid(ids)
        if start:
            self.cap(ids[0])
        if end:
            self.cap(ids[-1])
        return ids

    def move(self, matrix):
        """Every point and normal so far, turned and moved."""
        m = np.asarray(matrix, dtype=float)
        self.points = [p @ m[:3, :3].T + m[:3, 3] for p in self.points]
        self.normals = [n if n is None else n @ m[:3, :3].T for n in self.normals]
        return self


PARTS = []


def emit(name, group, part, mat, sharp=32, frame=None, cut=None):
    """Finish a part. One whose normals are all known keeps them; another has
    its faces' own, weighed by their size and parted at edges sharper than
    `sharp`. `frame` is the axes it is to have of its own - a brushed part's X
    runs along the brushing. `cut` is a mesh to take out of it."""
    pts = np.concatenate(part.points)
    known = all(n is not None for n in part.normals) and cut is None
    faces = part.faces
    if known:
        normals = np.concatenate(part.normals)
        normals = normals / np.maximum(np.linalg.norm(normals, axis=1, keepdims=True), 1e-12)
        out = []
        for f in faces:
            a, b, c = pts[f[0]], pts[f[1]], pts[f[2]]
            n = np.cross(b - a, c - a)
            if len(f) == 4:
                n = np.cross(c - a, pts[f[3]] - b)
            out.append(f if np.dot(n, normals[list(f)].sum(0)) >= 0 else f[::-1])
        faces = out
    mesh = bpy.data.meshes.new(name)
    mesh.from_pydata([tuple(p) for p in pts], [], faces)
    mesh.materials.append(MATS[mat])
    if not known:
        bm = bmesh.new()
        bm.from_mesh(mesh)
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
        bm.to_mesh(mesh)
        bm.free()
        mesh = weighed(mesh, sharp, cut)
        mesh.materials.clear()
        mesh.materials.append(MATS[mat])
    else:
        for p in mesh.polygons:
            p.use_smooth = True
        mesh.normals_split_custom_set_from_vertices([tuple(n) for n in normals])
    mesh.name = name
    PARTS.append((name, group, mesh, frame))


def weighed(mesh, sharp, cut=None):
    """`mesh` less `cut`, with normals that leave a flat face flat."""
    ob = bpy.data.objects.new('work', mesh)
    scene.collection.objects.link(ob)
    if cut is not None:
        tool = bpy.data.objects.new('tool', cut)
        scene.collection.objects.link(tool)
        mod = ob.modifiers.new('cut', 'BOOLEAN')
        mod.operation, mod.object, mod.solver = 'DIFFERENCE', tool, 'EXACT'
        mesh = bpy.data.meshes.new_from_object(ob.evaluated_get(bpy.context.evaluated_depsgraph_get()))
        bpy.data.objects.remove(tool)
        ob.modifiers.clear()
        ob.data = mesh
    for p in mesh.polygons:
        p.use_smooth = True
    mesh.set_sharp_from_angle(angle=math.radians(sharp))
    mod = ob.modifiers.new('weigh', 'WEIGHTED_NORMAL')
    mod.keep_sharp, mod.weight = True, 60
    done = bpy.data.meshes.new_from_object(ob.evaluated_get(bpy.context.evaluated_depsgraph_get()))
    bpy.data.objects.remove(ob)
    return done


# ---- turning ------------------------------------------------------------------------
def outline(pts, step=9.0):
    """The points and outward normals of a profile given by its corners,
    (r, z) or (r, z, radius), going round it with the inside on the left.
    From axis to axis it is a solid's half; anything else is closed."""
    pts = [tuple(p) + (0.0,) * (3 - len(p)) for p in pts]
    solid = pts[0][0] == 0 and pts[-1][0] == 0
    P, N = [], []
    n = len(pts)

    def out(d):
        return np.array([d[1], -d[0]])

    for i, (r, z, radius) in enumerate(pts):
        here = np.array([r, z])
        if solid and i in (0, n - 1):
            P.append(here)
            N.append(np.array([0.0, -1.0 if i == 0 else 1.0]))
            continue
        a, b = np.array(pts[i - 1][:2]), np.array(pts[(i + 1) % n][:2])
        d1, d2 = here - a, b - here
        l1, l2 = np.linalg.norm(d1), np.linalg.norm(d2)
        d1, d2 = d1 / l1, d2 / l2
        turn = math.atan2(d1[0] * d2[1] - d1[1] * d2[0], float(np.dot(d1, d2)))
        if radius <= 0 or abs(turn) < 1e-4:
            t = d1 + d2
            P.append(here)
            N.append(out(t / np.linalg.norm(t)))
            continue
        back = min(radius * math.tan(abs(turn) / 2), 0.499 * l1, 0.499 * l2)
        radius = back / math.tan(abs(turn) / 2)
        start = here - d1 * back
        centre = start + np.array([-d1[1], d1[0]]) * radius * math.copysign(1, turn)
        steps = max(3, math.ceil(abs(math.degrees(turn)) / step))
        for k in range(steps + 1):
            a = turn * k / steps
            c, s = math.cos(a), math.sin(a)
            arm = start - centre
            P.append(centre + np.array([c * arm[0] - s * arm[1], s * arm[0] + c * arm[1]]))
            N.append(out(np.array([c * d1[0] - s * d1[1], s * d1[0] + c * d1[1]])))
    return np.array(P), np.array(N), solid


def lathe(part, pts, n=256, step=9.0, corner=None, edge=0.3):
    """Turn a profile about Z; or, given `corner`, carry it round a square
    whose sides are that far out and whose corners are cut off `corner(r)`
    further out, every edge rounded by `edge`."""
    P, N, solid = outline(pts, step)
    if corner:
        def loop(reach):
            half = math.sqrt(2) * (reach + corner(reach)) - reach
            q = [(reach, -half), (reach, half), (half, reach), (-half, reach), (-reach, half), (-reach, -half), (-half, -reach), (half, -reach)]
            xy, normal, _ = outline([(x, y, edge) for x, y in q], 8)
            return xy[:, 0], xy[:, 1], normal[:, 0], normal[:, 1]
        n = len(loop(P[0][0])[0])
    else:
        a = np.arange(n) / n * TAU
        c, s = np.cos(a), np.sin(a)
    rows, poles = [], []
    for (r, z), (nr, nz) in zip(P, N):
        if r < 1e-9:
            poles.append(part.add([[(0.0, 0.0, z)]], [[(0.0, 0.0, nz)]])[0][0])
            rows.append(None)
        elif corner:
            x, y, nx, ny = loop(r)
            rows.append(part.add(np.stack([x, y, np.full(n, z)], -1), np.stack([nr * nx, nr * ny, np.full(n, nz)], -1)))
        else:
            rows.append(part.add(np.stack([r * c, r * s, np.full(n, z)], -1), np.stack([nr * c, nr * s, np.full(n, nz)], -1)))
    pairs = list(zip(rows, rows[1:])) + ([] if solid else [(rows[-1], rows[0])])
    for low, high in pairs:
        if low is None or high is None:
            ring, pole = (high, poles[0]) if low is None else (low, poles[-1])
            for i in range(n):
                part.faces.append((int(ring[i]), int(ring[(i + 1) % n]), int(pole)))
        else:
            part.strip(low, high)
    return part


def turned(name, group, mat, pts, n=256, step=9.0, matrix=None, corner=None, edge=0.3):
    part = lathe(Part(), pts, n, step, corner, edge)
    if matrix is not None:
        part.move(matrix)
    emit(name, group, part, mat)


def ring(inner, outer, low, high, *radii):
    """The corners of a plain ring: radii at the foot outside, the top
    outside, the top inside and the foot inside."""
    a, b, c, d = (radii * 4)[:4] if len(radii) in (1, 2) else radii
    return [(outer, low, a), (outer, high, b), (inner, high, c), (inner, low, d)]


def about_x(x, z, side=1):
    """What is turned about Z laid along X, its foot at `x`, pointing out."""
    return Matrix.Translation((side * x, 0, z)) @ Matrix.Rotation(side * math.pi / 2, 4, 'Y')


# ---- laying flat things on a round one -------------------------------------------------
def wrap(xyz, radius, about=0.0):
    """(across, up, out) to a cylinder's side, facing the front; `about` turns
    it round to the right, in degrees."""
    xyz = np.asarray(xyz, dtype=float)
    a = xyz[..., 0] / radius + math.radians(about)
    r = radius + xyz[..., 2]
    return np.stack([r * np.sin(a), -r * np.cos(a), xyz[..., 1]], -1)


def lettering(body, size, spacing=1.0):
    """Text as a flat mesh in the XY plane, middled, in Blender's own font
    (Inter, under the Open Font License), cut across every 0.7 mm so that it
    can be laid on a curve: (points, faces)."""
    curve = bpy.data.curves.new('text', 'FONT')
    curve.body, curve.size, curve.space_character = body, size, spacing
    curve.align_x, curve.align_y, curve.resolution_u = 'CENTER', 'CENTER', 6
    ob = bpy.data.objects.new('text', curve)
    scene.collection.objects.link(ob)
    bpy.context.view_layer.update()
    mesh = bpy.data.meshes.new_from_object(ob.evaluated_get(bpy.context.evaluated_depsgraph_get()))
    bpy.data.objects.remove(ob)
    bm = bmesh.new()
    bm.from_mesh(mesh)
    bmesh.ops.remove_doubles(bm, verts=bm.verts, dist=1e-4)
    xs = [v.co.x for v in bm.verts]
    for x in np.arange(math.floor(min(xs)), max(xs), 0.7):
        bmesh.ops.bisect_plane(bm, geom=[*bm.verts, *bm.edges, *bm.faces], dist=1e-5, plane_co=(x, 0, 0), plane_no=(1, 0, 0))
    bmesh.ops.triangulate(bm, faces=bm.faces)
    bm.verts.ensure_lookup_table()
    pts = np.array([v.co for v in bm.verts])
    faces = [tuple(v.index for v in f.verts) for f in bm.faces]
    bm.free()
    return pts, faces


def printed(name, group, mat, pieces, place, thick=0.03):
    """Ink `thick` deep: each piece (text, size, spacing, up), put where
    `place` says (across, up, out) goes, with the walls the ink has."""
    part = Part()
    for body, size, spacing, up in pieces:
        pts, faces = lettering(body, size, spacing)
        layers = [part.add(place(np.column_stack([pts[:, 0], pts[:, 1] + up, np.full(len(pts), h)]))) for h in (-0.02, thick)]
        count = {}
        for f in faces:
            for a, b in zip(f, f[1:] + f[:1]):
                count[(a, b)] = count.get((a, b), 0) + 1
            part.faces.append(tuple(int(layers[1][i]) for i in f))
            part.faces.append(tuple(int(layers[0][i]) for i in f[::-1]))
        for (a, b) in count:
            if (b, a) not in count:
                part.faces.append(tuple(int(i) for i in (layers[0][a], layers[0][b], layers[1][b], layers[1][a])))
    emit(name, group, part, mat, 40)


def rounded(w, h, r, count=12, along=1):
    """A rectangle `w` by `h` with round corners, from the right, turning
    left; its long sides in `along` steps, to be bent."""
    q = np.linspace(0, math.pi / 2, count)
    pts = []
    for k, (cx, cy) in enumerate(((w / 2 - r, h / 2 - r), (-w / 2 + r, h / 2 - r), (-w / 2 + r, -h / 2 + r), (w / 2 - r, -h / 2 + r))):
        a = q + k * math.pi / 2
        pts.append(np.stack([cx + r * np.cos(a), cy + r * np.sin(a)], -1))
        if along > 1 and k in (0, 2):
            x = np.linspace(w / 2 - r, r - w / 2, along + 1)[1:-1]
            pts.append(np.stack([x, np.full(len(x), h / 2)], -1) * (1 if k == 0 else -1))
    return np.vstack(pts)


def dome(radius, height, n=24, rings=6):
    """A low round head, flat below."""
    return [(0, -0.4), (radius, -0.4, 0.05)] + [(radius * math.cos(a), height * math.sin(a)) for a in np.linspace(0.05, math.pi / 2, rings)[:-1]] + [(0, height)]


# ---- the base --------------------------------------------------------------------------------
R = 46.0
turned('Foot', 'Base', 'Rubber', ring(31.0, 39.5, 0.0, 3.6, 1.3, 0.4, 0.4, 1.3))
turned('Underside', 'Base', 'Plate', [(0, 1.7), (30.6, 1.7, 0.3), (30.6, 2.3, 0.2), (40.0, 2.3, 0.2), (40.0, 1.9, 0.3), (42.4, 1.9, 0.4), (42.4, 6.0), (0, 6.0)])
for k in range(4):
    a = math.radians(45 + 90 * k)
    turned(f'Case screw {k + 1}', 'Base', 'Steel', [(0, 0.55), (1.0, 0.55, 0.1), (1.15, 1.35, 0.1), (2.2, 1.35, 0.35), (2.2, 2.4), (0, 2.4)], n=48,
           matrix=Matrix.Translation((25.5 * math.cos(a), 25.5 * math.sin(a), 0.75)))
printed('Rating label', 'Base', 'Print white',
        [('ORVEL', 5.0, 1.5, 9.0), ('SCENT LANTERN  SL-01', 1.9, 1.35, 3.6), ('5 V   2 A   USB-C', 1.7, 1.25, -0.4), ('Do not fill above the line. Oil only.', 1.45, 1.1, -4.0),
         ('Designed for Tequila', 1.45, 1.1, -7.2)],
        lambda p: np.stack([-p[..., 0], p[..., 1], 1.7 - p[..., 2]], -1))

# The body below the band, with the port cut into its back.
PORT_Z = 7.0
cutter = Part()
mouth = rounded(9.5, 3.8, 1.89)
cutter.loft([np.column_stack([-mouth[:, 0], np.full(len(mouth), y), mouth[:, 1] + PORT_Z]) for y in (38.0, 50.0)], True, True)
tool = bpy.data.meshes.new('port')
tool.from_pydata([tuple(p) for p in np.concatenate(cutter.points)], [], cutter.faces)
_bm = bmesh.new()
_bm.from_mesh(tool)
bmesh.ops.recalc_face_normals(_bm, faces=_bm.faces)
_bm.to_mesh(tool)
_bm.free()
emit('Body ring', 'Base', lathe(Part(), [(42.6, 2.0, 0.3), (R, 2.0, 3.4), (R, 11.6, 0.45), (42.0, 11.6, 0.3), (42.0, 4.0)], 240, 9), 'Aluminium', 28, cut=tool)

# The port: a steel shell with a lip, a tongue in it and its contacts.
back = lambda p: np.stack([-p[..., 0], 45.95 + p[..., 2], p[..., 1] + PORT_Z], -1)  # noqa: E731
shell = Part()
rows = []
for w, h, r, out in ((9.5, 3.8, 1.89, -0.9), (9.5, 3.8, 1.89, -0.35), (9.35, 3.65, 1.8, -0.2), (9.05, 3.35, 1.66, -0.2), (8.95, 3.25, 1.61, -0.35), (8.95, 3.25, 1.61, -6.2)):
    edge = rounded(w, h, r)
    rows.append(back(np.column_stack([edge, np.full(len(edge), out)])))
shell.loft(rows)
emit('USB-C shell', 'Base', shell, 'Port metal', 40)
block = Part()
edge = rounded(9.6, 3.9, 1.9)
block.loft([back(np.column_stack([edge, np.full(len(edge), out)])) for out in (-8.0, -6.0)], True, True)
edge = rounded(6.7, 0.72, 0.2, 5)
block.loft([back(np.column_stack([edge * k, np.full(len(edge), out)])) for k, out in ((1, -6.2), (1, -1.35), (0.97, -1.15))], True, True)
emit('USB-C tongue', 'Base', block, 'Port plastic', 40)
pins = Part()
for face in (-1, 1):
    for i in range(12):
        box = rounded(0.26, 3.6, 0.05, 3)
        place = lambda p, x=(i - 5.5) * 0.5, f=face: back(np.stack([p[..., 0] + x, f * (0.36 + p[..., 2]), p[..., 1] - 3.3], -1))  # noqa: E731
        pins.loft([place(np.column_stack([box, np.full(len(box), h)])) for h in (-0.05, 0.02)], True, True)
emit('USB-C contacts', 'Base', pins, 'Contacts', 40)

# The woven band, a little full, tucked in at both edges.
band = [(43.2, 11.2), (44.6, 11.35)]
for z in np.linspace(0, 1, 25):
    band.append((45.05 + 0.42 * math.sin(math.pi * z) ** 0.35, 11.75 + z * 24.1))
band += [(44.6, 36.25), (43.2, 36.4)]
turned('Woven band', 'Base', 'Fabric', band, 360)

turned('Scale ring', 'Base', 'Aluminium', [(R, 36.0, 0.45), (R, 41.2, 0.7), (43.4, 41.2, 0.3), (43.4, 36.0, 0.3)], 240, 9)
turned('Shadow gap', 'Base', 'Plate', [(43.6, 40.5), (44.9, 40.5), (44.9, 42.4), (43.6, 42.4)], 160)
dots = Part()
for i in range(13):
    about, r = -48 + i * 8.0, 0.32 + 0.045 * i
    edge = np.stack([np.cos(np.arange(28) / 28 * TAU), np.sin(np.arange(28) / 28 * TAU)], -1) * r
    dots.loft([wrap(np.column_stack([edge[:, 0], edge[:, 1] + 38.55, np.full(28, h)]), R, about) for h in (-0.05, 0.03)], True, True)
emit('Scale', 'Base', dots, 'Print dark', 40)
turned('Indicator lamp', 'Base', 'Indicator', dome(0.85, 0.28), 32, matrix=Matrix.Rotation(math.radians(58), 4, 'Z') @ Matrix.Translation((0, -R, 38.55)) @ Matrix.Rotation(math.pi / 2, 4, 'X'))

# The dimmer: a diamond knurl whose ridges and valleys all run along edges of
# the mesh, four steps to a diamond.
part = Part()
low, high, pitch = 42.6, 50.4, 1.5
around = round(TAU * R / pitch)
n = around * 4
up = round((high - low) / (pitch / 4))
i, j = np.meshgrid(np.arange(n), np.arange(up + 1))
tri = lambda x: 1 - np.abs(np.mod(x, 4) - 2) / 2  # noqa: E731
height = np.minimum(tri(i + j), tri(i - j)) * 0.62
angle = i / n * TAU - TAU / 4
r = R - 0.42 + height
ids = part.add(np.stack([r * np.cos(angle), r * np.sin(angle), low + (high - low) * j / up], -1))
for b in range(up):
    for a in range(n):
        c = (a + 1) % n
        p, q, s, t = (int(v) for v in (ids[b][a], ids[b][c], ids[b + 1][c], ids[b + 1][a]))
        part.faces += [(p, q, s), (p, s, t)] if (a + b) % 2 == 0 else [(p, q, t), (q, s, t)]
emit('Dimmer knurl', 'Base', part, 'Knurled', 12)
turned('Dimmer ring', 'Base', 'Knurled', [(44.0, 41.7, 0.3), (45.9, 41.7, 0.35), (45.9, 42.9, 0.25), (45.2, 42.9), (45.2, 50.1), (45.9, 50.1, 0.25), (45.9, 51.4, 0.5), (44.0, 51.4, 0.3)], 240)
mark = Part()
edge = rounded(1.0, 8.0, 0.35, 6)
mark.loft([wrap(np.column_stack([edge[:, 0], edge[:, 1] + 46.5, np.full(len(edge), h)]), R) for h in (-0.8, 0.22)], True, True)
emit('Dimmer mark', 'Base', mark, 'Print white', 40)

# The badge, bent to the band and held by two pins.
part = Part()
rows = []
for inset, h in ((0, -0.5), (0, 0.55), (0.06, 0.72), (0.2, 0.8)):
    edge = rounded(25.0 - 2 * inset, 8.0 - 2 * inset, 1.4 - inset, 8, 28)
    rows.append(wrap(np.column_stack([edge[:, 0], edge[:, 1] + 23.8, np.full(len(edge), h)]), 45.45))
edge = rounded(24.6, 7.6, 1.2, 8, 28)
for k in (0.985, 0.8, 0.6, 0.4, 0.2, 0.01):
    rows.append(wrap(np.column_stack([edge[:, 0] * k, edge[:, 1] * k + 23.8, np.full(len(edge), 0.8)]), 45.45))
part.loft(rows, False, True)
emit('Badge', 'Base', part, 'Badge', 30)
printed('Badge name', 'Base', 'Print dark', [('ORVEL', 3.6, 1.75, 23.75)], lambda p: wrap(p, 46.25), 0.02)
for side in (-1, 1):
    turned(f'Badge pin {"L" if side < 0 else "R"}', 'Base', 'Steel', dome(0.62, 0.22), 28,
           matrix=Matrix.Rotation(side * 10.6 / 46.25, 4, 'Z') @ Matrix.Translation((0, -46.25, 23.8)) @ Matrix.Rotation(math.pi / 2, 4, 'X'))

turned('Deck', 'Base', 'Deck', [(12.4, 48.5), (45.2, 48.5), (45.2, 51.9, 0.5), (41.4, 52.5, 0.6), (40.6, 51.9, 0.3), (12.4, 51.9, 0.3)], 240, 9)

# ---- the reservoir -------------------------------------------------------------------------------
turned('Foot seal', 'Reservoir', 'Silicone', ring(33.0, 38.2, 51.8, 54.4, 0.6, 0.9, 0.5, 0.4), 160)
GR = 43.0                                  # the glass outside
IN = GR - 4.5                              # and inside
glass = [(11.6, 54.2, 0.8), (34.5, 54.2, 1.2), (36.5, 55.0, 2.0), (GR, 61.5, 11.0), (GR, 99.8, 2.2), (41.0, 102.4, 0.8), (41.0, 106.0, 0.5),
         (IN, 106.0, 0.5), (IN, 62.6, 7.0), (14.2, 62.6, 2.5), (14.2, 106.0, 0.4), (11.6, 106.0, 0.4)]
turned('Reservoir', 'Reservoir', 'Amber glass', glass, 256, 8)
# The oil: 0.15 into the glass, drawn up a little where it meets it.
D, LEVEL = 0.15, 97.0
top = [(r, LEVEL + 1.0 * (math.exp(-(IN - r) / 0.85) + 0.9 * math.exp(-(r - 14.2) / 0.85))) for r in np.concatenate([IN + D - np.linspace(0, 1, 16) ** 2 * 6, np.linspace(IN - 7.5, 21.8, 8), 14.2 - D + np.linspace(1, 0, 16) ** 2 * 6])]
turned('Oil', 'Reservoir', 'Oil', [(14.2 - D, 62.6 - D, 2.5), (IN + D, 62.6 - D, 7.0)] + top, 256, 9)
for k, about in enumerate((62, 118)):
    # A plied cotton cord: three strands wound round one another.
    a = math.radians(about)
    cx, cy = 26.0 * math.cos(a), 26.0 * math.sin(a)
    part = Part()
    zs = np.linspace(66.0, 107.0, 150)
    for strand in range(3):
        rows = []
        for z in zs:
            turn = z * 0.62 + strand * TAU / 3
            c = np.array([cx + 0.95 * math.cos(turn) + 0.5 * math.sin(z / 9 + k), cy + 0.95 * math.sin(turn), z])
            q = np.arange(12) / 12 * TAU
            rows.append(np.stack([c[0] + 0.98 * np.cos(q), c[1] + 0.98 * np.sin(q), np.full(12, z)], -1))
        part.loft(rows, True, True)
    emit(f'Wick {k + 1}', 'Reservoir', part, 'Wick', 60)
printed('Reservoir print', 'Reservoir', 'Print white',
        [('ORVEL', 6.4, 1.7, 80.0), ('SCENT LANTERN', 2.0, 1.7, 73.9), ('135 ml   4.6 fl. oz.', 1.6, 1.35, 70.2)], lambda p: wrap(p, GR), 0.03)
line = Part()
for x0, x1, z in ((23.0, 27.5, 97.0), (24.5, 27.5, 87.5), (24.5, 27.5, 78.0), (23.0, 27.5, 68.5)):
    xs = np.linspace(x0, x1, 9)
    rect = np.vstack([np.column_stack([xs, np.full(9, z - 0.14)]), np.column_stack([xs[::-1], np.full(9, z + 0.14)])])
    line.loft([wrap(np.column_stack([rect, np.full(18, h)]), GR) for h in (-0.02, 0.03)], False, False)
    ids = line.add(wrap(np.column_stack([rect, np.full(18, 0.03)]), GR))
    for m in range(8):
        line.faces.append(tuple(int(ids[v]) for v in (m, m + 1, 16 - m, 17 - m)))
emit('Fill lines', 'Reservoir', line, 'Print white', 40)

# ---- the collar -------------------------------------------------------------------------------------
turned('Collar seal', 'Collar', 'Silicone', ring(41.3, 43.7, 102.0, 104.2, 0.7, 0.4, 0.2, 0.2), 160)
turned('Collar', 'Collar', 'Polished', [(41.4, 103.8, 0.3), (45.0, 103.8, 0.8), (45.0, 110.6, 1.6), (39.6, 111.4, 0.4), (12.6, 111.4, 0.4), (12.6, 106.4, 0.3), (41.4, 106.4)], 240, 9)
turned('Lens seal', 'Collar', 'Silicone', ring(16.0, 27.5, 111.2, 113.6, 0.5, 0.6, 0.4, 0.3), 160)

# ---- the light ----------------------------------------------------------------------------------------
turned('Frosted tube', 'Light', 'Frosted glass', ring(7.8, 10.0, 52.5, 167.0, 0.5, 0.5, 0.4, 0.4), 192)
turned('Lamp stem', 'Light', 'Plate', [(0, 50.0), (1.8, 50.0), (1.8, 164.0, 0.6), (0, 164.0)], 64)
for k in range(6):
    z = 59.0 + k * 17.2
    turned(f'Lamp {k + 1}', 'Light', 'Light', ring(1.7, 3.3, z, z + 13.0, 0.8, 0.8, 0.1, 0.1), 96)

# ---- the lens ---------------------------------------------------------------------------------------------
# A square block with its corners cut off, bevelled above and below, and a
# square bore. Light goes straight in by one side and out by the other, so the
# block's shadow has windows in it; the cut corners and bevels are prisms.
FLAT = 33.0
turned('Lens', 'Lens', 'Crystal',
       [(FLAT - 4.0, 113.4, 0.3), (FLAT, 118.6, 0.3), (FLAT, 161.0, 0.3), (FLAT - 7.0, 168.6, 0.3), (12.6, 168.6, 0.4), (12.6, 113.4, 0.4)],
       step=12, corner=lambda r: 6.0 if r > 20 else 2.4, edge=0.35)

# ---- the cap ----------------------------------------------------------------------------------------------------
turned('Cap seal', 'Cap', 'Silicone', ring(16.0, 24.5, 168.4, 170.4, 0.4, 0.6, 0.3, 0.3), 160)
turned('Cap plate', 'Cap', 'Polished', [(12.5, 170.2, 0.4), (38.4, 170.2, 0.9), (38.4, 172.9, 0.9), (12.5, 172.9, 0.4)], 240, 9)
for k in range(12):
    a = k / 12 * TAU + TAU / 24
    turned(f'Cap post {k + 1:02}', 'Cap', 'Steel', [(1.35, 172.5), (1.35, 177.0), (0.9, 177.0), (0.9, 172.5)], 24, matrix=Matrix.Translation((32.0 * math.cos(a), 32.0 * math.sin(a), 0)))
chimney = [(28.0, 176.6, 0.3), (37.2, 176.6, 0.7), (37.2, 178.4, 1.2)]
for q in np.linspace(0, 1, 11)[1:]:
    chimney.append((35.8 - 22.6 * q, 179.5 + 4.8 * math.sin(q * math.pi / 2) ** 1.3))
turned('Chimney', 'Cap', 'Polished', chimney + [(12.6, 184.4, 0.5), (12.6, 188.0, 0.6), (9.6, 188.0, 0.5), (9.6, 176.6, 0.3)], 240, 9)
turned('Stopper sleeve', 'Cap', 'Silicone', ring(7.6, 11.4, 187.0, 190.2, 0.4, 0.9, 0.5, 0.3), 192)

# The stopper is cut, not turned: planes taken off a block one after another.
bm = bmesh.new()
bmesh.ops.create_cube(bm, size=80.0)
SIDES = 16


def cut_plane(point, normal):
    geom = [*bm.verts, *bm.edges, *bm.faces]
    bmesh.ops.bisect_plane(bm, geom=geom, dist=1e-6, plane_co=point, plane_no=normal, clear_outer=True)
    edges = [e for e in bm.edges if e.is_boundary]
    if edges:
        bmesh.ops.contextual_create(bm, geom=edges)


cut_plane((0, 0, 14.2), (0, 0, 1))                            # the table
cut_plane((0, 0, -13.0), (0, 0, -1))                          # and the foot in its sleeve
for turn, tilt, reach in ((0.0, 90, 15.4), (0.0, 47, 14.3), (0.5, 36, 13.35), (0.0, 20, 13.78), (0.0, -38, 13.7), (0.5, -52, 13.05), (0.0, -76, 10.05)):
    count = SIDES if tilt != 20 else SIDES // 2
    for k in range(count):
        a, e = (k + turn) / count * TAU, math.radians(90 - tilt if tilt >= 0 else -(90 + tilt))
        normal = Vector((math.cos(a) * math.cos(e), math.sin(a) * math.cos(e), math.sin(e)))
        cut_plane(normal * reach, normal)
bmesh.ops.remove_doubles(bm, verts=bm.verts, dist=1e-3)
bmesh.ops.dissolve_limit(bm, angle_limit=0.002, verts=bm.verts, edges=bm.edges)
bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
print(f'the stopper has {len(bm.faces)} facets')
bmesh.ops.bevel(bm, geom=list(bm.edges), offset=0.09, segments=2, profile=0.5, affect='EDGES', clamp_overlap=True)
bmesh.ops.triangulate(bm, faces=[f for f in bm.faces if len(f.verts) > 4])
mesh = bpy.data.meshes.new('Stopper')
bm.to_mesh(mesh)
bm.free()
mesh.transform(Matrix.Translation((0, 0, 202.2)))
mesh = weighed(mesh, 60)
mesh.materials.clear()
mesh.materials.append(MATS['Crystal'])
PARTS.append(('Stopper', 'Cap', mesh, None))

# ---- the handle ----------------------------------------------------------------------------------------------------------
PIVOT, BAIL = 107.2, 51.4
for side, tag in ((-1, 'L'), (1, 'R')):
    turned(f'Boss {tag}', 'Handle', 'Polished', [(0, 0), (5.4, 0), (5.4, 6.0, 0.6), (0, 6.0)], 96, matrix=about_x(43.6, PIVOT, side))
    turned(f'Washer {tag}', 'Handle', 'Washer', [(0, 0), (4.9, 0, 0.15), (4.9, 0.7, 0.15), (0, 0.7)], 64, matrix=about_x(49.55, PIVOT, side))
    turned(f'Eye {tag}', 'Handle', 'Steel', [(0, 0), (6.6, 0, 0.5), (6.6, 2.3, 0.5), (0, 2.3)], 128, matrix=about_x(BAIL - 1.15, PIVOT, side))
    # A shoulder screw, its head round with a hexagon let into it.
    part = Part()
    q = np.arange(96) / 96 * TAU
    circle = np.stack([np.cos(q), np.sin(q)], -1)
    hexagon = circle * (1.62 * math.cos(math.pi / 6) / np.cos(np.mod(q, math.pi / 3) - math.pi / 6))[:, None]
    rows = [np.column_stack([circle * r, np.full(96, h)]) for r, h in ((4.3, 0), (4.3, 1.5), (4.22, 1.85), (4.0, 2.12), (3.7, 2.25), (2.35, 2.42), (2.1, 2.4))]
    rows += [np.column_stack([hexagon * k, np.full(96, h)]) for k, h in ((1.06, 2.36), (1.0, 2.25), (1.0, 0.7), (0.2, 0.55))]
    part.loft(rows, True, True)
    emit(f'Handle screw {tag}', 'Handle', part.move(about_x(BAIL + 1.15, PIVOT, side)), 'Steel', 32)

# The way the handle goes: up from one screw, over and down to the other.
RISE = 186.0
CROWN = 47.0
ts = np.linspace(0, math.pi, 2400)
way = np.vstack([[(-BAIL, z) for z in np.linspace(PIVOT, RISE, 200)[:-1]], np.stack([-BAIL * np.cos(ts), RISE + CROWN * np.sin(ts)], -1),
                 [(BAIL, z) for z in np.linspace(RISE, PIVOT, 200)[1:]]])
dist = np.concatenate([[0.0], np.cumsum(np.linalg.norm(np.diff(way, axis=0), axis=1))])
LONG = dist[-1]


def handle(s, y, o):
    """`s` mm along the handle's middle line, `y` front to back, `o` outward."""
    s, y, o = np.broadcast_arrays(np.asarray(s, float), np.asarray(y, float), np.asarray(o, float))
    at = lambda d: np.stack([np.interp(d, dist, way[:, k]) for k in (0, 1)], -1)  # noqa: E731
    t = at(s + 0.2) - at(s - 0.2)
    t = t / np.linalg.norm(t, axis=-1, keepdims=True)
    p = at(s)
    return np.stack([p[..., 0] - t[..., 1] * o, y, p[..., 1] + t[..., 0] * o], -1)


part = Part()
edge = rounded(8.0, 2.3, 0.7, 6)
grid = np.concatenate([np.linspace(2.0, 74.0, 8), np.linspace(76.0, LONG - 76.0, 220), np.linspace(LONG - 74.0, LONG - 2.0, 8)])
part.loft([handle(s, edge[:, 0], edge[:, 1]) for s in grid], True, True)
emit('Bail', 'Handle', part, 'Steel', 40)

# The grip: leather folded over the steel and sewn below it.
HALF, SEAM, PITCH = 37.0, -7.0, 3.7
section, _, _ = outline([(-1.75, -10.0, 0.45), (1.75, -10.0, 0.45), (1.75, -4.7, 2.6), (5.7, -2.2, 2.2), (5.7, 2.9, 2.6), (-5.7, 2.9, 2.6), (-5.7, -2.2, 2.2), (-1.75, -4.7, 2.6)], 7)
loop = np.vstack([section, section[:1]])
run = np.concatenate([[0], np.cumsum(np.linalg.norm(np.diff(loop, axis=0), axis=1))])
even = np.linspace(0, run[-1], 104, endpoint=False)
section = np.stack([np.interp(even, run, loop[:, k]) for k in (0, 1)], -1)
rng = np.random.default_rng(5)
wrinkle = [(rng.uniform(2, 9), rng.uniform(0, TAU), rng.uniform(-0.5, 0.5)) for _ in range(9)]
stations = MID = LONG / 2 + HALF * np.concatenate([[-1, -0.999, -0.996, -0.99, -0.982], np.linspace(-0.97, 0.97, 281), [0.982, 0.99, 0.996, 0.999, 1]])
part = Part()
rows = []
for s in stations:
    u = s - LONG / 2
    y, o = section[:, 0].copy(), section[:, 1].copy()
    # Its ends are cut and burnished round.
    e = HALF - abs(u)
    tuck = 0.55 * (1 - math.sqrt(max(0.0, 1 - (1 - min(e / 0.7, 1)) ** 2)))
    size = np.hypot(y, o + 1.5)
    y, o = y * (1 - tuck / np.maximum(size, 2)), o - (o + 1.5) * tuck / np.maximum(size, 2)
    # Thread draws the fold in between one hole and the next.
    fin = np.exp(-((o - SEAM) / 0.8) ** 2) * (np.abs(y) < 3)
    y = y - np.sign(y) * fin * (0.16 + 0.10 * math.cos(TAU * u / PITCH))
    # The leather pillows over the steel, and creases a little inside the bend.
    crease = sum(math.sin(k * u / 5.0 + p) * (0.5 + t) for k, p, t in wrinkle) / 9
    body = np.clip((o + 5.5) / 3.5, 0, 1)
    y, o = y * (1 + 0.012 * crease * body), o + 0.05 * crease * body
    rows.append(handle(s, y, o))
part.loft(rows, True, True)
emit('Grip', 'Handle', part, 'Leather', 70)
part = Part()
edge = rounded(3.62, 0.85, 0.36, 7)
span = np.linspace(LONG / 2 - HALF + 0.3, LONG / 2 + HALF - 0.3, 200)
part.loft([handle(s, edge[:, 0], edge[:, 1] - 9.72) for s in span], True, True)
emit('Grip edge', 'Handle', part, 'Edge paint', 70)

part = Part()
count = int((2 * HALF - 6) / PITCH)
for face in (-1, 1):
    for i in range(count):
        middle = LONG / 2 + (i - (count - 1) / 2) * PITCH
        k = np.linspace(-1, 1, 11)
        skew = 0.22 * face + rng.normal(0, 0.025)
        lift = 0.24 - 0.85 * np.abs(k) ** 3.6
        thick = 0.34 * np.sqrt(np.clip(1 - np.abs(k) ** 6 * 0.75, 0, 1))
        rows = []
        for j in range(11):
            q = np.arange(12) / 12 * TAU
            rows.append(handle(middle + k[j] * 1.5, face * (1.62 + lift[j] + thick[j] * np.sin(q)), SEAM + skew * k[j] + thick[j] * np.cos(q)))
        part.loft(rows, True, True)
emit('Stitching', 'Handle', part, 'Thread', 60)

# ---- out -----------------------------------------------------------------------------------------------------------------------
everything = np.concatenate([np.array([v.co for v in mesh.vertices]) for _, _, mesh, _ in PARTS])
low, high = everything.min(0), everything.max(0)
weight = sorted(((sum(len(p.vertices) - 2 for p in m.polygons), name) for name, _, m, _ in PARTS), reverse=True)
print('heaviest:', ', '.join(f'{name} {n // 1000}k' for n, name in weight[:14]))
print(f'{high[0] - low[0]:.0f} mm wide, {high[2] - low[2]:.0f} mm tall, {high[1] - low[1]:.0f} mm deep, '
      f'{sum(len(p.vertices) - 2 for _, _, m, _ in PARTS for p in m.polygons):,} triangles in {len(PARTS)} parts')
top = bpy.data.objects.new('ORVEL lantern', None)
scene.collection.objects.link(top)
GROUPS = {}
for name in ('Base', 'Reservoir', 'Collar', 'Light', 'Lens', 'Cap', 'Handle'):
    GROUPS[name] = bpy.data.objects.new(name + ' assembly', None)
    GROUPS[name].parent = top
    scene.collection.objects.link(GROUPS[name])
for name, group, mesh, frame in PARTS:
    mesh.transform(Matrix.Scale(0.001, 4))
    ob = bpy.data.objects.new(name, mesh)
    scene.collection.objects.link(ob)
    ob.parent = GROUPS[group]
    if frame:
        axes = Matrix(frame).transposed().to_4x4()
        mesh.transform(axes.inverted())
        ob.matrix_local = axes
bpy.ops.export_scene.gltf(filepath=OUT, export_format='GLB', export_yup=True, export_normals=True, export_materials='EXPORT')
print('wrote', OUT)
