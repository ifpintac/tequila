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
    c.import_model(str(models / 'bottle.glb'))
    m = s.materials()
    gold = {'n': [0.15, 0.30, 1.0], 'k': [4.32, 2.746, 2.555]}

    def set_(name, parameter, value):
        c.apply('material.set_parameter', material=m[name], parameter=parameter, value=value)

    c.apply('material.set_type', material=m['Glass'], type='glass_solid')
    # A type keeps what carries over, the model's roughness with it: clear,
    # polished glass and a still liquid are smooth.
    set_('Glass', 'specular_roughness', 0.0)
    set_('Glass', 'specular_ior', 1.52)
    set_('Glass', 'medium_priority', 2.0)
    # Extra-clear flint: the faintest green, seen only through the thick base.
    set_('Glass', 'transmission_color', [0.94, 0.985, 0.97])
    set_('Glass', 'transmission_depth', 0.25)
    c.apply('material.set_type', material=m['Liquid'], type='liquid')
    set_('Liquid', 'specular_roughness', 0.0)
    set_('Liquid', 'specular_ior', 1.36)
    set_('Liquid', 'medium_priority', 1.0)
    set_('Liquid', 'transmission_color', [0.86, 0.47, 0.13])
    set_('Liquid', 'transmission_depth', 0.035)
    for part, rough in (('Collar', 0.07), ('Actuator', 0.09), ('Cap', 0.06)):
        c.apply('material.set_type', material=m[part], type='metal')
        set_(part, 'metal_ior', gold)
        set_(part, 'specular_roughness', rough)
    c.apply('material.set_type', material=m['Print'], type='metal')
    set_('Print', 'metal_ior', gold)
    set_('Print', 'specular_roughness', 0.32)
    c.apply('material.set_type', material=m['Dip tube'], type='plastic_transparent')
    set_('Dip tube', 'specular_ior', 1.5)
    set_('Dip tube', 'specular_roughness', 0.12)
    c.apply('lighting.set_preset', preset='Product')

    target = [0.0, 0.052, 0.0]
    eye, view = orbit(target, 18, 4, 0.44)
    amber = (1.0, 0.62, 0.25)
    pins = [black(view, (0.06, 0.03, 0.012), 0.25),
            # The glow, hard behind: the parfum lights up from inside.
            light('Glow', (-view[0], -view[1] + 0.03, -view[2]), (0.09, 0.15), 9.0, softness=1.0, background=True,
                  color=amber, shape='ellipse'),
            light('Rim left', (-0.95, 0.12, -0.45), (0.1, 1.2), 45.0, softness=0.3),
            light('Rim right', (0.95, 0.12, -0.4), (0.1, 1.2), 38.0, softness=0.3, color=amber),
            light('Cap', (-0.3, 0.9, 0.35), (0.25, 0.2), 10.0, softness=0.5, color=(1.0, 0.93, 0.82)),
            light('Edge', (0.8, 0.25, 0.55), (0.06, 0.9), 14.0, softness=0.3)]
    # Glass with liquid inside needs Tequila's own renderer.
    return dict(engine='tequila', target=target, eye=eye, focal=58, pins=pins, reflections=0.55, exposure=-0.15)


def lantern(c, s, models):
    """The ORVEL scent lantern: a little of everything a renderer has to get
    right, in low sun, which its glass and metal throw about the floor."""
    c.import_model(str(models / 'lantern.glb'))
    m = s.materials()
    made_of = {name: [p.id for p in c.parts() if p.material == i] for name, i in m.items()}

    def set_(material, **params):
        for k, v in params.items():
            c.apply('material.set_parameter', material=material, parameter=k, value=v)

    def library(preset, *names, **params):
        for name in names:
            c.library.apply(preset, *made_of[name])
        material = next(x for x in c.query('materials')['materials'] if x['name'] == preset)
        set_(material['id'], **params)
        return material

    def kind(name, type_, **params):
        c.apply('material.set_type', material=m[name], type=type_)
        set_(m[name], **params)

    library('Glass Crystal', 'Crystal', medium_priority=2.0)
    library('Glass Amber Bottle', 'Amber glass', medium_priority=2.0, specular_roughness=0.0, transmission_color=[0.88, 0.58, 0.20], transmission_depth=0.010)
    kind('Oil', 'liquid', specular_roughness=0.0, specular_ior=1.46, medium_priority=1.0, transmission_color=[0.93, 0.74, 0.36], transmission_depth=0.03)
    library('Glass Frosted', 'Frosted glass')
    kind('Light', 'emissive', emission_color=[1.0, 0.62, 0.30], emission_luminance=5.0)
    library('Silicone Translucent', 'Silicone')
    library('Aluminium Spun', 'Aluminium', 'Deck')
    library('Stainless Polished', 'Polished', 'Steel')
    library('Stainless Brushed', 'Badge')
    library('Nickel Satin', 'Knurled')
    library('Speaker Fabric Grey Melange', 'Fabric')
    library('Rubber Black', 'Rubber', 'Washer')
    library('Plastic Satin Black', 'Plate', 'Port plastic')
    library('Leather Cognac', 'Leather')
    library('Gold Polished', 'Contacts')
    library('Nickel Plated Satin', 'Port metal')
    kind('Wick', 'diffuse', base_color=[0.78, 0.74, 0.64])
    kind('Thread', 'plastic', base_color=[0.72, 0.60, 0.40], specular_roughness=0.6)
    kind('Edge paint', 'plastic', base_color=[0.06, 0.022, 0.012], specular_roughness=0.35)
    kind('Print white', 'plastic', base_color=[0.86, 0.86, 0.84], specular_roughness=0.45)
    kind('Print dark', 'plastic', base_color=[0.02, 0.02, 0.022], specular_roughness=0.5)
    kind('Indicator', 'emissive', emission_color=[0.55, 1.0, 0.62], emission_luminance=6.0)
    c.apply('lighting.set_preset', preset='Jewelry')         # with what glass and metal throw on the floor

    # Late sun from behind, low enough that what the glass throws lies out in
    # front, on a floor dark enough to show it.
    target = [-0.070, 0.062, 0.070]
    eye, view = orbit(target, 24, 20, 1.37)
    pins = [seamless(view, 1.0, [(0.0, (0.270, 0.300, 0.318)), (0.025, (0.235, 0.262, 0.279)), (0.055, (0.125, 0.141, 0.152)), (0.10, (0.045, 0.052, 0.057)), (1.0, (0.008, 0.009, 0.010))]),
            light('Key', around(-52, 36), (0.45, 1.2), 3.0, softness=0.6),
            light('Edge', around(112, 14), (0.12, 1.4), 9.0, softness=0.3),
            light('Back', around(200, 30), (1.0, 0.5), 2.2, softness=0.7),
            light('Fill', around(30, 30), (2.0, 1.2), 0.15, softness=1.0)]
    lamps = [dict(name='Sun', shape='Sun', at=orbit([0, 0, 0], 176, 34, 1.0)[0], towards=[0, 0, 0], amount=20.0, unit='lx', angle_degrees=0.5, color=[1.0, 0.93, 0.83])]
    cameras = {'Crystal': ([0.0, 0.150, 0.0], -20, 10, 0.50, 100), 'Base': ([0.0, 0.040, 0.02], -20, 14, 0.42, 90),
               'Grip': ([0.0, 0.222, 0.0], -30, 12, 0.30, 90), 'Port': ([0.0, 0.028, -0.03], 172, 10, 0.32, 90)}
    return dict(engine='cycles-gpu', target=target, eye=eye, focal=70, pins=pins, lamps=lamps, reflections=0.05, exposure=0.0,
                style=dict(display_transform='Camera', glare=0.25), cameras=cameras, floor=dict(ground_reflection_blur=0.45, ground_reflection_fade_distance=0.10))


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
    for name, build, engine in (('Headphones', headphones, 'cycles'), ('Scent lantern', lantern, 'cycles'),
                                ('Perfume bottle', bottle, 'tequila'), ('palma P10', palma, 'cycles')):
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
