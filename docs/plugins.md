# Writing plugins

A Tequila plugin is a folder with a `plugin.json` in it. It can bring
**materials** (a folder of presets — no code at all), **commands** in the
Plugins menu, **panels** of fields that Tequila draws for it, and handlers
for **events**. Code is Python 3, and it works Tequila through the same
[scripting API](scripting-api.md) every script uses: anything a script can
do, a plugin can do, undoably, and everything it does shows in the
Scripting tab's log.

## Quick start

1. **Plugins → Manage plugins…**, type a name, and click **Make it from the
   template**. Tequila writes a working plugin into your plugins folder and
   opens the folder.
2. Tick it on. A plugin with code asks first: it runs Python with your
   permissions.
3. **Plugins → *Your plugin*** now has *Count the selected parts* and a
   panel that renames them. Edit `main.py`, then click **Restart** on the
   plugin to load your change. `print()` goes to the plugin's **Log**.

Python 3.9 or newer must be installed (python.org); Tequila finds `py -3`,
`python3` or `python`, or the program named by `TEQUILA_PYTHON`. Material
packs need no Python.

## Making one with an AI app

Tequila's own Assistant, the Claude app (connected with the Assistant's
the Assistant's model picker, **Connections… → Connect** beside the Claude app), Claude Code, or any MCP client
running `tequila-cli --mcp` can write a plugin for you from a description: *"make me
a plugin with a panel that renames the selected parts with a prefix"*. It
has six tools for it:

| Tool | |
|---|---|
| `tequila_plugin_guide` | This page, the field types and events of this build, and a template. |
| `tequila_plugin_write` | Writes the plugin's files into your plugins folder. A running plugin restarts with them. |
| `tequila_plugin_enable` | Asks **you** to turn it on: Tequila shows its usual question, and only your click starts its code. |
| `tequila_plugin_run` | Runs one of its commands and answers with what it logged: prints, `finished`, or the traceback. |
| `tequila_plugin_log` | Its log, to debug. |
| `tequila_plugin_list` | Every plugin, on or off, running or failed and why. |

So the loop is write → enable (you confirm once) → run → read the log →
write the fix. When the built-in Assistant changes the code of a plugin that
is on, the plugin is turned off and you are asked again. The same is the `plugin` operation of the
[scripting API](scripting-api.md) for scripts. These tools are not offered
to remote (restricted) connections. A plugin the AI writes over one of the
examples becomes your own copy, and is off until you turn it on.

## Where plugins live

| | |
|---|---|
| Yours | `%APPDATA%\Tequila\plugins\<id>\` on Windows, `~/Library/Application Support/Tequila/plugins/<id>/` on a Mac, `~/.config/Tequila/plugins/<id>/` on Linux |
| Examples | the `plugins` folder beside Tequila (`Tequila.app/Contents/Resources/plugins` on a Mac, `plugins/examples` in the source), read-only |
| Which are on | `plugins.json` beside your plugins folder |

**Install from a ZIP…** takes a ZIP with `plugin.json` at its top or one
folder down. To share a plugin, zip its folder.

## plugin.json

```json
{
  "id": "com.example.colourways",
  "name": "Colourways",
  "version": "1.0.0",
  "author": "You",
  "description": "One render per colour.",
  "tequila": 2,
  "main": "main.py",
  "materials": "materials",
  "commands": [
    { "id": "open", "title": "Colourways…", "panel": "colourways" },
    { "id": "count", "title": "Count the selection", "description": "Shown as the menu item's tooltip" }
  ],
  "panels": [
    {
      "id": "colourways",
      "title": "Colourways",
      "fields": [
        { "id": "colours", "type": "text", "label": "Colours", "default": "#C23B32, #2D5DA8" },
        { "id": "render", "type": "button", "label": "Render each", "command": "render" },
        { "id": "status", "type": "label", "text": "Select a part." }
      ]
    }
  ],
  "events": ["selection"]
}
```

| Field | |
|---|---|
| `id` | Unique; letters, digits, `.`, `-`, `_`. Also the folder it installs into. |
| `name`, `version`, `author`, `description` | Shown in the Plugins window. |
| `tequila` | The plugin API it was written for: `2` (`1` still works). A newer one is refused with a reason. |
| `main` | Its Python file. Required if it has commands that run, buttons or events. |
| `materials` | A folder of presets (`.json`) shown in the library while the plugin is on, read-only, findable by the plugin's name. A plugin with only this is a **material pack** and runs no code. |
| `commands` | Menu entries. With `panel`, the entry opens that panel; without, it runs the command. |
| `panels` | Panels drawn by Tequila: floating, or docked to an edge of the window (below). |
| `events` | Which events to be told about: `selection`, `saved`, `render_finished`, `imported`, `opened`, `panel_opened`. |

Paths in `main` and `materials` must stay inside the plugin's folder.

## Panels

A panel is drawn by Tequila from a description - in `plugin.json`, or sent
by the plugin's code - so a plugin never runs code inside Tequila's window,
whatever its panel holds. A panel is a list of **elements**; containers hold
more elements, so a panel can be one button or a whole tool.

```json
{
  "id": "board", "title": "Shot Board", "dock": "right", "width": 330,
  "fields": [
    { "type": "tabs", "id": "page", "tabs": [
      { "title": "Shots", "children": [
        { "type": "row", "children": [
          { "type": "button", "label": "Snapshot", "command": "snap", "icon": "screenshot", "style": "primary" },
          { "type": "slider", "id": "size", "label": "Size", "min": 1, "max": 10, "on_change": "resize", "live": true }
        ] },
        { "type": "progress", "id": "progress", "visible": false },
        { "type": "grid", "id": "shots", "columns": 2, "children": [] }
      ] },
      { "title": "Parts", "children": [
        { "type": "table", "id": "parts", "columns": ["Part", "Size"], "rows": [], "select": "single", "on_select": "pick" }
      ] }
    ] }
  ]
}
```

| Panel key | |
|---|---|
| `id`, `title`, `fields` | Its name, the title shown, its elements. |
| `dock` | `float` (a window of its own, the default), `left`, `right` or `bottom`: docked to that edge of Tequila's window, beside the view. |
| `width`, `height` | Its starting size. |
| `resizable` | Whether the person can drag its edge; on by default once a size is given. |

**Every element** takes `type`, and may take `id` (needed for anything the
code reads or changes), `label`, `tooltip`, `enabled` (false: greyed out),
`visible` (false: hidden, still in the panel) and `width`.

### Inputs

Each sends its value with every command the panel runs, under its `id`.

| `type` | Keys | Value |
|---|---|---|
| `number` | `min`, `max`, `step`, `default`, `suffix` (`" mm"`), `decimals`, `slider` (true: a slider), `logarithmic` | a number |
| `slider` | as `number`, always a slider | a number |
| `text` | `default`, `lines` (over 1: a box that many lines tall), `hint` (grey text while empty) | a string |
| `toggle` | `default` | `true` / `false` |
| `choice` | `options`, `default`, `style`: `dropdown` (the default), `radio` or `buttons` (side by side) | the chosen string |
| `colour` | `default` (`[r, g, b]` or `"#rrggbb"`, sRGB) | `[r, g, b]`, sRGB 0-1 |
| `file` | `extensions` (`["csv", "png"]`), `save` (true: a file to write), `default` | the path, typed or chosen with **Browse...** |
| `folder` | `default` | the folder's path |
| `table` | `columns`, `rows` (lists of text or numbers), `select`: `none`, `single` or `multi`, `height` | the chosen row's number (from 0), or a list of them for `multi` |

### Showing things

| `type` | Keys |
|---|---|
| `label` | `text`, `style`: `hint` (the default), `body`, `strong`, `heading`, `mono`, `success`, `warning` or `error`; `color`, `size` |
| `heading` | `text`: a label in the heading style |
| `button` | `command`, `style`: `normal`, `primary`, `danger`, `small` or `link`; `icon` (one of the names `tequila_plugin_guide` lists under `icons`) |
| `progress` | `value` (0 to 1, or `null` for "working"), `text` |
| `image` | `path` (a PNG or JPEG: in `plugin.json`, inside the plugin's folder; from code, anywhere), `width`, `height`, `rounding`, `on_click`. Tequila loads it in the background and again when the file changes. |
| `canvas` | `width`, `height`, `view` (`[x0, y0, x1, y1]`: the coordinates its shapes use, y down), `background`, `shapes`, `on_click`, `on_drag` |
| `separator`, `space` | a line; a gap (`size`, in points) |

A canvas's `shapes` are drawn in order:
`{"shape": "line", "points": [[x, y], ...], "width": 2, "color": "accent", "closed": false}`,
`{"shape": "rect", "rect": [x0, y0, x1, y1], "fill": ..., "stroke": ..., "width": 1, "radius": 4}`,
`{"shape": "circle", "centre": [x, y], "radius": r, "fill": ..., "stroke": ...}`,
`{"shape": "polygon", "points": [...], "fill": ...}` (convex),
`{"shape": "text", "text": "...", "at": [x, y], "size": 12, "color": ..., "align": "left|center|right"}` and
`{"shape": "image", "path": "...", "rect": [x0, y0, x1, y1]}`.
A colour is `[r, g, b]` or `[r, g, b, a]` (0-1), `"#rrggbb"` or `"#rrggbbaa"`, or one of the
theme's: `accent`, `text`, `dim`, `faint`, `line`, `field`, `card`,
`success`, `warning`, `danger` - which follow the person's light or dark theme.

### Layout

| `type` | Keys | Lays out `children`... |
|---|---|---|
| `row` | `children`, `wrap` | side by side |
| `column` | `children` | one under another |
| `columns` | `children` | in equal columns, one per child (use `column`s to put several in one) |
| `group` | `title`, `children` | in a card |
| `section` | `title`, `open`, `children` | under a heading that folds them away |
| `tabs` | `tabs`: `[{"title": ..., "children": [...]}]`, `default` | one page at a time; the page shown is the element's value, its number from 0 |
| `grid` | `columns`, `striped`, `children` | in a grid, filled a row at a time |
| `scroll` | `height`, `children` | in an area that scrolls inside that height |

### Hearing what the person does

A `button` runs its `command`. Any input can name a command in
`on_change`; a table `on_select`; an image or canvas `on_click`; a canvas
`on_drag`. Each runs with every value of the panel, plus
`values['_event']`: `from` (the element's id), `kind` (`change`, `click`,
`select`, `activate` - a table row double-clicked -, `press`, `drag` or
`release`), and where it applies `row`, `x`, `y` (in the canvas's `view`)
and `button` (`left` / `right`). With `"live": true` an input says so while
it is dragged or typed in - a few times a second, and always its last
value - rather than once let go.

### Limits

Up to 12 levels of containers, 4,000 elements, 5,000 table rows, 20,000
shapes and 1,000 options. A panel that breaks a rule is refused with the
reason - in the Plugins window for `plugin.json`, in the log for one sent by
code - and the plugin keeps running.

## The Python side

```python
import tequila
import tequila_plugin as plugin


@plugin.command('render')
def render(fs, values):
    """fs: a tequila.Client on this window. values: the panel's fields."""
    selected = fs.query('selection')['nodes']
    part = next(p for p in fs.parts() if p.id in selected)
    material = fs.materials[part.material]
    for colour in values['colours'].split(','):
        material.base_color = tequila.srgb(colour)   # swatch colour -> rendering space
        fs.queue(name=f'{material.name} {colour.strip()}')
    plugin.status('Queued the renders')                # a notice for the person


@plugin.on('selection')
def selection(fs, data):                               # data: {'nodes': [...]}
    plugin.set_panel('colourways', status=f"{len(data['nodes'])} selected")
```

| `tequila_plugin` | |
|---|---|
| `@command(id)` | Run on the command `id`: from the menu (values `{}`), or from a panel (its values, and `_event` when an element other than a button sent it). |
| `@on(event)` | Run on an event the manifest lists (below). |
| `status(text)` | A notice in the window. |
| `set_panel(panel, **values)` | Change values of an open panel's elements: a label's text, a number, a choice, the page `tabs` shows, a table's chosen row, a `progress` bar's value, an `image`'s file, a `canvas`'s shapes. |
| `update(panel, element, **props)` | Change any key of one element, as `plugin.json` would set it: a choice's `options`, a table's `rows`, a group's `children`, `enabled`, `visible`, `label`... |
| `show_panel(panel, title, fields, dock=..., width=..., height=...)` | Show a panel laid out in code, or lay an open one out again (values of elements that stay are kept). |
| `open_panel(panel)` / `close_panel(panel)` | Open one `plugin.json` declares; close one. |
| `log(text)` | A line in the plugin's log only. `print()` goes there too. |
| `load_settings(defaults)` / `save_settings(dict)` | Settings kept between runs, in the plugin's data folder. |
| `data_folder()` | That folder - `plugin-data/<id>` beside your plugins - for anything else it keeps. It is yours: updating or reinstalling the plugin leaves it. |

| Event | `data` |
|---|---|
| `selection` | `{'nodes': [ids]}` — the selection changed |
| `saved` | `{'path': ...}` — the project was saved |
| `render_finished` | `{'path': ...}` — a render was written |
| `imported` | `{'path': ..., 'nodes': [every new node], 'parts': [the new parts]}` — a model came in, from the File menu or a script |
| `opened` | `{'path': ...}` — a project was opened |
| `panel_opened` | `{'panel': id}` — one of its panels opened: fill it in with `set_panel` (saved settings, the scene as it is) |

A panel's field values reach the plugin with a button's command. For an
event, keep what it needs with `save_settings` - a "Keep these settings"
button, say - and read it back with `load_settings`.

`fs` is the whole [scripting API](scripting-api.md) and the
[`tequila` module](../python/tequila.py): `fs.parts()`, `fs.find(...)`,
`fs.materials[...]`, `fs.commands.<group>.<verb>(...)` for every command,
`with fs.batch() as b:` for one undo step (send through `b`: `b.commands...`,
`b.apply(...)`; calls on `fs` inside still go one by one), `fs.library.apply(...)` and the rest of
the [material library](materials-authoring.md#from-a-script), `fs.render(...)`,
`fs.queue(...)`, `fs.screenshot(...)`. Colours set on materials are in the
rendering space; `tequila.srgb('#2D5DA8')` converts a swatch.

## How it runs

Turning a plugin with code on starts `python tequila_plugin.py <folder>` —
a process of its own, with no window. The host loads `main`, connects back to
this window's scripting channel, and waits: Tequila sends commands and
events as JSON lines on its stdin, and the plugin's messages come back on its
stdout. So:

- **A plugin cannot crash Tequila.** If its code fails, the traceback is in
  its log and a notice says so; the plugin keeps running for the next
  command. If its process ends, the Plugins window says so — **Restart**
  starts it again.
- **Work happens while Tequila stays responsive**, and every change it makes
  arrives through the channel, so it is validated, journalled and undoable
  exactly like a click.
- **Commands run one at a time**, in the order they were asked for.
- Turning a plugin off, or closing Tequila, asks it to stop and then ends
  its process.

## Trust

A plugin with code runs as you: it can read and change your files as well as
the scene. Tequila never starts one you have not turned on, and asks before
turning one on. Install plugins only from people you trust, and read
`main.py` — it is a plain Python file. Material packs run nothing.

## Examples

`plugins/examples` (the `plugins` folder beside Tequila). They come with
Tequila and start off: the **Plugins** menu lists them under *Off · click to
turn on*, and one click turns one on. Those with code need Python 3 on the
computer; the menu says so where it is missing.

- **Colourways** — a panel with a list of colours; renders the selected
  part in each, or keeps each as a library material. Uses a panel, two
  buttons, the selection event, `tequila.srgb`, `fs.queue` and
  `fs.library.save`.
- **Panel Gallery** - every element a panel can hold, on five pages: a
  layout page, inputs, pictures and a table, a drawing pad and a dial drawn
  on a canvas, and a page whose code lists, greys out, re-options and docks
  panels while it runs. The place to copy an element from.
- **Shot Board** - docked beside the view: snapshots of the view, or a
  turntable of them, as a grid of pictures (click one to go back to that
  view), and a filterable table of the scene's parts (click one to select
  it, double-click to frame it). Uses `fs.screenshot`, `fs.look`, `update`,
  `progress` and the `selection` event.
- **Anodised Extras** — a material pack: four presets and a manifest, no
  code.
- **Auto Materials** — a library material on every part as a model is
  imported, or on the whole scene at a click, whatever the parts are called.
  In turn:
  1. your rules, typed or from a CSV file;
  2. what it learned from you: the materials you gave parts of the same
     name, in projects you saved or with *Learn from this scene*;
  3. about sixty built-in rules over the part's name (screws → steel,
     lenses → glass, grips → rubber), in English, German, French, Spanish
     or Italian, CAD shorthand (HSG, BRKT, SCR) or a fastener standard
     (ISO 4762, DIN 934, M3x10, 1/4-20, a McMaster number); over the
     material, description and layer the CAD file gave it ("Aluminum
     6061", "ABS"); and over the assemblies it sits in;
  4. a part it is a copy of, or named like (`Screw <3>`, `Bracket_2`);
  5. and for the rest, its shape and colour: see-through parts glass, four or
     more copies of a small shape hardware, a thin rod steel, anything else a
     moulded finish in its own colour.

  Plastics and paints keep the colours the model gave them, and a preview
  says what would change and what decided it. Uses the `imported`, `saved`
  and `panel_opened` events, `load_settings` / `save_settings`, a file
  field, each part's mesh (copies share one) and bounds, and library presets
  applied in one `fs.batch()`.
- **Render Every Camera** — one background render from each saved camera,
  named after it, into a folder of your choice. Uses `fs.context()`, a
  folder field and `fs.queue(camera=...)`.
- **Studio Lighting** — 21 product-photography studios, from e-commerce
  white and soft light tents to glass, jewellery, chrome and low-key sets,
  each set around the camera in one click and then fine-tuned: key, fill and
  rims, softness, warmth, gels, backdrop colour and glow, floor and
  reflections. Three panels with described settings, `load_settings` /
  `save_settings`, and a black environment written once into its data
  folder so the studio's own lights are the only light.
- **Vibes** — one click turns the scene into a mood (Cyberpunk, Golden
  Hour, Keynote, Vaporwave, Noir, Candy, Lava, Deep Space), with Shuffle, a
  Drama slider and Back to my look. Builds lights, backdrops and stars from
  environment pins placed around the camera, so they show in reflections;
  sends everything as one `fs.batch()`, one undo step; and keeps the look
  from before the first vibe, read from `fs.context()`, to put back.

## Testing a plugin without the window

`tequila.open()` starts a headless Tequila, and the host can be pointed at
it — `python/test_plugins.py` does this:

```python
with tequila.open('part.step') as fs:
    env = dict(os.environ, TEQUILA_DISCOVERY=str(Path(fs._folder.name) / 'channel.json'),
               TEQUILA_PID=str(fs.pid), PYTHONPATH='path/to/tequila/python')
    env['TEQUILA_PLUGIN_DATA'] = 'a/temporary/folder'   # not your real settings
    host = subprocess.Popen([sys.executable, '-u', 'tequila_plugin.py', 'my-plugin'],
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=env, text=True)
    host.stdin.write(json.dumps({'type': 'command', 'command': 'rename', 'values': {}}) + '\n')
```

A headless session has no window, so `queue`, `screenshot` and `ui` are
refused there; everything else works.
