"""The sample scenes that ship with Tequila (assets/samples): the
headphones and the perfume bottle, dressed in the library's materials, and
the palma P10 handheld in its own; all lit low-key, as the "After dark"
stills were. Each is saved as a project with its preview inside, and
rendered once at full size to look at.

    blender -b --factory-startup --python headphones.py -- MODELS/headphones.glb
    blender -b --factory-startup --python bottle.py -- MODELS/bottle.glb
    copy models/palma-p10.glb and models/palma-p10.textures into MODELS
    python make_samples.py MODELS OUT [samples] [name,name...]

The command-line renderer is TEQUILA_CLI, or this checkout's release build;
Cycles is where TEQUILA_CYCLES says. The headphones and the palma render in
Cycles, the bottle - glass with a liquid inside - in Tequila's own renderer.
"""
import json
import math
import os
import shutil
import sys
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
sys.path.insert(0, str(REPO / 'python'))
sys.path.insert(0, str(HERE))
from palma import dress  # noqa: E402
from studio import Studio, around, light, orbit, seamless, session  # noqa: E402

EXE = '.exe' if os.name == 'nt' else ''
CLI = os.environ.get('TEQUILA_CLI') or str(REPO / 'target' / 'release' / f'tequila{EXE}')


# The stills' backdrops measured a fifth as bright as these colours show
# today, which renders a gradient's colours as given: scaled to look as they
# did.
DIM = 0.22


def black(view, glow, spread):
    """A near-black seamless with a faint glow straight behind the product."""
    glow = tuple(v * DIM for v in glow)
    return seamless(view, 1.0, [(0.0, glow), (spread, tuple(v * 0.25 for v in glow)), (1.0, (0.0, 0.0, 0.0))])


def finer(preset, by, depth):
    """A library material's nodes, its pattern `by` times as fine and its
    relief `depth` times as deep."""
    graph = json.loads((REPO / 'assets' / 'library' / 'standard' / f'{preset}.json').read_text(encoding='utf-8'))['graph']
    for node in graph['nodes']:
        if node.get('type') in ('noise_texture', 'voronoi_texture'):
            for x in node['literals']:
                if x['socket'] == 'input:2':
                    x['value']['float'] *= by
        elif node.get('type') == 'vector_math':
            for x in node['literals']:
                if 'vector' in x['value']:
                    x['value']['vector'] = [v / by for v in x['value']['vector']]
        elif node['kind'] == 'bump':
            node['depth'] *= depth
    return graph


def headphones(c, s, models):
    c.import_model(str(models / 'headphones.glb'))
    m = s.materials()
    # What is made of what, before the library's materials take their place.
    made_of = {name: [p.id for p in c.parts() if p.material == i] for name, i in m.items()}

    def library(preset, *names):
        for name in names:
            c.library.apply(preset, *made_of[name])
        return next(x for x in c.query('materials')['materials'] if x['name'] == preset)

    def set_(material, **params):
        for k, v in params.items():
            c.apply('material.set_parameter', material=material, parameter=k, value=v)

    def kind(name, type_, **params):
        c.apply('material.set_type', material=m[name], type=type_)
        set_(m[name], **params)

    # The midnight colourway: black on black, told apart by what each part is
    # made of - soft-touch, leather, anodised and polished metal, steel.
    library('Soft Touch Black', 'Shell', 'Button')
    library('Aluminium Anodised Black', 'Plate')
    library('Plastic Satin Black', 'Housing', 'Inner band', 'Port plastic')
    library('Gunmetal', 'Ring', 'Bracket', 'Collar')
    library('Black Nickel', 'Bezel')
    library('Grille Cloth Black', 'Cloth')
    library('Stainless Polished', 'Pin', 'Port metal', 'Name')
    library('Gold Polished', 'Contacts')
    set_(library('Stainless Hairline', 'Steel')['id'], base_color=[0.5, 0.505, 0.515])
    set_(library('Thread Bonded Black', 'Thread')['id'], base_color=[0.09, 0.09, 0.093])
    set_(library('Wire Mesh Nickel Fine', 'Mesh')['id'], base_color=[0.12, 0.12, 0.125])
    # Protein leather: the leatherette's grain, half the size and shallower.
    leather = library('Leatherette Black', 'Leather')
    c.apply('material.set_graph', material=leather['id'],
            definition=dict(leather['definition'], graph=finer('leatherette_black', 1.9, 0.6)))
    kind('Light', 'plastic', base_color=[0.75, 0.75, 0.75], specular_roughness=0.25)
    kind('Print', 'plastic', base_color=[0.22, 0.22, 0.225], specular_roughness=0.55)
    kind('Marks', 'plastic', base_color=[0.015, 0.015, 0.015], specular_roughness=0.5)
    c.apply('lighting.set_preset', preset='Product')

    target = [0.0, 0.098, 0.0]
    eye, view = orbit(target, 30, 6, 0.98)
    pins = [black(view, (0.15, 0.15, 0.156), 0.26),
            # Drawn by its edges, from behind to either side and above.
            light('Rim left', around(-138, 16), (0.20, 1.3), 24.0, softness=0.6),
            light('Rim right', around(150, 12), (0.7, 1.4), 2.2, softness=1.0),
            light('Edge right', around(114, 26), (0.22, 1.3), 24.0, softness=0.8),
            light('Overhead', around(205, 60), (1.7, 0.7), 11.0, softness=0.8),
            # And in front, enough to see what it is made of.
            light('Key', around(-48, 20), (0.40, 1.3), 10.0, softness=0.8),
            light('Fill', around(40, 30), (1.6, 1.2), 0.9, softness=1.0),
            light('Bounce', around(10, -32), (1.8, 0.7), 2.2, softness=1.0)]
    # Close-ups to look round by: what each looks at, from where, and its lens.
    cameras = {'Hinge': ([0.079, 0.118, 0.0], 45, 12, 0.24, 85), 'Cushion': ([-0.05, 0.05, 0.01], 45, 12, 0.33, 85),
               'Cup': ([0.075, 0.045, 0.01], 40, 2, 0.33, 85), 'Controls': ([0.074, 0.028, 0.03], 22, 4, 0.16, 100)}
    return dict(engine='cycles-gpu', target=target, eye=eye, focal=80, pins=pins, reflections=0.35, exposure=0.0,
                style=dict(display_transform='Camera', glare=0.25), cameras=cameras,
                floor=dict(ground_reflection_blur=0.12, ground_reflection_fade_distance=0.10))


def bottle(c, s, models):
    """OREN Ambre Nuit, in a beam of light: the 72 facets cut into the back of
    a block of flint and the lens on its front throw a ring on the table, a
    dash for every facet and a rainbow at its far end, and the facets throw
    a fan behind it."""
    c.import_model(str(models / 'bottle.glb'))
    m = s.materials()
    gold = {'n': [0.18, 0.42, 1.37], 'k': [3.42, 2.35, 1.77]}

    def kind(name, type_, **params):
        # A type keeps what carries over, the model's roughness with it.
        c.apply('material.set_type', material=m[name], type=type_)
        for k, v in params.items():
            c.apply('material.set_parameter', material=m[name], parameter=k, value=v)

    # Dense flint, the glass of prisms (Glass Optical Flint's numbers, clear).
    kind('Glass', 'glass_solid', specular_roughness=0.0, specular_ior=1.785, transmission_dispersion_abbe=25.7, medium_priority=2.0,
         transmission_color=[0.97, 0.98, 0.97], transmission_depth=0.25)
    kind('Liquid', 'liquid', specular_roughness=0.0, specular_ior=1.36, medium_priority=1.0,
         transmission_color=[0.95, 0.58, 0.18], transmission_depth=0.030)
    for part, rough in (('Ring', 0.05), ('Collar', 0.07), ('Actuator', 0.09), ('Cap', 0.06), ('Plate', 0.45)):
        kind(part, 'metal', metal_ior=gold, specular_roughness=rough)
    kind('Print', 'plastic', base_color=[0.012, 0.009, 0.008], specular_roughness=0.4)
    kind('Onyx', 'plastic', base_color=[0.0003, 0.0003, 0.0004], specular_roughness=0.02, specular_ior=1.54)
    kind('Pump', 'plastic', base_color=[0.82, 0.82, 0.80], specular_roughness=0.25)
    # Of a fluoropolymer whose index is the perfume's own, as the good ones
    # have it: in the perfume it all but goes.
    kind('Dip tube', 'plastic_transparent', specular_ior=1.36, specular_roughness=0.0)
    c.apply('lighting.set_preset', preset='Product')
    # Through the crystal, the hollow and the dip tube's four walls.
    lighting = c.context()['document']['lighting']['custom']
    lighting.update(max_bounces=16, max_transmission_bounces=24, caustics=True)
    c.apply('lighting.set_custom', config=lighting)

    target = [0.020, 0.033, 0.026]
    eye, view = orbit(target, -24, 21, 0.83)
    # The table, by how far down one looks: the same from every side, and
    # black where it would meet the horizon.
    table = [((59 + 19 * i / 12) / 180, (0.10 * (1 + math.cos(math.pi * i / 12)),) * 3) for i in range(13)]
    table = dict(seamless(view, 1.0, [(0.0, (0.2, 0.2, 0.2)), *table, (1.0, (0.0, 0.0, 0.0))]), name='Table', direction=[0.0, -1.0, 0.0])
    # The room itself is dark: what is not one of these lights is black, so
    # the gold is drawn by its highlights and the crystal by its edges.
    dark = dict(seamless(view, 1.0, [(0.0, (0.030, 0.029, 0.028)), (1.0, (0.030, 0.029, 0.028))]),
                name='Dark room', lighting=True, show_in_background=False)
    warm = (1.0, 0.95, 0.87)
    pins = [dark, table,
            light('Glow', around(156, 0), (0.9, 0.36), 6.5, softness=1.0, color=(1.0, 0.72, 0.38), shape='ellipse'),
            light('Rim left', around(-122, -4), (0.16, 1.6), 10.0, softness=0.6),
            light('Rim right', around(96, -4), (0.20, 1.6), 10.0, softness=0.6),
            light('Strip', around(-76, -4), (0.16, 1.6), 11.0, softness=0.8, color=warm),
            light('Edge', around(38, -4), (0.12, 1.6), 8.0, softness=0.6),
            light('Key', around(-4, 46), (0.9, 0.5), 7.0, softness=0.8, color=warm)]
    # The beam, from behind and above, square to the facets: a 4 mm lamp
    # behind a grid, which keeps it off the table further out, where the
    # facets throw their fan. Not a spotlight, whose outline in the view is
    # its cone, across the picture; this one's is where it stands, outside.
    # An area light shines the way a spotlight has its back to.
    aim = [0.005, 0.020, 0.050]
    at = orbit(aim, 186, 36, 1.5)[0]
    beam = dict(name='Beam', shape='Disc', at=at, towards=[2 * p - q for p, q in zip(at, aim)], amount=205000.0, unit='nits',
                width=0.004, height=0.004, spread_degrees=15.0, color=[1.0, 0.96, 0.90])
    # Close-ups to look round by: the light on the table, the crystal, the cap.
    cameras = {'Light': ([0.014, 0.0, 0.072], -24, 42, 0.46, 85), 'Crystal': ([0.0, 0.048, 0.018], -32, 12, 0.30, 85),
               'Cap': ([0.0, 0.086, 0.0], -24, 24, 0.28, 85)}
    return dict(engine='tequila-gpu', target=target, eye=eye, focal=85, pins=pins, lamps=[beam], reflections=0.03, exposure=0.0,
                style=dict(display_transform='Camera', glare=0.25, vignette=0.9), cameras=cameras, floor=dict(ground_reflection_blur=0.15))


def palma(c, s, models):
    """The palma P10, a handheld designed for Tequila (models/palma-p10.glb),
    in the materials of palma.py, on a graphite stage: two tall lights behind
    it give the clear shell a bright edge on both sides, and one from above
    and in front shows the boards inside."""
    c.import_model(str(models / 'palma-p10.glb'))
    dress(c, models)
    c.apply('lighting.set_preset', preset='Product')
    # A path in and out again crosses eight walls of clear plastic.
    lighting = c.context()['document']['lighting']['custom']
    lighting.update(max_bounces=16, max_transmission_bounces=24)
    c.apply('lighting.set_custom', config=lighting)

    azimuth = 24
    target = [0.0, 0.0725, 0.0]
    eye, view = orbit(target, azimuth, 9, 0.8)
    # A glow on the set right behind it, gone twenty degrees to either side.
    glow = [(i / 100, (0.06 * math.exp(-(i / 4.5) ** 2),) * 3) for i in range(13)]
    pins = [seamless(view, 1.0, glow + [(1.0, (0.0, 0.0, 0.0))]),
            light('Rim left', around(azimuth - 145, 22), (0.3, 0.8), 55.0, softness=0.3),
            light('Rim right', around(azimuth + 148, 22), (0.3, 0.8), 55.0, softness=0.3),
            light('Strip', around(azimuth + 80, 14), (0.15, 1.0), 16.0, softness=0.4, color=(0.91, 0.95, 1.0)),
            light('Key', around(azimuth - 62, 50), (0.42, 0.42), 34.0, softness=0.5, color=(1.0, 0.97, 0.89)),
            light('Top', around(azimuth + 180, 78), (0.9, 0.55), 6.0, softness=0.5),
            light('Glow', around(azimuth + 180, 30), (1.0, 0.3), 12.0, softness=0.8)]
    return dict(engine='cycles-gpu', target=target, eye=eye, focal=80, pins=pins, reflections=0.2, exposure=0.0,
                style=dict(display_transform='AgX', contrast=1.35, saturation=1.15, bloom=0.05),
                textures='palma P10.textures')


def ship(project, folder=None):
    """A project notes where its model was imported from, which is nobody
    else's business: only the file's name is kept. And it saves its textures
    where they were found. A shipped sample keeps them in a `folder` beside
    it, named relative to it, which Tequila resolves against wherever the
    project is opened from."""
    with zipfile.ZipFile(project) as archive:
        entries = [(info, archive.read(info.filename)) for info in archive.infolist()]
    scene = json.loads(dict((info.filename, data) for info, data in entries)['scene.json'])
    for node in scene['tree']:
        source = node.get('metadata', {}).get('Source file')
        if source:
            node['metadata']['Source file'] = source.replace('\\', '/').rsplit('/', 1)[-1]
    if folder:
        target = project.parent / folder
        if target.exists():
            shutil.rmtree(target)
        target.mkdir()
        for texture in scene.get('textures', []):
            source = Path(texture['path'])
            shutil.copyfile(source, target / source.name)
            texture['path'] = f'{folder}/{source.name}'
    with zipfile.ZipFile(project, 'w') as archive:
        for info, data in entries:
            if info.filename == 'scene.json':
                data = (json.dumps(scene, indent=2) + '\n').encode('utf-8')
            archive.writestr(info, data)


def main():
    models, out = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    samples = int(sys.argv[3]) if len(sys.argv) > 3 else 512
    only = set(sys.argv[4].split(',')) if len(sys.argv) > 4 else None
    out.mkdir(parents=True, exist_ok=True)
    for name, build, engine in (('Headphones', headphones, 'cycles'), ('Perfume bottle', bottle, 'tequila'),
                                ('palma P10', palma, 'cycles')):
        if only and name not in only:
            continue
        with session(CLI, engine) as c:
            s = Studio(c)
            s.clear()
            look = build(c, s, models)
            s.environment(look['pins'], brightness=1.0, reflections=look['reflections'], ground_size=3.0)
            for lamp in look.get('lamps', []):
                s.lamp(**lamp)
            for parameter, value in look.get('floor', {}).items():
                c.apply('environment.set_parameter', parameter=parameter, value=value)
            s.grade(exposure=look['exposure'], **look.get('style', {}))
            s.opaque()
            c.look(frm=look['eye'], at=look['target'], focal_length=look['focal'])
            if look.get('cameras'):
                hero = c.context()['document']['cameras'][0]
                c.apply('camera.rename', index=0, name='Hero')
                for i, (camera, (at, azimuth, elevation, distance, focal)) in enumerate(look['cameras'].items(), 1):
                    c.apply('camera.add', camera=dict(hero, name=camera))
                    c.apply('camera.select', index=i)
                    c.look(frm=orbit(at, azimuth, elevation, distance)[0], at=at, focal_length=focal)
                c.apply('camera.select', index=0)
            render = c.context()['document']['render']
            render.update({'engine': look['engine'], 'resolution': [1920, 1080], 'max_samples': samples, 'denoise': True})
            c.apply('render.set_settings', render=render)
            project, hero, preview = out / f'{name}.tequila', out / f'{name}.png', out / f'{name} preview.png'
            for path in (project, hero, preview):
                if path.exists():
                    path.unlink()
            # The picture the start screen shows.
            c.render(str(preview), width=512, height=288, samples=max(64, samples // 4))
            c.save(str(project))
            result = c.render(str(hero), width=1920, height=1080, samples=samples)
            print(f'{name}: {result["seconds"]:.0f} s', flush=True)
        # Saved from a script, a project has no picture of its own: the
        # preview goes in as the application puts one (docs/file-format.md).
        with zipfile.ZipFile(project, 'a', compression=zipfile.ZIP_STORED) as archive:
            archive.writestr('preview.png', preview.read_bytes())
        ship(project, look.get('textures'))
        print(f'{name}: {project.stat().st_size / 1e6:.1f} MB', flush=True)


if __name__ == '__main__':
    main()
