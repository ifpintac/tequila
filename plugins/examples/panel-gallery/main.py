"""Panel Gallery: every element a plugin's panel can hold, working.

Read it beside plugin.json: each @plugin.command below answers one element
there. The parts worth copying:

- plugin.set_panel(panel, id=value): a value - a label's text, a progress
  bar's fraction, a picture's file, a canvas's shapes.
- plugin.update(panel, id, **properties): anything else about one element -
  enabled, visible, a choice's options, a container's children.
- plugin.show_panel(id, title, fields, dock='right'): a whole panel laid
  out here, in code.
- values['_event']: what an element with on_change / on_click / on_select /
  on_drag did - {'from', 'kind', and 'x', 'y' on a canvas, 'row' in a table}.
"""
import json
import math
import struct
import time
import zlib

import tequila_plugin as plugin

PANEL = 'gallery'


# Layout ---------------------------------------------------------------------

for style in ('primary', 'normal', 'icon', 'danger', 'small', 'link'):
    def clicked(fs, values, style=style):
        plugin.status(f'You clicked the {style} button')
    plugin.command(f'clicked_{style}')(clicked)


# Inputs ---------------------------------------------------------------------

@plugin.command('size_changed')
def size_changed(fs, values):
    # Sent while the slider moves (it is `live`), a few times a second.
    plugin.set_panel(PANEL, size_said=f"The plugin heard {values['size']:.1f} mm")


@plugin.command('tint_changed')
def tint_changed(fs, values):
    plugin.set_panel(PANEL, tint_swatch=[{'shape': 'rect', 'rect': [0, 0, 160, 26], 'fill': values['tint'], 'radius': 6}])


@plugin.command('show_values')
def show_values(fs, values):
    shown = {k: v for k, v in values.items() if k in ('size', 'angle', 'strength', 'count', 'name', 'shadows', 'material', 'finish', 'size_class', 'tint', 'csv', 'out')}
    plugin.set_panel(PANEL, values_said=json.dumps(shown, indent=1))


# Show -----------------------------------------------------------------------

@plugin.command('job')
def job(fs, values):
    # A command runs on its own; what it sends shows at once, so a long job
    # can report as it goes.
    plugin.update(PANEL, 'job_go', enabled=False)
    plugin.update(PANEL, 'spin', visible=True, text='Warming up…')
    time.sleep(0.6)
    plugin.update(PANEL, 'spin', visible=False)
    steps = 20
    for step in range(steps + 1):
        plugin.set_panel(PANEL, job=step / steps)
        plugin.update(PANEL, 'job', text=f'Step {step} of {steps}')
        time.sleep(0.08)
    plugin.update(PANEL, 'job', text='Done')
    plugin.update(PANEL, 'job_go', enabled=True)
    plugin.status('The pretend job finished')


@plugin.command('job_reset')
def job_reset(fs, values):
    plugin.update(PANEL, 'job', value=0, text='Not started')


@plugin.command('picture_clicked')
def picture_clicked(fs, values):
    plugin.status('You clicked the picture: a gallery of renders could open each one like this')


@plugin.command('row_chosen')
def row_chosen(fs, values):
    event = values['_event']
    verb = 'Opened' if event['kind'] == 'activate' else 'Chose'
    plugin.set_panel(PANEL, row_said=f"{verb} row {event['row'] + 1}")


def _png(path, width, height, colour_at):
    """A PNG from a function of (u, v) -> (r, g, b) in 0-1: the standard
    library is enough to make a picture."""
    rows = []
    for y in range(height):
        row = bytearray([0])
        for x in range(width):
            row += bytes(max(0, min(255, int(c * 255 + 0.5))) for c in colour_at(x / (width - 1), y / (height - 1)))
        rows.append(bytes(row))

    def chunk(kind, data):
        return struct.pack('>I', len(data)) + kind + data + struct.pack('>I', zlib.crc32(kind + data) & 0xffffffff)
    header = struct.pack('>IIBBBBB', width, height, 8, 2, 0, 0, 0)
    path.write_bytes(b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', header) + chunk(b'IDAT', zlib.compress(b''.join(rows), 6)) + chunk(b'IEND', b''))


@plugin.on('panel_opened')
def opened(fs, data):
    if data.get('panel') != PANEL:
        return
    # A picture made now - rings in a colour of the moment - shown by
    # naming its file. A render or a screenshot is shown the same way.
    hue = (time.time() / 30.0) % 1.0
    base = [0.5 + 0.5 * math.cos(math.tau * (hue + k / 3)) for k in range(3)]

    def rings(u, v):
        d = math.hypot(u - 0.5, (v - 0.5) * 0.62)
        t = 0.5 + 0.5 * math.cos(d * 40.0)
        return [c * (0.35 + 0.65 * t) for c in base]
    made = plugin.data_folder() / 'made.png'
    _png(made, 150, 94, rings)
    plugin.set_panel(PANEL, made=str(made))


# Draw -----------------------------------------------------------------------

INKS = {'Accent': 'accent', 'Coral': '#F2735A', 'Mint': '#3DBE8B', 'Ink': 'text'}
strokes = []      # finished lines: (points, colour)
current = []      # the line being drawn


def _draw_pad():
    shapes = []
    for points, colour in strokes + ([(current, _ink())] if current else []):
        if len(points) == 1:
            shapes.append({'shape': 'circle', 'centre': points[0], 'radius': 3, 'fill': colour})
        else:
            shapes.append({'shape': 'line', 'points': points, 'width': 3, 'color': colour})
    if not shapes:
        shapes = [{'shape': 'text', 'text': 'Draw here', 'at': [200, 110], 'align': 'centre', 'size': 16, 'color': 'faint'}]
    plugin.set_panel(PANEL, pad=shapes)


_chosen_ink = ['Accent']


def _ink():
    return INKS.get(_chosen_ink[0], 'accent')


@plugin.command('pad_drag')
def pad_drag(fs, values):
    global current
    _chosen_ink[0] = values.get('ink', 'Accent')
    event = values['_event']
    point = [round(event['x'], 1), round(event['y'], 1)]
    if event['kind'] == 'press':
        current = [point]
    else:
        current.append(point)
    if event['kind'] == 'release':
        strokes.append((current, _ink()))
        current = []
    _draw_pad()


@plugin.command('pad_click')
def pad_click(fs, values):
    event = values['_event']
    _chosen_ink[0] = values.get('ink', 'Accent')
    if event['button'] == 'right':
        pad_clear(fs, values)
        return
    strokes.append(([[round(event['x'], 1), round(event['y'], 1)]], _ink()))
    _draw_pad()


@plugin.command('pad_clear')
def pad_clear(fs, values):
    global current
    strokes.clear()
    current = []
    _draw_pad()


@plugin.command('dial')
def dial(fs, values):
    event = values['_event']
    x, y = event['x'], event['y']
    if math.hypot(x, y) < 0.05:
        return
    angle = math.atan2(y, x)
    degrees = (math.degrees(-angle)) % 360
    tip = [0.8 * math.cos(angle), 0.8 * math.sin(angle)]
    ticks = []
    for k in range(12):
        a = math.tau * k / 12
        ticks.append({'shape': 'line', 'points': [[0.88 * math.cos(a), 0.88 * math.sin(a)], [0.97 * math.cos(a), 0.97 * math.sin(a)]], 'width': 1.5, 'color': 'dim'})
    plugin.set_panel(PANEL, dial=[
        {'shape': 'circle', 'centre': [0, 0], 'radius': 1, 'fill': 'card', 'stroke': 'line', 'width': 1.5},
        *ticks,
        {'shape': 'line', 'points': [[0, 0], tip], 'width': 3, 'color': 'accent'},
        {'shape': 'circle', 'centre': tip, 'radius': 0.07, 'fill': 'accent'},
        {'shape': 'circle', 'centre': [0, 0], 'radius': 0.08, 'fill': 'accent'},
    ], dial_said=f'{degrees:.0f}°')


# Live -----------------------------------------------------------------------

parts = []


@plugin.command('add_row')
def add_row(fs, values):
    names = ['Housing', 'Lid', 'Knob', 'Footswitch', 'Jack', 'Lens', 'Screw', 'Foot', 'Label', 'Door']
    parts.append(names[len(parts) % len(names)] + (f' {len(parts) // len(names) + 1}' if len(parts) >= len(names) else ''))
    _show_list()


@plugin.command('clear_rows')
def clear_rows(fs, values):
    parts.clear()
    _show_list()


def _show_list():
    # A container's children are just another property: send new ones and
    # the list is laid out again. Each new toggle starts at its default.
    if parts:
        children = [{'type': 'toggle', 'id': f'part_{i}', 'label': name, 'default': i % 2 == 0} for i, name in enumerate(parts)]
    else:
        children = [{'type': 'label', 'text': 'Nothing yet.', 'style': 'hint'}]
    plugin.update(PANEL, 'list', children=children)


@plugin.command('allow_changed')
def allow_changed(fs, values):
    on = values['allow']
    plugin.update(PANEL, 'go', enabled=on, tooltip='Ready' if on else 'Tick the box above first')


@plugin.command('go')
def go(fs, values):
    ticked = [k for k, v in values.items() if k.startswith('part_') and v]
    plugin.status(f'Go! {len(ticked)} part(s) ticked in the list')


@plugin.command('more_options')
def more_options(fs, values):
    count = len(_options) + 1
    _options.append(['One', 'Two', 'Three', 'Four', 'Five', 'Six', 'Seven', 'Eight'][min(count, 8) - 1] if count <= 8 else f'Option {count}')
    plugin.update(PANEL, 'grows', options=list(_options), value=_options[-1])


_options = ['One', 'Two']


@plugin.command('dock')
def dock(fs, values):
    # A whole panel from code: docked to the right, a table of the scene's
    # parts (or examples, when no scene answers), and a button to close it.
    rows = []
    if fs is not None:
        try:
            materials = {m.id: m.name for m in fs.materials}
            for part in fs.parts()[:400]:
                size = (part.bounds or {}).get('size') or [0, 0, 0]
                rows.append([part.name, materials.get(part.material, '—'), f'{max(size) * 1000:.0f} mm'])
        except Exception as error:   # a headless test has no window to ask
            print('could not read the scene:', error)
    if not rows:
        rows = [['Housing', 'Aluminium', '120 mm'], ['Knob', 'Steel', '18 mm'], ['Lens', 'Glass', '5 mm']]
    plugin.show_panel('built', 'Built in code', [
        {'type': 'heading', 'text': f'{len(rows)} part(s)'},
        {'type': 'label', 'text': 'This panel was laid out by main.py with plugin.show_panel(), docked to the right. Drag its edge to resize it.'},
        {'type': 'table', 'id': 'scene_parts', 'columns': ['Part', 'Material', 'Size'], 'rows': rows, 'select': 'single', 'on_select': 'pick_part', 'height': 260},
        {'type': 'label', 'id': 'picked', 'text': 'Click a part to select it in the view.', 'style': 'hint'},
        {'type': 'row', 'children': [
            {'type': 'button', 'id': 'refresh', 'label': 'Read again', 'command': 'dock', 'icon': 'refresh'},
            {'type': 'button', 'id': 'close', 'label': 'Close', 'command': 'close_dock', 'style': 'danger'},
        ]},
    ], dock='right', width=340)


@plugin.command('pick_part')
def pick_part(fs, values):
    row = values['_event']['row']
    if fs is None:
        return
    parts_now = fs.parts()[:400]
    if row < len(parts_now):
        fs.select([parts_now[row].id])
        if values['_event']['kind'] == 'activate':
            fs.frame(all=False)
        plugin.set_panel('built', picked=f'Selected {parts_now[row].name}; double-click to frame it.')


@plugin.command('close_dock')
def close_dock(fs, values):
    plugin.close_panel('built')
