"""The palma P10's materials, every one made here: a clear lime shell over the
boards, a rubber grip, satin keys, spun steel, and the boards' own copper,
solder, chips and labels. make_samples.py puts them on the model's parts.

The pictures that carry its prints are in models/palma-p10.textures: the
white print and the tint round it on the shell's front, the marks pressed
into its back, the letters on the keys, the board, and the screen's game.
"""
from pathlib import Path

TEXTURES = 'palma-p10.textures'


def noise(param, size, low=None, high=None, depth=None, octaves=4):
    """A soft pattern `size` metres across: `param` between two values, or,
    for a bump, `depth` metres deep."""
    pattern = {'param': param, 'procedural': {'kind': 'noise', 'octaves': octaves}, 'size': size}
    return {**pattern, **({'range': [low, high]} if depth is None else {'depth': depth})}


def moulded(size, depth):
    """The fine texture a mould leaves."""
    return noise('bump', size, depth=depth)


# Polycarbonate, tinted where the light goes in: by depth, its many edges went
# a dark emerald.
LIME = '#c8f468'
CLEAR = dict(type='plastic_transparent', specular_ior=1.585, transmission_weight=1.0, transmission_color=LIME,
             transmission_depth=0.0, base_color='#f4f6f0', specular_roughness=0.02)
KEY = dict(type='plastic', specular_ior=1.5, specular_roughness=0.38,
           patterns=[noise('specular_roughness', 0.006, 0.33, 0.44), moulded(0.00022, 0.0000035)])
STEEL = dict(type='metal', base_color='#c9ccd0', specular_roughness=0.24,
             patterns=[noise('specular_roughness', 0.003, 0.18, 0.32)])


def plain(colour, roughness, **more):
    return dict(type='plastic', base_color=colour, specular_roughness=roughness, **more)


def metal(colour, roughness, **more):
    return dict(type='metal', base_color=colour, specular_roughness=roughness, **more)


# A material's name, its recipe, the parts that wear it, and its pictures.
MATERIALS = [
    ('Clear lime, front', CLEAR, ['Front shell'],
     {'transmission_color': 'front tint', 'transmission_weight': 'front print', 'specular_roughness': 'front roughness'}),
    ('Clear lime, back', CLEAR, ['Rear shell'],
     {'specular_roughness': 'rear roughness', 'bump': 'rear logo height'}),
    ('Clear lime, frosted', dict(CLEAR, specular_roughness=0.12, transmission_color='#d2f4a0'), ['Inner frame'], {}),
    ('Rubber', plain('#0c0d0d', 0.5, specular_ior=1.5, specular_weight=0.5,
                     patterns=[noise('specular_roughness', 0.018, 0.44, 0.56)]),
     ['Rubber grip'], {'bump': 'grip height'}),
    ('Keys, front', dict(KEY, base_color='#2a2c2e'),
     ['D-pad', 'Button X', 'Button Y', 'Button A', 'Button B', 'Select', 'Start'], {'base_color': 'front keys'}),
    ('Keys, back', dict(KEY, base_color='#2a2c2e'), ['L1', 'L2', 'R1', 'R2'], {'base_color': 'rear keys'}),
    ('Keys, plain', dict(KEY, base_color='#26282a'), ['Card flap'], {}),
    ('Orange', dict(KEY, base_color='#d85a00', specular_roughness=0.36), ['Home', 'Power button'], {}),
    # The Solid view shows no picture that glows, only the colour under it:
    # a screen that is off, where white was a blank slab.
    ('Screen', plain('#050506', 0.03, specular_ior=1.45, emission_luminance=1.8, emission_color='#0a2229'), ['Screen glass'],
     {'emission_color': 'screen'}),
    ('Status light', plain('#fff3d8', 0.3, emission_color='#ffd89a', emission_luminance=3.0), ['Status light'], {}),
    ('Steel', STEEL, ['Wheel', 'Wheel axle', 'Wheel cap', 'Steel parts', 'Speaker magnet']
     + [f'Screw {i}' for i in range(1, 5)] + [f'Board screw {i}' for i in range(1, 9)], {}),
    ('Brass', metal('#e6c47a', 0.24), [f'Brass insert {i}' for i in range(1, 5)], {}),
    ('Silicone', plain('#e9ecec', 0.5, subsurface_weight=0.5, subsurface_color='#eef2f2',
                       subsurface_radius=[0.0016, 0.0016, 0.0016]),
     ['D-pad silicone', 'Buttons silicone', 'Menu silicone'], {}),
    # The board: green mask over copper, bare gold where it is soldered.
    ('Circuit board', plain('#0f2c1e', 0.36, coat_weight=0.12, coat_roughness=0.2), ['Circuit board'],
     {'base_color': 'board', 'base_metalness': 'board metal', 'specular_roughness': 'board roughness'}),
    ('Shield cans', metal('#d6d3c8', 0.3, patterns=[noise('specular_roughness', 0.004, 0.24, 0.38),
                                                    noise('bump', 0.006, depth=0.00002, octaves=2)]), ['Shield cans'], {}),
    ('Dark openings', plain('#08090a', 0.6), ['Shield vents', 'Jack insulator'], {}),
    ('Gold', metal('#f0c667', 0.2), ['Gold contacts', 'Port contacts'], {}),
    ('Nickel', metal('#d8d4ca', 0.2), ['USB-C shell', 'Headphone jack'], {}),
    ('Port tongue', plain('#121214', 0.4), ['USB-C tongue'], {}),
    ('Chips', plain('#1b1c1e', 0.48, patterns=[moulded(0.00015, 0.000006)]), ['Chips', 'Screen chip'], {}),
    ('Laser marks', plain('#b9bcc0', 0.6), ['Chip dots', 'Chip markings'], {}),
    ('Dark marks', plain('#3b3d40', 0.6), ['Dark markings'], {}),
    ('Solder', metal('#dfe2e4', 0.26), ['Solder'], {}),
    ('Ferrite', plain('#3b3e42', 0.45), ['Inductors'], {}),
    ('Connectors', plain('#eeeadd', 0.45), ['Connectors'], {}),
    ('Flex circuit', plain('#c9761a', 0.3, coat_weight=0.4, coat_roughness=0.1),
     ['Flex circuits', 'Screen flex', 'Battery tape'], {}),
    ('Ceramic', plain('#a98355', 0.4), ['Capacitors'], {}),
    ('Resistors', plain('#17181a', 0.4), ['Resistors'], {}),
    ('Alumina', plain('#d8d4c8', 0.5), ['Resistor bases'], {}),
    ('Tantalum', plain('#e0a62e', 0.45), ['Tantalum capacitors'], {}),
    ('Tantalum stripe', plain('#5a3414', 0.5), ['Tantalum stripes'], {}),
    ('Battery pouch', metal('#d9dde0', 0.3, patterns=[noise('specular_roughness', 0.005, 0.24, 0.4),
                                                      noise('bump', 0.009, depth=0.00005, octaves=3)]), ['Battery'], {}),
    ('Battery ink', plain('#1b1d1f', 0.5), ['Battery print'], {}),
    ('Battery stripe', plain('#f0540f', 0.4), ['Battery stripe'], {}),
    ('Wire, red', plain('#c8201c', 0.35), ['Battery wire red', 'Speaker wire red'], {}),
    ('Wire, black', plain('#151517', 0.35), ['Battery wire black', 'Speaker wire black', 'Antenna cable'], {}),
    ('Wire, white', plain('#e9e7e2', 0.35), ['Battery wire white'], {}),
    ('Screen tray', metal('#b9bcc0', 0.36), ['Screen tray'], {}),
    ('Screen panel', plain('#0a0a0c', 0.2), ['Screen panel'], {}),
    ('Label', plain('#ecebe6', 0.6), ['Screen label'], {}),
    ('Label ink', plain('#1a1a1c', 0.5), ['Label text', 'Label barcode'], {}),
    ('Speaker', plain('#1a1b1d', 0.45), ['Speaker'], {}),
    ('Speaker cone', plain('#2a2b2e', 0.7), ['Speaker cone'], {}),
]

# The height a full black to white of a height picture stands for, in metres.
DEPTH = {'rear logo height': 0.0003, 'grip height': 0.00036}


def dress(c, models):
    """Make the materials, and put each on its parts."""
    pictures = Path(models) / TEXTURES
    nodes = {n['name']: n['id'] for n in c.query('nodes')['nodes'] if n['kind'] == 'part'}
    worn = [part for _, _, parts, _ in MATERIALS for part in parts]
    bare, missing = sorted(set(nodes) - set(worn)), sorted(set(worn) - set(nodes))
    if bare or missing or len(worn) != len(set(worn)):
        raise SystemExit(f'the palma: no material for {bare}, no part for {missing}')
    for name, recipe, parts, maps in MATERIALS:
        material = c.recipes.create({'name': name, **recipe}, *[nodes[p] for p in parts])
        for param, picture in maps.items():
            path = str(pictures / f'palma-p10 {picture}.png')
            kind = dict(role='color') if param.endswith('_color') else dict(
                role='height' if param == 'bump' else 'scalar', color_space='raw')
            c.apply('material.set_texture', material=material, param=param, path=path, **kind)
            if param == 'bump':
                bump = next(n['id'] for n in c.graph('read', material)['nodes'] if n['node'] == 'bump')
                c.graph('set', material, node=bump, fields={'depth': DEPTH[picture]})
