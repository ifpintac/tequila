"""Shot Board: snapshots and a turntable as thumbnails, and the scene's parts
as a table, in a panel docked beside the view.

What it shows of plugin panels: a docked panel, tabs, pictures the plugin's
code made (fs.screenshot) shown and clicked, a progress bar it moves while
it works, a grid it fills, a table filtered live as the person types, and a
row it highlights when the selection changes in the view.
"""
import json
import time

import tequila_plugin as plugin

PANEL = 'board'
shots = []          # {'path', 'camera', 'taken'}
parts = []          # [(id, name, material, size)], as the table lists them
listed = []         # the ids in the table's rows, filtered


# Shots ----------------------------------------------------------------------

def _shots_file():
    return plugin.data_folder() / 'shots.json'


def _load():
    try:
        kept = json.loads(_shots_file().read_text(encoding='utf-8'))
        shots[:] = [s for s in kept if (plugin.data_folder() / 'shots' / s['file']).is_file()]
    except (OSError, ValueError, KeyError):
        shots.clear()


def _save():
    _shots_file().write_text(json.dumps(shots, indent=1), encoding='utf-8')


def _show_shots():
    folder = plugin.data_folder() / 'shots'
    if shots:
        cells = []
        for number, shot in enumerate(shots, start=1):
            cells.append({'type': 'column', 'children': [
                {'type': 'image', 'id': f'shot_{number - 1}', 'path': str(folder / shot['file']), 'width': 140, 'height': 88, 'rounding': 6,
                 'on_click': 'goto', 'tooltip': f"Shot {number} · click to go back to this camera"},
                {'type': 'label', 'text': f"{number} · {shot['taken']}", 'style': 'hint'},
            ]})
        plugin.update(PANEL, 'shots', children=cells)
    else:
        plugin.update(PANEL, 'shots', children=[{'type': 'label', 'text': 'No shots yet: take a snapshot.', 'style': 'hint'}])
    plugin.set_panel(PANEL, count=f'{len(shots)} shot(s)' if shots else '')
    plugin.update(PANEL, 'clear', enabled=bool(shots))


def _snapshot(fs, camera):
    folder = plugin.data_folder() / 'shots'
    folder.mkdir(parents=True, exist_ok=True)
    name = f'shot-{time.strftime("%Y%m%d-%H%M%S")}-{len(shots)}.png'
    fs.screenshot(str(folder / name), viewport=True)
    shots.append({'file': name, 'camera': camera, 'taken': time.strftime('%H:%M:%S')})


@plugin.command('snap')
def snap(fs, values):
    if fs is None:
        return
    _snapshot(fs, fs.query('camera'))
    _save()
    _show_shots()
    plugin.status('Snapshot added to the Shot Board')


@plugin.command('turntable')
def turntable(fs, values):
    if fs is None:
        return
    steps = int(values.get('frames') or 8)
    start = fs.query('camera')
    plugin.update(PANEL, 'snap', enabled=False)
    plugin.update(PANEL, 'turntable', enabled=False)
    plugin.update(PANEL, 'progress', visible=True, value=0, text=f'0 of {steps}')
    try:
        for step in range(steps):
            fs.look(at=start['target'], yaw=start['yaw'] + 360.0 * step / steps, pitch=start['pitch'], distance=start['distance'])
            _snapshot(fs, fs.query('camera'))
            plugin.update(PANEL, 'progress', value=(step + 1) / steps, text=f'{step + 1} of {steps}')
            _show_shots()
    finally:
        # Back where the person left it.
        fs.look(at=start['target'], yaw=start['yaw'], pitch=start['pitch'], distance=start['distance'])
        _save()
        plugin.update(PANEL, 'progress', visible=False)
        plugin.update(PANEL, 'snap', enabled=True)
        plugin.update(PANEL, 'turntable', enabled=True)
    plugin.status(f'Turntable: {steps} shots on the Shot Board')


@plugin.command('goto')
def goto(fs, values):
    index = int(values['_event']['from'].split('_')[1])
    if fs is None or index >= len(shots):
        return
    camera = shots[index]['camera']
    fs.look(at=camera['target'], yaw=camera['yaw'], pitch=camera['pitch'], distance=camera['distance'])
    plugin.status(f'Back to shot {index + 1}')


@plugin.command('clear')
def clear(fs, values):
    folder = plugin.data_folder() / 'shots'
    for shot in shots:
        try:
            (folder / shot['file']).unlink()
        except OSError:
            pass
    shots.clear()
    _save()
    _show_shots()


# Parts ----------------------------------------------------------------------

def _read_parts(fs):
    parts.clear()
    if fs is None:
        return
    materials = {m.id: m.name for m in fs.materials}
    for part in fs.parts():
        size = (part.bounds or {}).get('size') or [0, 0, 0]
        parts.append((part.id, part.name, materials.get(part.material, '—'), max(size) * 1000.0))


def _show_parts(words='', selected=()):
    words = words.strip().lower()
    rows = []
    listed.clear()
    for pid, name, material, size in parts:
        if words and words not in name.lower() and words not in material.lower():
            continue
        listed.append(pid)
        rows.append([name, material, f'{size:.0f} mm' if size >= 1 else f'{size:.1f} mm'])
    chosen = next((listed.index(n) for n in selected if n in listed), None)
    plugin.update(PANEL, 'parts', rows=rows, value=chosen)
    shown = f'{len(rows)} of {len(parts)} parts' if words else f'{len(parts)} parts'
    plugin.set_panel(PANEL, parts_said=shown)


@plugin.command('refresh')
def refresh(fs, values):
    _read_parts(fs)
    _show_parts(values.get('filter', ''), fs.query('selection')['nodes'] if fs else ())


@plugin.command('filter')
def filter_parts(fs, values):
    if not parts:
        _read_parts(fs)
    _show_parts(values.get('filter', ''), fs.query('selection')['nodes'] if fs else ())


@plugin.command('pick')
def pick(fs, values):
    row = values['_event']['row']
    if fs is None or row >= len(listed):
        return
    fs.select([listed[row]])
    if values['_event']['kind'] == 'activate':
        fs.frame(all=False)


# Events ---------------------------------------------------------------------

@plugin.on('panel_opened')
def opened(fs, data):
    if data.get('panel') != PANEL:
        return
    _load()
    _show_shots()
    _read_parts(fs)
    _show_parts('', fs.query('selection')['nodes'] if fs else ())


@plugin.on('selection')
def selection(fs, data):
    # The row of the part chosen in the view lights up in the table.
    if listed:
        chosen = next((listed.index(n) for n in data.get('nodes', []) if n in listed), None)
        plugin.set_panel(PANEL, parts=chosen)


@plugin.on('imported')
@plugin.on('opened')
def scene_changed(fs, data):
    _read_parts(fs)
    _show_parts()
