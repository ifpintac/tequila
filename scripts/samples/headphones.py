"""OVRA over-ear wireless headphones, built as a product is: parts that fit
together with gaps, lips, seams and fixings, for Tequila.

    blender -b --factory-startup --python headphones.py -- OUT.glb

Built in millimetres, exported in metres. They stand as they rest on a desk:
the cups facing each other along X, the bottoms tilted 6 degrees in; the
front is -Y. 170 mm wide and 201 mm tall (an AirPods Max is 169 x 187).

Every surface is worked out from a formula rather than cut from a block, so a
port or a button sits in the curve of the cup with a true lip round it and
nothing is faceted or pinched:

- Cups: a soft-touch shell rolling into a dished face plate behind a polished
  bezel, a machined trim ring at the parting line, a satin back housing.
  Microphone slots with mesh, a button and its light, a volume rocker, USB-C
  on the right; a button and a headphone jack on the left.
- Cushions: protein leather sewn from a face and a side panel, the seam
  puckered; folds gathered round the inner wall, pleats where it is tucked
  into the mount; acoustic cloth with a printed L and R.
- Hinges: a steel arm rolled into a barrel, turning on a pin between two
  cheeks that stand on an insert let into the cup's crown.
- Headband: a soft-touch outer shell on a satin inner one, a machined collar
  at each end that the arm slides into; under the crown a leather pad, sewn
  all round, wrinkled across as leather is on the inside of a bend.
"""
import math
import sys

import bmesh
import bpy
import numpy as np
from mathutils import Matrix

OUT = sys.argv[sys.argv.index('--') + 1]
TAU = 2 * math.pi

bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.context.scene

PALETTE = {
    'Shell': 0.05, 'Plate': 0.05, 'Housing': 0.04, 'Ring': 0.3, 'Bezel': 0.2, 'Leather': 0.04, 'Cloth': 0.03,
    'Steel': 0.7, 'Bracket': 0.25, 'Pin': 0.6, 'Collar': 0.25, 'Inner band': 0.04, 'Thread': 0.08, 'Button': 0.06,
    'Mesh': 0.1, 'Port metal': 0.6, 'Port plastic': 0.02, 'Contacts': 0.7, 'Light': 0.9, 'Name': 0.7, 'Print': 0.4,
    'Marks': 0.1,
}
MATS = {}
for _name, _v in PALETTE.items():
    MATS[_name] = bpy.data.materials.new(_name)
    MATS[_name].diffuse_color = (_v, _v, _v, 1.0)


# ---- building parts ------------------------------------------------------------
class Part:
    """Points and faces, added a grid at a time."""

    def __init__(self):
        self.points, self.faces, self.count = [], [], 0

    def add(self, pts):
        pts = np.asarray(pts, dtype=float)
        flat = pts.reshape(-1, 3)
        ids = np.arange(self.count, self.count + len(flat)).reshape(pts.shape[:-1])
        self.points.append(flat)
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

    def loft(self, rows, start=False, end=False, closed_v=False):
        """Rows of points as one skin, its first and last closed if asked."""
        ids = self.add(np.asarray(rows))
        self.grid(ids, True, closed_v)
        if start:
            self.cap(ids[0])
        if end:
            self.cap(ids[-1])
        return ids


PARTS = []


def emit(name, group, part, mat, sharp=35, frame=None, facing=None):
    """Finish a part. `frame` is the axes it is to have of its own - a
    brushed part's X runs along the brushing. `facing` turns an open sheet
    to look that way; closed parts look outward."""
    pts = np.concatenate(part.points)
    mesh = bpy.data.meshes.new(name)
    mesh.from_pydata([tuple(p) for p in pts], [], part.faces)
    bm = bmesh.new()
    bm.from_mesh(mesh)
    if facing is None:
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    else:
        bm.normal_update()
        flip = [f for f in bm.faces if f.normal.dot(facing) < 0]
        bmesh.ops.reverse_faces(bm, faces=flip)
    bm.to_mesh(mesh)
    bm.free()
    mesh.materials.append(MATS[mat])
    for p in mesh.polygons:
        p.use_smooth = True
    mesh.set_sharp_from_angle(angle=math.radians(sharp))
    PARTS.append((name, group, mesh, frame))


# ---- curves ----------------------------------------------------------------------
class Curve:
    """A dense line of points, walked by distance along it."""

    def __init__(self, pts, closed=False):
        pts = np.asarray(pts, dtype=float)
        if closed:
            pts = np.vstack([pts, pts[:1]])
        self.pts = pts
        self.s = np.concatenate([[0.0], np.cumsum(np.linalg.norm(np.diff(pts, axis=0), axis=1))])
        self.length = self.s[-1]
        self.closed = closed

    def at(self, s):
        s = np.mod(s, self.length) if self.closed else np.clip(s, 0, self.length)
        return np.stack([np.interp(s, self.s, self.pts[:, k]) for k in range(self.pts.shape[1])], -1)

    def tangent(self, s, e=0.05):
        d = self.at(np.asarray(s) + e) - self.at(np.asarray(s) - e)
        return d / np.maximum(np.linalg.norm(d, axis=-1, keepdims=True), 1e-12)

    def even(self, n):
        return self.at(np.arange(n) / n * self.length if self.closed else np.linspace(0, self.length, n))


def signed(v, p):
    return np.sign(v) * np.abs(v) ** p


def squircle(a, b, n, count):
    """|x/a|^n + |y/b|^n = 1, `count` points evenly along it from (a, 0)."""
    t = np.linspace(0, TAU, 4000, endpoint=False)
    return Curve(np.stack([a * signed(np.cos(t), 2 / n), b * signed(np.sin(t), 2 / n)], -1), closed=True).even(count)


def pill(a, b, fractions):
    """A slot `2a` long and `2b` high, by the fraction of the way round."""
    b = min(a, b)
    q = np.linspace(-math.pi / 2, math.pi / 2, 200)
    right = np.stack([a - b + b * np.cos(q), b * np.sin(q)], -1)
    pts = np.vstack([right, -right])
    pts = np.roll(pts, -100, axis=0)
    return Curve(pts, closed=True).at(np.asarray(fractions) * Curve(pts, closed=True).length)


def bspline(ctrl, count):
    """A closed cubic B-spline's points, evenly spaced."""
    c = np.asarray(ctrl, dtype=float)
    n = len(c)
    t = np.linspace(0, n, 4000, endpoint=False)
    i = np.floor(t).astype(int)
    f = (t - i)[:, None]
    p = [c[(i + k) % n] for k in (-1, 0, 1, 2)]
    pts = ((1 - f) ** 3 * p[0] + (3 * f ** 3 - 6 * f ** 2 + 4) * p[1] + (-3 * f ** 3 + 3 * f ** 2 + 3 * f + 1) * p[2] + f ** 3 * p[3]) / 6
    return Curve(pts, closed=True).even(count)


def smooth(a, b, x):
    t = np.clip((np.asarray(x) - a) / (b - a), 0, 1)
    return t * t * (3 - 2 * t)


def waves(u, length, low, high, seed):
    """Smooth noise that comes round to where it began: `low` to `high`
    waves in `length`, about 1 in size."""
    rng = np.random.default_rng(seed)
    out = np.zeros_like(np.asarray(u, dtype=float))
    for k in range(low, high + 1):
        out = out + rng.normal() * np.cos(TAU * k * u / length + rng.uniform(0, TAU))
    return out / math.sqrt((high - low + 1) / 2)


def creases(u, w, length, low, high, seed, drift=1.0):
    """Folds across `u`, 0 between them and 1 in the crease, that wander, join
    and part along `w`: soft pillows with a sharp valley between."""
    a, b = waves(u, length, low, high, seed), waves(u, length, low, high, seed + 1)
    turn = drift * (w + 0.35 * waves(u, length, 2, 6, seed + 2))
    g = np.cos(turn) * a + np.sin(turn) * b
    return np.clip(1 - np.abs(g) * 1.1, 0, 1) ** 2.2


# ---- the cup, in its own frame: X out, Y back, Z up ---------------------------------
A, B, K = 38.0, 48.0, 2.35       # with its cushion 79 x 99, as a Sony WH-1000XM4's 78 x 99
_t = np.linspace(0, TAU, 40000, endpoint=False)
RIM = Curve(np.stack([A * signed(np.cos(_t), 2 / K), B * signed(np.sin(_t), 2 / K)], -1), closed=True)
ROUND = RIM.length
HY = 2.0                       # the arm stands a little behind the cup's middle
HX, HZ = 77.8, B + 4.4         # the hinge pin
TILT = 6.0


def around_cup(u, d, x):
    """`u` mm round the cup, `d` in from its widest, at `x`."""
    yz = RIM.at(u)
    y, z = yz[..., 0] * (1 - d / A), yz[..., 1] * (1 - d / B)
    return np.stack(np.broadcast_arrays(x, y, z), -1).astype(float)


def rim_normal(u):
    yz = RIM.at(u)
    n = np.stack([signed(yz[..., 0] / A, K - 1) / A, signed(yz[..., 1] / B, K - 1) / B], -1)
    return n / np.linalg.norm(n, axis=-1, keepdims=True)


def u_at(degrees):
    """Round the cup: 0 the back, 90 the crown, 180 the front, 270 below."""
    a = math.radians(degrees)
    k = np.argmin(np.abs(np.angle(np.exp(1j * (np.arctan2(RIM.pts[:-1, 1], RIM.pts[:-1, 0]) - a)))))
    return RIM.s[k]


class Swept:
    """A profile (d, x) carried round the cup: a point by its distance round
    (u), up the profile (v) and off the surface (h)."""

    def __init__(self, profile):
        self.profile = Curve(profile)
        self.length = self.profile.length

    def at(self, u, v, h=0.0):
        u, v, h = np.broadcast_arrays(np.asarray(u, float), np.asarray(v, float), np.asarray(h, float))
        dx, t, n = self.profile.at(v), self.profile.tangent(v), rim_normal(u)
        p = around_cup(u, dx[..., 0], dx[..., 1])
        p[..., 0] += h * t[..., 0]
        p[..., 1] += h * t[..., 1] * n[..., 0]
        p[..., 2] += h * t[..., 1] * n[..., 1]
        return p


def place(pts, side):
    """From the cup's frame to where the cup hangs: mirrored for the left,
    its bottom tilted in about the hinge."""
    p = np.array(pts, dtype=float)
    a = math.radians(TILT)
    x, z = p[..., 0] - HX, p[..., 2] - HZ
    p[..., 0], p[..., 2] = HX + x * math.cos(a) + z * math.sin(a), HZ - x * math.sin(a) + z * math.cos(a)
    if side == 'L':
        p[..., 0] *= -1
    return p


def placed(part, side):
    part.points = [place(p, side) for p in part.points]
    return part


class Hole:
    """A slot let into a swept surface, `2a` by `2b`, with a rolled lip."""

    def __init__(self, u, v, a, b, lip=0.22, depth=2.5, floor=True):
        self.u, self.v, self.a, self.b, self.lip, self.depth, self.floor = u, v, a, b, lip, depth, floor


def sheet(part, surface, nu, vs, holes):
    """The surface as a grid with its holes let in: where a hole falls, the
    grid gives way to rings that turn from its square edge into the slot."""
    pitch = ROUND / nu
    ids = part.add(surface.at((np.arange(nu) * pitch)[None, :], np.asarray(vs)[:, None]))
    skip = set()
    for h in holes:
        pad = 0.75 + h.lip
        i0, i1 = math.floor((h.u - h.a - pad) / pitch), math.ceil((h.u + h.a + pad) / pitch)
        j0 = max(np.searchsorted(vs, h.v - h.b - pad) - 1, 0)
        j1 = min(np.searchsorted(vs, h.v + h.b + pad), len(vs) - 1)
        taken = {(j, i % nu) for j in range(j0, j1) for i in range(i0, i1)}
        assert not taken & skip, 'two holes too close: their rings would cross'
        skip |= taken
        jm = int(np.argmin(np.abs(np.asarray(vs) - h.v)))
        edge = ([(i1, j) for j in range(jm, j1)] + [(i, j1) for i in range(i1, i0, -1)]
                + [(i0, j) for j in range(j1, j0, -1)] + [(i, j0) for i in range(i0, i1)] + [(i1, j) for j in range(j0, jm)])
        uv = np.array([(i * pitch - h.u, vs[j] - h.v) for i, j in edge])
        frac = Curve(uv, closed=True)
        frac = frac.s[:-1] / frac.length
        rings = [np.array([ids[j][i % nu] for i, j in edge])]

        def ring(points, height):
            return part.add(surface.at(h.u + points[:, 0], h.v + points[:, 1], height))

        mouth = pill(h.a + h.lip, h.b + h.lip, frac)
        for q in (0.3, 0.6, 0.85):
            rings.append(ring(uv * (1 - q) + mouth * q, 0.0))
        for k in range(6):
            a = math.pi / 2 * k / 5
            e = h.lip * (1 - math.sin(a))
            rings.append(ring(pill(h.a + e, h.b + e, frac), -h.lip * (1 - math.cos(a))))
        rings.append(ring(pill(h.a, h.b, frac), -h.depth))
        for a, b in zip(rings, rings[1:]):
            part.strip(a, b)
        if h.floor:
            part.cap(rings[-1])
    for j in range(len(vs) - 1):
        for i in range(nu):
            if (j, i) not in skip:
                part.faces.append((int(ids[j][i]), int(ids[j][(i + 1) % nu]), int(ids[j + 1][(i + 1) % nu]), int(ids[j + 1][i])))
    return ids


def plug(surface, hole, gap, top, edge=0.3, dome=0.0, shape=None, count=96, bottom=None):
    """What fills a hole: a button, an insert, a mesh. `top` is how far it
    stands off the surface, `shape(x, y)` more of it, -1 to 1 each way."""
    part = Part()
    f = np.arange(count) / count
    a, b = hole.a - gap, hole.b - gap

    def ring(points, height):
        lift = np.zeros(count) if shape is None else shape(points[:, 0] / a, points[:, 1] / b)
        return surface.at(hole.u + points[:, 0], hole.v + points[:, 1], height + lift)

    rows = [ring(pill(a, b, f), -hole.depth + 0.05 if bottom is None else bottom)]
    for k in range(6):
        q = math.pi / 2 * k / 5
        e = edge * (1 - math.cos(q))
        rows.append(ring(pill(a - e, b - e, f), top - edge + edge * math.sin(q)))
    outer = pill(a - edge, b - edge, f)
    spine = np.stack([np.clip(outer[:, 0], b - a, a - b), np.zeros(count)], -1)
    for q in (0.12, 0.28, 0.45, 0.62, 0.8):
        rows.append(ring(outer * (1 - q) + spine * q, top + dome * (1 - (1 - q) ** 2)))
    ids = part.loft(rows, start=True)[-1]
    # Its top closed straight across, side to side.
    for i in range(1, count // 2 - 1):
        part.cap((ids[i], ids[i + 1], ids[count - i - 1], ids[count - i]))
    part.cap((ids[0], ids[1], ids[-1]))
    part.cap((ids[count // 2 - 1], ids[count // 2], ids[count // 2 + 1]))
    return part


# ---- the shell's profile, from the trim ring round to the bezel -----------------------
SEAT, RING0, RING1, EDGE = 62.4, 69.5, 70.75, 70.95
FACE_D, FACE_X = 11.0, 86.4
_a = np.linspace(0, math.pi / 2, 400)
_roll = np.stack([FACE_D * (1 - np.cos(_a) ** (2 / 2.35)), 74.6 + (FACE_X - 74.6) * np.sin(_a) ** (2 / 2.35)], -1)
_y = np.linspace(0, 1, 60)
_wall = np.stack([0.45 * (1 - _y) ** 2, EDGE + 0.25 + (74.6 - EDGE - 0.25) * _y], -1)
SHELL = Swept(np.vstack([_wall[:-1], _roll]))


def vs_for(length, first=0.18):
    steps = [0.0, first]
    while steps[-1] < length - 0.6:
        steps.append(steps[-1] + 0.62)
    steps[-1] = length
    return np.array(steps)


def revolve(name, group, side, profile, mat, n=360, sharp=35):
    """A closed profile (d, x) carried round the cup."""
    part = Part()
    u = np.arange(n) / n * ROUND
    part.loft([around_cup(u, d, x) for d, x in profile], closed_v=True)
    emit(name, group, placed(part, side), mat, sharp)


def face_height(k):
    """The face plate: dished half a millimetre, a fingertip's worth."""
    return FACE_X + 0.12 - 0.55 * (1 - np.clip(k, 0, 1) ** 2) ** 1.5


PLATE_D = FACE_D + 1.25
V0 = float(SHELL.profile.s[np.argmin(np.abs(SHELL.profile.pts[:, 1] - HX))])       # the hinge's height up the wall


def lettering(body, size, spacing=1.0, resolution=10):
    """Flat text's points (x, y) and faces, its middle at the origin."""
    curve = bpy.data.curves.new('T', 'FONT')
    curve.body, curve.size, curve.space_character, curve.resolution_u = body, size, spacing, resolution
    curve.align_x, curve.align_y = 'CENTER', 'CENTER'
    ob = bpy.data.objects.new('T', curve)
    scene.collection.objects.link(ob)
    bpy.context.view_layer.update()
    mesh = bpy.data.meshes.new_from_object(ob.evaluated_get(bpy.context.evaluated_depsgraph_get()))
    bpy.data.objects.remove(ob)
    # Cut fine enough to lie on a curved surface, not across it.
    bm = bmesh.new()
    bm.from_mesh(mesh)
    bmesh.ops.triangulate(bm, faces=bm.faces)
    for _ in range(6):
        long = [e for e in bm.edges if e.calc_length() > 1.2]
        if not long:
            break
        bmesh.ops.subdivide_edges(bm, edges=long, cuts=1)
        bmesh.ops.triangulate(bm, faces=bm.faces)
    bm.to_mesh(mesh)
    bm.free()
    pts = np.array([v.co[:2] for v in mesh.vertices])
    faces = [tuple(p.vertices) for p in mesh.polygons]
    bpy.data.meshes.remove(mesh)
    pts -= (pts.min(0) + pts.max(0)) / 2
    return pts, faces


def letters(name, group, body, size, to_surface, mat, facing, spacing=1.0, side=None):
    """Text laid on a surface: `to_surface(x, y)` as its reader sees them."""
    pts, faces = lettering(body, size, spacing)
    part = Part()
    part.add(to_surface(pts[:, 0], pts[:, 1]))
    part.faces = faces
    emit(name, group, placed(part, side) if side else part, mat, 30, facing=facing)


for side in 'RL':
    out = 1 if side == 'R' else -1
    group = 'Right cup' if side == 'R' else 'Left cup'
    crown_u = float(RIM.s[np.argmin(np.where(RIM.pts[:, 1] > 0, np.abs(RIM.pts[:, 0] - HY), 1e9))])
    mid = 5.4                                       # how far up the wall the controls sit
    socket = Hole(crown_u, V0, 13.9, 4.5, lip=0.25, depth=3.0)
    front_mic = Hole(u_at(161), mid, 4.4, 0.8, lip=0.18, depth=1.6)
    low_mic = Hole(u_at(249), mid, 3.2, 0.8, lip=0.18, depth=1.6)
    button = Hole(u_at(214), mid, 5.4, 2.0, depth=2.0)
    light = Hole(button.u + 8.8, mid, 0.62, 0.62, lip=0.12, depth=1.5)
    holes = [socket, front_mic, low_mic, button, light]
    if side == 'R':
        port = Hole(u_at(270), mid, 4.6, 1.72, lip=0.25, depth=6.0)
        rocker = Hole(u_at(331), mid, 11.5, 2.1, depth=2.0)
        holes += [port, rocker]
    else:
        jack = Hole(u_at(270), mid, 2.25, 2.25, lip=0.25, depth=6.0)
        holes += [jack]

    # The shell, its edge turned in at the trim ring and again at the bezel.
    part = Part()
    vs = vs_for(SHELL.length)
    NU = 480
    ids = sheet(part, SHELL, NU, vs, holes)
    u = np.arange(NU) / NU * ROUND
    d0, x0 = SHELL.profile.pts[0]
    turned = part.add(np.stack([around_cup(u, d0 + e, x) for e, x in ((0.05, x0 - 0.13), (0.18, EDGE + 0.02), (0.4, EDGE), (5.0, EDGE))]))
    part.strip(ids[0], turned[0])
    part.grid(turned)
    d1, x1 = SHELL.profile.pts[-1]
    lip = part.add(np.stack([around_cup(u, d1 + e, x1 - x) for e, x in ((0.1, 0.02), (0.18, 0.08), (0.22, 0.2), (0.22, 1.6))]))
    part.strip(ids[-1], lip[0])
    part.grid(lip)
    part.cap(lip[-1])
    emit(f'Shell {side}', group, placed(part, side), 'Shell', 38)

    # Bezel: a polished line round the face.
    b0 = FACE_D + 0.34
    revolve(f'Bezel {side}', group, side,
            [(b0, FACE_X - 1.4), (b0, FACE_X - 0.08), (b0 + 0.28, FACE_X + 0.2), (b0 + 0.52, FACE_X + 0.2),
             (b0 + 0.76, FACE_X - 0.04), (b0 + 0.76, FACE_X - 1.4)], 'Bezel', n=480, sharp=25)

    # Face plate, dished.
    part = Part()
    n = 360
    u = np.arange(n) / n * ROUND
    rows = [around_cup(u, PLATE_D, FACE_X - 1.3), around_cup(u, PLATE_D, FACE_X - 0.1), around_cup(u, PLATE_D + 0.06, FACE_X + 0.05),
            around_cup(u, PLATE_D + 0.2, FACE_X + 0.12)]
    base = around_cup(u, PLATE_D + 0.2, 0.0)
    for k in (0.985, 0.95, 0.9, 0.84, 0.76, 0.66, 0.55, 0.43, 0.3, 0.17, 0.05):
        ring = base * k
        ring[:, 0] = face_height(k)
        rows.append(ring)
    part.loft(rows, start=True, end=True)
    emit(f'Face {side}', group, placed(part, side), 'Plate', 40)

    # Trim ring: chamfered both ways, standing a hair proud.
    revolve(f'Trim ring {side}', group, side,
            [(4.0, RING0), (0.12, RING0), (-0.3, RING0 + 0.42), (-0.3, RING1 - 0.42), (0.12, RING1), (4.0, RING1)],
            'Ring', n=480, sharp=20)

    # Back housing, drawn in under the cushion.
    prof = [(6.0, SEAT - 0.3), (2.6, SEAT - 0.3), (2.0, SEAT - 0.15), (1.75, SEAT + 0.25), (1.45, SEAT + 1.6), (1.0, SEAT + 3.2),
            (0.6, SEAT + 4.8), (0.4, SEAT + 6.1), (0.4, RING0 - 0.42), (0.5, RING0 - 0.26), (0.7, RING0 - 0.2), (6.0, RING0 - 0.2)]
    revolve(f'Housing {side}', group, side, prof, 'Housing')

    # What fills the holes.
    emit(f'Hinge insert {side}', group, placed(plug(SHELL, socket, 0.14, 0.22, edge=0.35, count=160), side), 'Bracket', 30)
    emit(f'Button {side}', group, placed(plug(SHELL, button, 0.14, 0.5, edge=0.4, dome=0.16), side), 'Button', 40)
    emit(f'Light {side}', group, placed(plug(SHELL, light, 0.04, -0.03, edge=0.1, count=32), side), 'Light', 40)
    meshes = Part()
    for h in (front_mic, low_mic):
        m = plug(SHELL, h, 0.02, -0.55, edge=0.05, count=64)
        meshes.faces += [tuple(i + meshes.count for i in f) for f in m.faces]
        meshes.add(np.concatenate(m.points))
    emit(f'Microphone mesh {side}', group, placed(meshes, side), 'Mesh', 40)
    f = np.arange(72) / 72
    if side == 'R':
        emit('Volume', group, placed(plug(SHELL, rocker, 0.14, 0.42, edge=0.4, count=160,
                                          shape=lambda x, y: 0.42 * np.abs(x) ** 2.5), side), 'Button', 40)
        # Louder upward, printed where a thumb looks for them.
        for sign, at in (('+', 7.6), ('\u2212', -7.6)):
            letters('Louder' if sign == '+' else 'Quieter', group, sign, 3.0,
                    lambda x, y: SHELL.at(rocker.u + at + y, rocker.v + x, 0.44 + 0.42 * np.abs((at + y) / (rocker.a - 0.14)) ** 2.5),
                    'Print', (0, 1, 0), 1.0, side)
        # USB-C: its steel mouth, the tongue and the contacts on it.
        def port_ring(e, h):
            q = pill(port.a - e, port.b - e, f)
            return SHELL.at(port.u + q[:, 0], port.v + q[:, 1], h)
        part = Part()
        part.loft([port_ring(0.1, -5.8), port_ring(0.1, -0.5), port_ring(0.17, -0.42), port_ring(0.33, -0.42),
                   port_ring(0.4, -0.5), port_ring(0.4, -5.6)], end=True)
        emit('USB-C mouth', group, placed(part, side), 'Port metal', 30)
        part = Part()
        slab = squircle(3.35, 0.36, 8, 48)
        part.loft([SHELL.at(port.u + slab[:, 0] * k, port.v + slab[:, 1] * k, h)
                   for k, h in ((1, -5.6), (1, -1.35), (0.96, -1.2))], end=True)
        emit('USB-C tongue', group, placed(part, side), 'Port plastic', 30)
        part = Part()
        for i in range(12):
            for face in (-1, 1):
                cu = port.u + (i - 5.5) * 0.5
                quad = [(-0.13, -4.5), (0.13, -4.5), (0.13, -1.6), (-0.13, -1.6)]
                ids = part.add([SHELL.at(cu + du, port.v + face * 0.37, h) for du, h in quad])
                part.cap(ids)
        emit('USB-C contacts', group, placed(part, side), 'Contacts', 30)
    else:
        def jack_ring(r, h):
            q = pill(r, r, f)
            return SHELL.at(jack.u + q[:, 0], jack.v + q[:, 1], h)
        part = Part()
        part.loft([jack_ring(2.2, -5.8), jack_ring(2.2, -0.12), jack_ring(2.1, -0.02), jack_ring(1.95, -0.02), jack_ring(1.8, -0.2),
                   jack_ring(1.8, -5.6)], end=True)
        emit('Headphone jack', group, placed(part, side), 'Port metal', 30)

    # The name, let into the face; seen from outside, +Y is the reader's
    # right on the right cup and their left on the left.
    letters(f'Name {side}', group, 'OVRA', 6.4,
            lambda x, y: np.stack([face_height(np.hypot(x / (A - PLATE_D), y / (B - PLATE_D))) + 0.02, out * x, y], -1),
            'Name', (out, 0, 0), 1.75, side)

    # ---- cushion ----
    NC, NW = 560, 84
    section = bspline([(3.0, 63.4), (-0.6, 62.6), (-1.7, 58.0), (-1.4, 52.6), (0.2, 47.6), (4.2, 43.3), (8.6, 42.3), (12.8, 43.6),
                       (15.6, 47.4), (16.4, 53.0), (16.0, 58.8), (14.6, 63.2), (8.5, 64.0)], NW)
    ring = Curve(section, closed=True)
    w = np.arange(NW) / NW * ring.length
    tangent = ring.tangent(w)
    if ((section - section.mean(0)) * tangent[:, ::-1] * (1, -1)).sum() > 0:
        sign = 1
    else:
        sign = -1
    seam = w[np.argmin(np.hypot(section[:, 0] + 0.1, section[:, 1] - 48.6) + 1e3 * (section[:, 0] > 5))]
    u = np.arange(NC) / NC * ROUND
    U, W = np.meshgrid(u, w)
    D, X = np.repeat(section[:, :1], NC, 1), np.repeat(section[:, 1:], NC, 1)
    seed = 11 if side == 'R' else 47
    off = W - seam
    # Sewn: a valley along the seam, the leather puckered to either side.
    pucker = waves(U, ROUND, 90, 150, seed) * 0.5 + 0.5 * waves(U, ROUND, 40, 80, seed + 5)
    H = -0.75 * np.exp(-(off / 0.42) ** 2) + 0.16 * np.exp(-((np.abs(off) - 1.0) / 0.8) ** 2)
    H += 0.10 * pucker * np.exp(-(off / 1.9) ** 2)
    # Gathered round the inner wall, tucked in at the seat.
    inner = smooth(11.4, 14.2, D) * smooth(43.6, 48.0, X)
    H -= 0.85 * inner * creases(U, W * 0.10, ROUND, 18, 42, seed + 10, 1.0)
    H += 0.22 * inner * waves(U, ROUND, 20, 40, seed + 20)
    tuck = smooth(56.5, 62.0, X) * (D < 4)
    H -= 0.42 * tuck * creases(U, W * 0.12, ROUND, 45, 85, seed + 30, 1.0)
    # Foam under it: never quite even.
    H += 0.16 * (waves(U, ROUND, 2, 7, seed + 40) * np.cos(W * 0.12) + waves(U, ROUND, 3, 9, seed + 41) * np.sin(W * 0.12))
    H -= 0.10 * smooth(4, 9, D) * (1 - inner) * creases(U, W * 0.05, ROUND, 8, 22, seed + 50, 1.0)
    # Deeper behind the ear than before it.
    n = rim_normal(U)
    X = X - 1.6 * (RIM.at(U)[..., 0] / A) * smooth(62, 46, X)
    P = around_cup(U, D, X)
    nr, nx = sign * -tangent[:, 1][:, None], sign * -tangent[:, 0][:, None]
    P[..., 0] += H * nx
    P[..., 1] += H * nr * n[..., 0]
    P[..., 2] += H * nr * n[..., 1]
    part = Part()
    part.loft(P, closed_v=True)
    emit(f'Cushion {side}', group, placed(part, side), 'Leather', 80)

    # Acoustic cloth over the driver, drawn over a soft dome, and its letter.
    def cloth_x(k):
        return SEAT - 1.4 - 1.5 * (1 - np.clip(k, 0, 1) ** 2)
    part = Part()
    u = np.arange(200) / 200 * ROUND
    base = around_cup(u, 13.0, 0.0)
    rows = []
    for k in (1.0, 0.85, 0.7, 0.55, 0.4, 0.25, 0.1):
        row = base * k
        row[:, 0] = cloth_x(k)
        rows.append(row)
    part.loft(rows, end=True)
    emit(f'Cloth {side}', group, placed(part, side), 'Cloth', 80, facing=(-out, 0, 0))
    letters(f'Letter {side}', group, side, 27.0,
            lambda x, y: np.stack([cloth_x(np.hypot(x / (A - 13), y / (B - 13))) - 0.05, -out * x, y], -1),
            'Print', (-out, 0, 0), 1.0, side)


# ---- the headband's line, from the right end over the crown to the left ----------------
BX, BZ, RISE, BN = 79.0, 79.0, 72.0, 2.12
_t = np.linspace(0, math.pi, 20000)
ARCH = Curve(np.stack([BX * signed(np.cos(_t), 2 / BN), BZ + RISE * np.sin(_t) ** (2 / BN)], -1))
SPAN = ARCH.length


def band(s, y, o):
    """`s` along the band, `y` across it, `o` out from its middle."""
    s, y, o = np.broadcast_arrays(np.asarray(s, float), np.asarray(y, float), np.asarray(o, float))
    p, t = ARCH.at(s), ARCH.tangent(s, 0.4)
    return np.stack([p[..., 0] + o * t[..., 1], HY + y, p[..., 1] - o * t[..., 0]], -1)


def half_width(s):
    """Narrow at the arms, widest over the crown, by height rather than along
    the arch: so its outline from the side is one easy curve."""
    rise = np.clip((ARCH.at(np.clip(np.asarray(s, float), 0, SPAN))[..., 1] - BZ) / RISE, 0, 1)
    return 10.2 + 7.0 * smooth(0, 1, rise ** 0.8)


def half_height(s):
    q = np.clip(np.asarray(s) / SPAN, 0, 1)
    return 3.75 - 1.35 * smooth(0.04, 0.42, np.minimum(q, 1 - q))


SPLIT = -0.22


def half_section(hw, ht, power, upper, gap=0.09, lip=0.2, arc=64):
    """The band's section above or below its parting line, the edge turned in."""
    t = np.linspace(0, TAU, 2400, endpoint=False)
    pts = np.stack([hw * signed(np.cos(t), 2 / power), ht * signed(np.sin(t), 2 / power)], -1)
    line = SPLIT * ht
    if upper:
        keep = pts[pts[:, 1] >= line + gap + lip]
        keep = keep[np.argsort(np.arctan2(keep[:, 1] - line, keep[:, 0]))]
        turn = 1
    else:
        keep = pts[pts[:, 1] <= line - gap - lip]
        keep = keep[np.argsort(-np.arctan2(keep[:, 1] - line, keep[:, 0]))]
        turn = -1
    keep = Curve(keep).even(arc)
    first, last = keep[0], keep[-1]
    y = line + turn * gap
    tail = [(last[0] + 0.06, y + turn * 0.08), (last[0] + 0.2, y), (last[0] * 0.5, y), (0, y), (first[0] * 0.5, y),
            (first[0] - 0.2, y), (first[0] - 0.06, y + turn * 0.08)]
    return np.vstack([keep, tail])


for upper, name, mat in ((True, 'Headband', 'Shell'), (False, 'Headband inner', 'Inner band')):
    part = Part()
    r = 0.5
    ends = [r * (1 - math.sin(a)) for a in (1.5, 1.1, 0.7, 0.3, 0.0)]
    stations = np.concatenate([np.array(ends) + 0.0, np.linspace(r, SPAN - r, 240)[1:-1], SPAN - np.array(ends[::-1])])
    rows = []
    for s in stations:
        e = min(s, SPAN - s)
        inset = r - math.sqrt(max(r * r - (r - e) ** 2, 0.0)) if e < r else 0.0
        # Squarer where it meets the collars, softer over the crown.
        power = 2.9 - 0.55 * float(smooth(10.2, 17.2, half_width(s)))
        yo = half_section(float(half_width(s)) - inset, float(half_height(s)) - inset, power, upper, arc=64 if upper else 48)
        rows.append(band(s, yo[:, 0], yo[:, 1]))
    part.loft(rows, start=True, end=True)
    emit(name, 'Headband', part, mat, 40)

# ---- collars, arms and hinges -----------------------------------------------------------
for side in 'RL':
    out = 1 if side == 'R' else -1
    group = 'Right arm' if side == 'R' else 'Left arm'

    def world(x, y, z):
        x, y, z = np.broadcast_arrays(np.asarray(x, float), np.asarray(y, float), np.asarray(z, float))
        return np.stack([out * x, y, z], -1)

    # Collar: a machined ferrule the arm slides into.
    top, foot = BZ - 0.22, BZ - 7.6
    part = Part()
    rows = []
    for e, z in ((0.6, top), (0.25, top), (0.0, top - 0.25), (0.0, foot + 0.7), (0.2, foot + 0.3), (0.55, foot)):
        q = squircle(10.45 - e, 4.0 - e, 3.3, 144)
        rows.append(world(BX + q[:, 1], HY + q[:, 0], z))
    for a, b, z in ((7.25, 1.95, foot), (7.1, 1.8, foot + 0.05), (7.0, 1.7, foot + 0.2), (7.0, 1.7, foot + 5.0)):
        q = squircle(a, b, 5.0, 144)
        rows.append(world(BX + q[:, 1], HY + q[:, 0], z))
    part.loft(rows, start=True, end=True)
    emit(f'Collar {side}', group, part, 'Collar', 30)

    # The arm: a steel strip rolled into the hinge's barrel, its edges eased.
    R, T, F = 3.5, 1.3, 2.4
    zc = HZ + math.sqrt((R + F) ** 2 - (T + F) ** 2)
    z = np.linspace(zc, BZ - 3.0, 60)
    lean = lambda q: HX + (BX - HX) * np.clip((q - zc) / (foot - zc), 0, 1)
    right = np.stack([lean(z) + T, z], -1)[::-1]
    a1 = math.atan2(zc - HZ, T + F)
    fil = np.linspace(math.pi, math.pi + a1, 14)[1:]
    fillet = np.stack([HX + T + F + F * np.cos(fil), zc + F * np.sin(fil)], -1)
    roll = np.linspace(a1, -math.pi - a1, 90)[1:-1]
    barrel = np.stack([HX + R * np.cos(roll), HZ + R * np.sin(roll)], -1)
    mirror = lambda p: np.stack([2 * HX - p[:, 0], p[:, 1]], -1)[::-1]
    left = np.stack([lean(z) - T, z], -1)
    outline = np.vstack([right, fillet, barrel, mirror(fillet), left])
    nxt, prv = np.roll(outline, -1, 0), np.roll(outline, 1, 0)
    t = nxt - prv
    t /= np.linalg.norm(t, axis=1, keepdims=True)
    normal = np.stack([-t[:, 1], t[:, 0]], -1)
    if ((outline - np.array([HX, HZ])) * normal)[len(right) + len(fillet) + 45].sum() < 0:
        normal = -normal
    HALF, ease = 6.6, 0.65
    rows = []
    for k in range(6):
        a = math.pi / 2 * k / 5
        rows.append((outline - normal * ease * (1 - math.sin(a)), -HALF + ease * (1 - math.cos(a))))
    rows += [(p, -y) for p, y in rows[::-1]]
    part = Part()
    part.loft([world(p[:, 0], HY + y, p[:, 1]) for p, y in rows], start=True, end=True)
    emit(f'Arm {side}', group, part, 'Steel', 30, frame=((0, 0, 1), (0, 1, 0), (-1, 0, 0)))

    # Size marks, etched across its outer face.
    part = Part()
    for i in range(6):
        zm = foot - 2.0 - i * 2.0
        if zm < zc + 0.5:
            break
        half = 2.6 if i % 2 == 0 else 1.5
        x = float(lean(np.array(zm))) + T + 0.012
        ids = part.add([world(x, HY + y, zm + dz) for y, dz in ((-half, -0.1), (half, -0.1), (half, 0.1), (-half, 0.1))])
        part.cap(ids)
    emit(f'Marks {side}', group, part, 'Marks', 30, facing=(out, 0, 0))

    # Cheeks and pin, on the cup and so tilted with it.
    cup = 'Right cup' if side == 'R' else 'Left cup'
    for which, s in (('front', -1), ('back', 1)):
        part = Part()
        n = 120
        ang = np.linspace(0, math.pi, 61)
        r = 4.05
        dome = np.stack([HX + r * np.cos(ang), HZ + r * np.sin(ang)], -1)
        low = HZ - 7.6
        skirt = np.linspace(HZ, low, 16)[1:]
        q = np.vstack([np.stack([np.full(15, HX + r), skirt], -1)[::-1], dome, np.stack([np.full(15, HX - r), skirt], -1)])
        base = np.linspace(HX - r, HX + r, 10)[1:-1]
        q = np.vstack([q, np.stack([base, np.full(8, low)], -1)])
        c = np.array([HX, HZ])
        away = np.array([HX, HZ - 1.5])
        y0, y1 = HALF + 0.22, HALF + 3.9
        rows = []
        for e, y in ((0.5, y0), (0.15, y0 + 0.13), (0.0, y0 + 0.45), (0.0, y1 - 0.8), (0.1, y1 - 0.4), (0.35, y1 - 0.12), (0.75, y1)):
            v = q - away
            inset = q - v / np.linalg.norm(v, axis=1, keepdims=True) * e
            rows.append((inset, y))
        ang = np.arctan2(q[:, 1] - HZ, q[:, 0] - HX)
        for rad, y in ((2.35, y1), (2.22, y1 - 0.05), (2.15, y1 - 0.18), (2.15, y1 - 1.4)):
            rows.append((c + rad * np.stack([np.cos(ang), np.sin(ang)], -1), y))
        part.loft([np.stack([p[:, 0], np.full(len(p), HY + s * y), p[:, 1]], -1) for p, y in rows], start=True, end=True)
        emit(f'Hinge cheek {side} {which}', cup, placed(part, side), 'Bracket', 32)
        # The pin's head, with its hexagon socket.
        part = Part()
        ang = np.arange(96) / 96 * TAU
        circle = np.stack([np.cos(ang), np.sin(ang)], -1)
        hexagon = 0.8 / np.cos((ang + math.pi / 6) % (math.pi / 3) - math.pi / 6)
        rows = [(2.02, y1 - 1.3), (2.02, y1 - 0.38), (1.88, y1 - 0.24), (1.1, y1 - 0.2)]
        rings = [(c + rad * circle, y) for rad, y in rows]
        rings += [(c + (hexagon * k)[:, None] * circle, y) for k, y in ((1.08, y1 - 0.2), (1.0, y1 - 0.28), (1.0, y1 - 1.2))]
        part.loft([np.stack([p[:, 0], np.full(96, HY + s * y), p[:, 1]], -1) for p, y in rings], start=True, end=True)
        emit(f'Hinge pin {side} {which}', cup, placed(part, side), 'Pin', 28)

    # L and R inside the band, for whoever puts them on.
    s0 = 13.0 if side == 'R' else SPAN - 13.0
    up = 1 if side == 'R' else -1
    letters(f'Mark {side}', 'Headband', side, 5.6,
            lambda x, y: band(s0 + up * y, -out * x, -half_height(s0 + up * y) - 0.015),
            'Print', (-out, 0, 0))

# ---- the pad under the crown ----------------------------------------------------------------
PAD, HEM, SEWN, CORNER = 80.0, 3.1, 2.05, 7.5
MID = SPAN / 2


def pad_width(s):
    return half_width(s) - 1.1


def plan(s, y):
    """How far in from the pad's edge, its corners rounded."""
    hw = pad_width(s)
    qx, qy = np.abs(s - MID) - (PAD - CORNER), np.abs(y) - (hw - CORNER)
    return -(np.hypot(np.maximum(qx, 0), np.maximum(qy, 0)) + np.minimum(np.maximum(qx, qy), 0) - CORNER)


def under(s, y):
    """The pad's underside: a hem, the seam, and the cushion between."""
    e = plan(s, y)
    hw = pad_width(s)
    hem = 2.0 * np.sqrt(np.clip(1 - (1 - np.clip(e / 1.1, 0, 1)) ** 2, 0, 1))
    full = np.clip((e - HEM) / (hw - HEM), 0, 1)
    pillow = 7.6 * smooth(PAD, PAD - 46, np.abs(s - MID)) + 1.6
    o = hem + pillow * np.sqrt(np.clip(1 - (1 - full) ** 2, 0, 1)) * (e > HEM)
    o = o - 0.55 * np.exp(-((e - HEM) / 0.4) ** 2)
    along = np.where(np.abs(s - MID) > PAD - CORNER, y, s)
    o = o + (0.07 * np.cos(TAU * along / PITCH) - 0.10) * np.exp(-((e - SEWN) / 0.55) ** 2)
    o = o + 0.10 * np.cos(TAU * along / PITCH) * np.exp(-((e - HEM - 0.9) / 1.2) ** 2) * (e > HEM)
    deep = smooth(HEM + 0.6, HEM + 5.0, e)
    o = o - 0.42 * deep * creases(s + 1.3 * np.sin(y / 7.0), y / 9.0, 2 * PAD, 7, 17, 91, 0.8)
    o = o + 0.12 * deep * waves(s, 2 * PAD, 3, 9, 95)
    return half_height(s) + np.maximum(o, 0.0)


PITCH = 3.4
part = Part()
q = np.linspace(-1, 1, 341)
stations = MID + PAD * np.concatenate([[-1, -0.9985, -0.996, -0.992], q[2:-2], [0.992, 0.996, 0.9985, 1]])
across = np.sin(np.linspace(-math.pi / 2, math.pi / 2, 73)) * 0.55 + np.linspace(-1, 1, 73) * 0.45
rows = []
for s in stations:
    corner = max(abs(s - MID) - (PAD - CORNER), 0.0)
    hw = float(pad_width(s)) - CORNER + math.sqrt(max(CORNER ** 2 - corner ** 2, 0.0))
    y = across * hw
    bottom = band(s, y, -under(np.full_like(y, s), y))
    y2 = across[::-1][6:-6:6] * hw
    lid = band(s, y2, -0.45 * float(half_height(s)))
    rows.append(np.vstack([bottom, lid]))
part.loft(rows, start=True, end=True)
emit('Pad', 'Headband', part, 'Leather', 70)

# Its stitches: thread lying in the seam, each dipping in at its ends.
straight = PAD - CORNER
line = []
for s in np.linspace(MID - straight, MID + straight, 600):
    line.append((s, float(pad_width(s)) - SEWN))
for a in np.linspace(math.pi / 2, 0, 40)[1:]:
    line.append((MID + straight + (CORNER - SEWN) * math.cos(a), float(pad_width(MID + straight)) - CORNER + (CORNER - SEWN) * math.sin(a)))
line = np.array(line)
line = np.vstack([line, (line * (1, -1))[::-1]])
line = np.vstack([line, np.stack([2 * MID - line[:, 0], -line[:, 1]], -1)[(np.abs(line[:, 0] - MID) >= straight) & (line[:, 0] > MID)]])
seam = Curve(line, closed=True)
count = round(seam.length / PITCH)
part = Part()
rng = np.random.default_rng(3)
for i in range(count):
    s = np.linspace(-1.28, 1.28, 9) + i * seam.length / count
    p, t = seam.at(s), seam.tangent(s)
    skew = rng.normal(0, 0.03) + 0.06
    k = np.linspace(-1, 1, 9)
    side_step = np.stack([-t[:, 1], t[:, 0]], -1)
    p = p + side_step * (skew * k)[:, None]
    lift = 0.20 - 0.75 * np.abs(k) ** 3.5
    rad = 0.30 * np.sqrt(np.clip(1 - np.abs(k) ** 6 * 0.75, 0, 1))
    rows = []
    for j in range(9):
        a = np.arange(10) / 10 * TAU
        y = p[j, 1] + side_step[j, 1] * rad[j] * np.cos(a)
        ss = p[j, 0] + side_step[j, 0] * rad[j] * np.cos(a)
        o = float(half_height(p[j, 0])) + 2.0 + lift[j] + rad[j] * np.sin(a)
        rows.append(band(ss, y, -o))
    part.loft(rows, start=True, end=True)
emit('Stitching', 'Headband', part, 'Thread', 60)

# ---- out ---------------------------------------------------------------------------------------
everything = np.concatenate([np.array([v.co for v in mesh.vertices]) for _, _, mesh, _ in PARTS])
low, high = everything.min(0), everything.max(0)
print(f'{high[0] - low[0]:.0f} mm wide, {high[2] - low[2]:.0f} mm tall, {high[1] - low[1]:.0f} mm deep, '
      f'{sum(len(p.vertices) - 2 for _, _, m, _ in PARTS for p in m.polygons):,} triangles in {len(PARTS)} parts')
top = bpy.data.objects.new('OVRA headphones', None)
scene.collection.objects.link(top)
GROUPS = {}
for name in ('Headband', 'Right arm', 'Right cup', 'Left arm', 'Left cup'):
    GROUPS[name] = bpy.data.objects.new(name + ' assembly' if name == 'Headband' else name, None)
    GROUPS[name].parent = top
    scene.collection.objects.link(GROUPS[name])
for name, group, mesh, frame in PARTS:
    mesh.transform(Matrix.Translation((0, 0, -low[2])))
    mesh.transform(Matrix.Scale(0.001, 4))
    ob = bpy.data.objects.new(name, mesh)
    scene.collection.objects.link(ob)
    ob.parent = GROUPS[group]
    if frame:
        axes = Matrix(frame).transposed().to_4x4()          # its columns: the part's own X, Y and Z
        mesh.transform(axes.inverted())
        ob.matrix_local = axes
bpy.ops.export_scene.gltf(filepath=OUT, export_format='GLB', export_yup=True, export_normals=True,
                          export_materials='EXPORT')
print('wrote', OUT)
