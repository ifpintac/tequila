# Tequila scripting for people and AI

Tequila exposes the running application's command bus over authenticated
loopback TCP. Scripts edit the same document as the UI, with journaling and
undo. This build adds an external Python client; it does not embed Python or
Blender's `bpy`, and the in-app console takes short commands or JSON, not Python code.

## Start here

### The console

Press **`** (backtick), or click **Console** on the toolbar, to open a terminal
under the viewport. Type a command and press Enter. **Tab** completes the first
word, **Up**/**Down** step through what you've typed, and **Esc** leaves the
prompt so the viewport shortcuts work again.

```text
› context                 everything a script needs: scene, parts, materials, camera
› parts strap             a table of parts whose name or material contains "strap"
› materials               every material, its type, how many parts use it, its maps
› select 360 361
› frame sel
› material.set_type material=2 type=velvet
› material.set_parameter material=2 parameter=specular_roughness value=0.3
› undo
› render out.png 1200x800 64
› run setup.txt           one command per line, # for comments
› help
```

Every line becomes exactly the request an external client would send, and goes
through the same handler. So anything that works here works from a script, and
the other way round. `{...}` on its own sends a raw request, and `apply {...}`
sends any command as a journal line. `examples` lists the worked examples and
`example 3` puts one at the prompt to read before running. Values in
`key=value` are typed by what they look like: numbers, `true`/`false`,
`[0.8, 0.8, 0.8]` for colours and vectors, anything else as text. Quote a value
to force text (`name="123"`) or to keep spaces in a path.

Requests from outside the application (a script, or an AI assistant) appear in
the same scrollback **in amber**, with where they came from, as they happen.
Failed requests appear in red with the reason. While one is acting, the toolbar
shows **⚡ Scripting**.

The **Scripting** tab in the Inspector holds the connection details, the full
activity log, and **Copy instructions for an AI assistant**. That button gives
an agent the connection and workflow instructions without copying the session
token to the clipboard.

Use a local Python 3.9 or newer and the distribution's `python` folder:

```powershell
cd python
python inspect_scene.py > scene-context.json
```

No pip dependencies are required. From another script, put this folder on
Python's module search path, then import `Client` from `tequila`.

```python
from tequila import Client

with Client(timeout=60) as fs:
    api = fs.api()          # supported operations, examples, parameters/ranges
    context = fs.context() # one-frame snapshot of the open scene
    parts = context['nodes']['nodes']
    candidates = [p for p in parts if p['name'] == 'Housing']
    if len(candidates) != 1:
        raise ValueError('Resolve the intended part before editing')
    part = candidates[0]
    fs.select([part['id']])
    fs.frame(all=False)
    # Make this part independent before changing a shared material.
    fs.apply('material.unlink', node=part['id'])
    updated = next(p for p in fs.query('nodes')['nodes'] if p['id'] == part['id'])
    fs.set_material_parameter(updated['material'], 'specular_roughness', 0.3)
    fs.screenshot('housing-check.png')  # choose a new filename
    # Save only to the project/output path intended for this work.
    fs.save('housing-study.tequila')
```

### Without the window: `tequila.open()`

`tequila.open(path)` starts a Tequila of the script's own - `tequila
--serve`, the command-line renderer holding a project, with no window - and
ends it when the session closes. It answers the same protocol with what
needs only the document: queries, `apply`, batches, undo, import and
reimport, `frame` and `look`, `render`, `export` and `save`. Screenshots,
panels and the background queue need the window and are refused by name.
It never touches the application's discovery file, so a script's session
does not take clients from the Tequila a person has open.

```python
import tequila

with tequila.open('kettle.tequila') as fs:        # or a model, or None
    lid = fs.find(name='Lid')[0]
    paint = fs.materials['Paint Base']
    paint.base_color = [0.72, 0.05, 0.06]           # one undo step
    lid.assign(paint)
    fs.commands.scene.set_metadata(node=lid.id, key='Finish', value='Gloss')
    fs.render('red.png', width=1200, height=800, samples=256)
    fs.save('kettle-red.tequila')                   # unsaved work ends with the session
```

`fs.commands` holds every command in the catalog as a call,
`fs.commands.<group>.<verb>(field=...)`, generated from the build
(`python/tequila_commands.py`) and listed with an example each in
[scripting-api.md](scripting-api.md). It works on the open application too
(`tequila.connect()`), and in a batch: `b.commands.scene.rename(...)` is
gathered into the batch rather than sent. `fs.materials`, `fs.parts()` and
`fs.find(name=..., metadata={...})` give the scene as objects whose methods
are those commands.

The renderer is found beside the `python` folder in a distribution
(`tequila-cli`), in a development build's `target`, or where `TEQUILA_CLI`
points.

## Rendering from a terminal

A saved project renders without the window, and without Python, from one
line. Set the shot up in the application, then open the Render window and,
under **Command line** in its sidebar, press **Copy command**:

```
tequila shoe.tequila -o shoe.png
```

The project carries its own camera, lighting, look, size and samples, so the
line needs nothing else. The same section writes the line for every Snapshot
(`--all-studios`), every configuration (`--all-configurations`) or a
turntable's frames (`--frames 0-35`). It renders the project **as last
saved**, to PNG or JPEG; TIFF, EXR, PSD, regions, render layers and passes
need the application, and the section says so when the project asks for them.

**The short name.** The renderer is `tequila-cli`, inside the application:
`/Applications/Tequila.app/Contents/MacOS/tequila-cli` on a Mac, and
`%LOCALAPPDATA%\Programs\Tequila\tequila-cli.exe` on Windows. Windows'
installer also makes `tequila` start it, unless that is unticked. On a Mac,
or with a portable copy, press **Shorten it to "tequila"** in the same section,
or run the renderer once with `--install-command`. That adds one small file
(`/usr/local/bin/tequila` on a Mac, where macOS may ask for a password;
`%LOCALAPPDATA%\Microsoft\WindowsApps\tequila.cmd`; `~/.local/bin/tequila` on
Linux), never replaces another program's `tequila`, and `--remove-command`
takes it away again.

`tequila --help` lists every option, and `tequila --version` says which
Tequila this is.

## What an agent can understand

`query api` reports supported operations, command names, material types and
parameter kinds/ranges generated from the app's catalogs, plus examples tested
against the actual request parser. `command_examples` holds an example of
every command, exactly as `apply` takes it — the journal's own round-trip
samples, so each is known to parse. Their ids and keys are placeholders: read
the real ones from the scene, copy the example, and change what you need. It
is a discovery guide, not a JSON Schema.

`read` answers with one part of the project, small enough to be read:
`{"op":"read","what":"render"}` is the render settings exactly as
`render.set_settings` takes them back, and so for `image_style`,
`color_management`, `environment` (with its pins and the floor),
`lighting`, `cameras`, `units`, `multi_materials`, `model_sets`, `studios`,
`configurator`, `animation`, `product_turn`, `material_templates`,
`measurements` and `textures`; `index` takes one entry of a part that is a
list, and `{"op":"read","node":12}` is one node of the tree, with its
transform, metadata and a light's or cutaway's settings. With nothing asked
it lists what there is. Most of what changes a project's look takes a whole
block back, so each block has to be readable by itself: the whole project
at once, below, is 61,000 characters for a sample scene of 24 parts.
Python: `fs.read('render')['value']`, `fs.read(node=12)`.

`query scene` ends with `guide`: a line saying to read the guide's page for
the job before changing anything, and the pages there are. Nearly every
assistant starts there.

`query context` combines selection, node IDs/names/parents/world bounds,
material users, full material definitions/graphs, and the saved scene metadata:
units, local transforms, lights, environment, textures, cameras and render
settings. Mesh vertex/index buffers are omitted; a part's `mesh` key says which
mesh it uses (copies of one shape share it) and `triangles` how big it is.
`document.tree` contains local transforms; node-summary bounds are world-space. Material definitions follow
the project file schema. Parameter keys follow the API catalog. Colors passed
to parameter commands are linear RGB, not 0–255 display colors, in the
rendering space (ACEScg primaries). Greys and gentle tints are the same as
linear sRGB; for a saturated sRGB colour, convert linear sRGB with the matrix
rows (0.6131, 0.3395, 0.0474), (0.0702, 0.9164, 0.0135),
(0.0206, 0.1096, 0.8698), or it renders more saturated than intended.

### CAD metadata and layers

Every node in `nodes` (and in `query nodes`) carries `metadata`, the
attributes its CAD file gave it - a part number, a description, the
material, properties of the user's own, by their names - together with
fields added since (`scene.set_metadata`), and `layers`, the names of the CAD
layers the file put it on, in the file's order (an IGES file's layers are its
levels, `"Level 5"`). `scene.layers` lists the scene's layers in the order
the tree meets them, each with the `nodes` on it and whether they are
`shown`: `"all"`, `"none"` (a layer the file had switched off arrives so), or
`"some"` where a part was shown or hidden by hand.

```json
{"scene": {"layers": [{"name": "Outer", "nodes": [4], "shown": "all"},
                      {"name": "Construction", "nodes": [6], "shown": "none"}]},
 "nodes": {"nodes": [{"id": 4, "name": "Box", "layers": ["Outer"],
                      "metadata": {"Material": "ABS"}}]}}
```

Show or hide a layer by its name, every node on it as one undo step:
`{"op":"apply","command":{"command":"scene.set_layer_visibility","layer":"Construction","visible":true}}`
(`fs.commands.scene.set_layer_visibility(layer=..., visible=...)`). A layer
no node is on is refused by name. A search, a Material Templates rule and the
CSV export read layers as the field `Layer`: `Layer = Outer` is every part on
Outer, whatever else it is on.

Use screenshots or preview renders to check spatial and aesthetic decisions.
Metadata cannot reliably identify semantic parts with anonymous names. Select
and frame candidates, examine a picture, then verify IDs and values again.
This API provides images; interpreting them requires a vision-capable client.

## Control

These are the operations beyond reading the scene and applying commands. Each
is available from the console, the wire protocol and the Python client.

| Console | Request | What it does |
|---|---|---|
| `a; b; c` | `{"op":"batch","ops":[...]}` | Runs several operations as **one undo step**. If one fails, the whole batch is taken back (`"atomic":false` keeps what worked). A console `run` file is a batch too. |
| `look front` | `{"op":"look","view":"front"}` | Uses a standard view: front, back, left, right, top, bottom or iso. |
| `look yaw=35 pitch=20 distance=1.5` | `{"op":"look","yaw":35,...}` | Orbits around `at`, or around the current target if `at` is not given. |
| `look from=[x,y,z] at=[x,y,z] focal=85` | `{"op":"look","from":[...],"at":[...]}` | Puts the eye at `from`, pointing at `at`. Every camera move is undoable. |
| `look focus_part=12` | `{"op":"look","focus_part":12}` or `{"op":"look","focus":[x,y,z]}` | Focuses on a part (or a group), at the middle of its bounds, or on a point, as the Camera tab's Pick focus does: the focus distance becomes the point's depth along the view axis, the blur comes on at f/2.8 if it was off and Keep focus goes off. With a move in the same request, it is focused from where the camera ends up. Refused, changing nothing, for a point behind the camera, a part that is not there, both at once, or an orthographic or 360° camera. The reply's `blur` and `focus_distance` (also in `query camera`) say where the focus is. One undo step with the move. |
| `show material` / `hide console` | `{"op":"ui","tab":"material","console":false}` | Opens and closes panels: `render_window`, `console`, `inspector`, `library`, `full_viewport`, `statistics` (the viewport's, as H shows them: samples, engine, frame rate, memory), `place_texture` (`{"material": n, "param": "base_color"}`: a projected texture shown and placed in the viewport, as its Place in view button does; `false` ends it), `place_material` (`{"node": n}`: that part's whole material moved, sized and turned in the viewport, as its right-click menu's Move material does; `false` ends it), `help`, `frame` (the viewport at the render's shape, on by default), and Inspector tabs (`configurator` opens the Studios tab at the configurator); `present` enters or leaves Presentation mode; `about` opens Help > About; `menu` (`file`, `edit`, `view`) opens that menu of the menu bar, for a screenshot of it, and `size` the viewport's size chip's Image size controls; `start_screen` opens or closes the start screen; `updates` opens Help > Check for updates, which asks GitHub for the latest release; `connect` opens the Assistant's Connect an AI window; `preferences` opens or closes the Preferences window, `preferences_page` opens it at a page and `preferences_search` with that typed in its search; `graph_search` types in the search of the Material Graph editor's browser, which shows the browser (the browser itself is the setting `interface.graph_browser`), and `graph_bring` (`{"library": "<name>"}` or `{"material": n}`) brings a material into the open graph whole, as its row in the browser double-clicked: its nodes, with a Shader where its surface was; `{"setup": "blend"}` (or `two_sided`, `top_bottom`, `override`, `composite`, `random_colour`, `vary_colour`, `random_placement`, `stochastic_tiling`, `distort`, `falloff`, `colour_correction`, `curves`, `worn_edges`, `dirt`) adds that setup's nodes, wired; `viewport` picks `wireframe`, `solid`, `material` or `rendered`; `pick_focus` turns the Camera tab's Pick focus on or off (armed, a click on the model in the viewport focuses there; refused for an orthographic or 360° camera), which `query ui` reports as `pick_focus`; `selection_outline` and `gizmo` show or hide the selection's outline and the gizmo on it (Shift+H, Shift+G), keeping the selection; `light_outlines` shows or hides every light's shape and size over the view for the session, leaving the person's own choice (the preference `viewport.light_outlines`) as it was; `mode` (`light`, `dark`, `auto`) and `theme` (`graphite`, `ocean`, `orchid`, `ember`, `meadow`, `rose`) change the look for the session without saving it; `appearance` opens the picker. |
| `viewport rendered` | `{"op":"ui","viewport":"rendered"}` | Switches the viewport between rendered and solid. |
| | `{"op":"query","what":"api"}` → `procedurals` | Every pattern at its defaults, in the exact shape `material.set_procedural` takes as `procedural`. An unknown `kind` is refused rather than read as "detach". |
| | `{"op":"ui","graph":3}` | Opens the Material Graph editor on material 3; `"graph":false` closes it. |
| | `{"op":"ui","uv_editor":true}` | Opens the UV editor on the selected part; `false` closes it. |
| | `{"op":"ui","guides":["thirds","golden_spiral"]}` | The viewport's composition guides, as View › Composition guides chooses them: drawn in the render's frame, never in a screenshot of the picture, a render or Presentation mode, and kept in the application's settings. A guide's name or a list of them shows just those (`[]` none); `true` or `false` shows or hides them, keeping the choice, as O does. As an object, `{"show":[...],"on":true,"spiral":"top_left","spiral_flip":true,"golden_triangle":"falling","harmonious_triangles":"rising","pyramid":"down"}`, each part left alone when absent: `spiral` is the corner it winds to (`top_left`, `top_right`, `bottom_right`, `bottom_left`), the triangles' diagonal is `rising` or `falling`, the pyramid points `up` or `down`; `menu` opens or closes the viewport toolbar's menu of guides, for a picture of it. The guides: `thirds`, `golden_section`, `golden_spiral`, `golden_triangle`, `harmonious_triangles`, `diagonals`, `dynamic_symmetry`, `diagonals_45`, `centre_cross`, `pyramid`, `radial`, `safe_areas` (other names they go by, such as `rule_of_thirds`, `phi_grid` or `center`, are taken too). An unknown name is refused and nothing changes. The reply's `guides` says what is chosen and whether they show. |
| | `{"op":"ui","library_section":"studios","screenshot_folder":"C:/work/shots","save_screenshot":true,"window_size":[1280,800]}` | `library_section` shows the Library at `materials` or `studios` (the studio presets). The Project panel's Snapshots tab is `studios` to the channel (`tab`, `studio.set`, `studio.apply`, `queue studio=`): the tab was called Studios until November 8, and the names a script uses stayed. `screenshot_folder` is where P's Screenshots go, as Preferences > Folders chooses it, kept in the application's settings ("" for the default, Pictures/Tequila Screenshots). `save_screenshot` takes one, as P does: the viewport's picture without gizmos, outline or statistics, at the preview's own size, into that folder, with its notice. `window_size` sets the window's inner size in points. `query ui` reports `library_section`, `screenshot` (`folder`, the `last` one saved, and whether one is `waiting` for the graphics card's next frame) and `preview_denoise`, the viewport's own denoise switch (the render settings' `preview_denoise`). |
| | `{"op":"ui","tab":"environment","inspector_scroll":600}` | For a picture of a long Inspector page: scrolls the page showing to that many points from its top (held to the page's end). `query ui` reports `inspector_scroll`: the `offset` it is at, the page's `height`, how much of it is `shown`, where in the window that starts (`top`), and `overflow`, how far the page runs past its panel's width (0 for every page: a test holds it there). |
| | `{"op":"ui","sections":{"environment":["pins","turn"],"camera":null},"section_drag":["environment","pins",0]}` | The order of an Inspector page's sections, as dragging their titles sets it, kept in the application's settings (`sections.txt`). Each page named takes its sections in the order given, any left out following them in their default order; `null` puts a page back in its default order and `"sections": false` every page. The pages and their sections: `scene` (`shape`, `pattern`, `position`, `visible`, `values`, `details`, `layers`, `units`, `measure`), `material` (`substance`, `surface`, `labels`, `templates`), `light` (the Material page with a light selected: `shape`, `brightness`, `colour`, `visibility`, `light_linking`, `shadow_linking`, `templates`), `cutaway` (`templates`), `environment` (`turn`, `background`, `ground`, `sky`, `pins`), `lighting` (`settings`), `camera` (`lens`, `focus`, `exposure`, `guides`, `match`), `image` (`adjust`, `tones`, `white_balance`, `lens_effects`, `output`, `denoise`) and `snapshots` (or `studios`: `turntable`, `exploded`, `model_sets`, `variants`, `configurator`). A name the page does not have is refused and nothing changes. `section_drag` holds a section part-way through a drag for a picture - the page, the section, and the slot it would land in among the sections shown (0 above the first) - and opens its tab; nothing moves; `false` lets it go. `map_in_view` keeps the Environment page's map at the top while the sections under it scroll, as the pin beside the map does (`false` lets it scroll; kept in the same settings). `query ui` reports `sections`: each page's order, `map_in_view`, and `held`, the drag held (empty when none). |
| | `{"op":"ui","studio_drag":[0,3]}` | For a picture of a Studio being dragged to a new place in the Studios tab: holds Studio 0 as though dragged to slot 3 (0 is above the first Studio, the count below the last), with the drop line and the Studio under the pointer drawn, and opens the tab. Nothing moves; `"studio_drag":false` lets it go. `query ui` reports `studio_pictures`: how many Studios show a picture of the scene as it is (`current`), of how many (`studios`), and whether one is `rendering`; the tab renders them while it is shown. |
| | `{"op":"ui","preferences":true,"spacemouse":{"reports":[[1,0,0,0,0,0,0,0,0,0,0,94,1]],"seconds":1}}` | `preferences` opens or closes Edit > Preferences (the 3D mouse's settings). `spacemouse` is made-up 3D mouse input, for a script or a test without a device: HID input reports as a device sends them, each its report id and then its bytes (report 1: six signed 16-bit little-endian numbers for translation, or twelve for all six axes; report 2: rotation; report 3: a button mask, bit 0 the left button and bit 1 the right), read exactly as a device's are. The motion they end on is held for `seconds`, then let go. The example twists the cap clockwise at full deflection for a second. `query ui` reports `spacemouse`: `enabled`, the `device` read (or null) and the six `axes` the view takes now, smoothed (pan x, pan y, zoom, tilt, spin, roll; 1 is full deflection). |
| | `{"op":"ui","drag":{"from":[0.4,0.5],"to":[0.6,0.5],"seconds":1.5,"button":"left"}}` | A made-up mouse drag over the viewport, for a script or a test timing the view without a hand on the mouse: the button pressed at `from`, the pointer carried in a straight line to `to` over `seconds`, a frame at a time, and released there, as a mouse would. Places are fractions of the viewport from its top left; `button` is `left`, `right` or `middle`, and `alt`, `shift` and `command` hold those keys through it, so it orbits, pans or zooms as the navigation scheme says. With `TEQUILA_VIEW_TRACE` set, the application prints each picture put up and how long after it was asked for, the drag's press and release, when a move starts and slow frames, stamped in seconds; `TEQUILA_PROFILE` gets `ui: asked to shown` and `ui: move start to shown`. |
| | `{"op":"ui","uv":{"label":[3,0],"tool":"measure","zoom":2}}` | Drives the UV editor: `part` opens it on a part by id; `label` on a label, `[material, index]` (a part without a layout is unwrapped first, as the Labels tab's button does); `tool` is `select`, `move`, `rotate`, `scale` or `measure`; `zoom` is a number (1 is the layout's square filling the view) or `"fit"`; `select` selects labels by their place in the material's list, `texture` a texture on the layout by its parameter (`base_color`), `island` an island by its number; `align` aligns the selected labels as the Align panel does (`left`, `centre`, `right`, `top`, `middle`, `bottom`); `help` shows the shortcuts; `click` clicks a point `[u, v]` of the layout as a person would, picking a label, a guide or an island; `frame` frames the view on a box of the layout, `[[u, v], [u, v]]`. For a picture of a drag in progress, `pointer` puts the pointer at `[u, v]` of the layout, and `drag` holds a drag with the tool from `[u, v]` to `[u, v]`, snapping as a person's would; `release` lets it go as they would (the edit is made), and `"drag":false` lets it go without one. `query ui` reports the editor under `uv`: its `mode`, the `islands`, `edges` and `vertices` selected, the `pins`, the `set` shown, the `heatmap`, its last `message`, and what is `under` the pointer (island, face, edge, vertex). |
| | `{"op":"ui","uv":{"mode":"edges","edges":[[12,40]],"cut":true}}` | The layout's own, as the island tools do it. `mode` says what a click picks: `labels`, `islands`, `edges` or `vertices`. `islands` selects islands by number, `edges` edges by the mesh vertices at their ends, `vertices` vertices by mesh vertex (each switching to its mode), `select_all` everything the mode picks. Then: `cut` cuts along the selected edges; `stitch` stitches the selected seams, or the seams between the selected islands; `pin` `true` pins the selected vertices and `false` unpins them, each one step to undo (`uv.set_pins`), saved with the part; `reflatten` lays the selected islands (or all) out flat again with their pins, `repack` packing after; `pack` (`true`, or `{"margin":8,"unit":"px","texture":2048,"rotate":true,"into":"guides"}`, `unit` `mm` or `px`, `into` `square` or `guides`, the box between the outermost guides) packs the selected islands or all; `straighten`, `even` (even size) and `unwrap` (unwrap again, keeping the cuts) work on the selected islands or all. `transform` moves, turns and scales the selection about the Transform panel's chosen point: `{"offset":[du,dv],"turn":15,"scale":[1,0.5],"flip":"horizontal","quarter":1}` (`turn` in degrees anticlockwise, `quarter` clockwise as shown). Each is one step to undo, and a label on an island that moves goes with it; a refusal comes back as the editor's `message`. `pack_options` opens the Pack popover. |
| | `{"op":"ui","uv":{"heatmap":"angle","set":1,"export":{"path":"C:/work/shell.png","size":2048}}}` | `heatmap` shows the stretch heatmap, `area`, `angle` or `off`. `set` shows a UV set by number; `set_action` is `add`, `copy`, `delete`, `up` or `down` on the set shown, and `set_menu` opens the set picker. `export` writes the layout as the Export dialog does (`path` `.png` or `.svg`, `size`, `fill` `islands`, `none`, `area` or `angle`, `line` `"#rrggbb"`, `transparent`); `export_dialog` opens the dialog. The link to the part: `faces` picks faces of the part as the viewport does at Face level, `from_faces` selects their islands, `cut_faces` cuts them out of the layout as an island of their own, and `hover_face` holds a face under the viewport's pointer, so the editor lights it (`false` gives the pointer back); the editor's `pointer`, in turn, lights what is under it on the part in the viewport. `place` puts the selected labels on the island last picked: `layout` (printed by the layout rather than projected), `fit`, `centre`, `along` or `square`. |
| | `{"op":"ui","uv":{"cursor":[0.5,0.5],"align_to":"cursor","islands":[2,5],"align":"top_left"}}` | The arranging tools. `cursor` puts the 2D cursor at `[u, v]`, on the selection's middle (`"selection"`), the layout's (`"centre"`), or takes it away (`false`); `show_cursor` draws it; `pivot` `"cursor"` makes turns and scales go about it (`"frame"` gives them back). `align_to` is `selection`, `island`, `layout` or `cursor`, and `align` also takes `top_left`, `top_right`, `bottom_left` and `bottom_right`; in the Vertices and Edges modes it lines up vertices, or each picked edge path. `distribute` is `across`, `down` or `along` (a picked path), `spread` `gaps`, `centres`, `even` or `part`. Then, each one step on the selected islands or all: `square_edges` (`true` or a tolerance in degrees), `upright`, `sort` (`true` or `{"by":"x","flow":"row","align":"centre","spacing":8,"unit":"px","texture":2048,"wrap":"width","group":"shape","reverse":false}`, `by` `x`, `y`, `z`, `around_x`, `around_y`, `around_z`, `grid` (with `rows` and `columns` axes) or `layout`, `wrap` a count, `"width"` or `false`, `group` `none`, `size`, `shape` or `closeness`), `match_size` (`{"to":"largest","dimension":"width","keep_proportions":true}`, `to` `active`, `largest` or `average`), `fit` (`{"each":true}`), `stack` (`{"mirrored":true,"offset":[0.05,0],"tolerance":5}`), `copy_shape`, `paste_shape` (`{"in_place":true}`), `shuffle` (two swap) and `as_on_part` (`{"view":"front","turn":true,"true_size":true}`: `view` `front`, `side`, `top` or `auto`; `turn` turns each island to read as seen, `true_size` scales each to the layout's own scale). `density` reads and sets texel density: `{"texture":2048,"get":true}` reads it into the field, `{"apply":10.24}` (pixels per centimetre, or `true` for the field's) scales the selected islands to it. The Select menu: `select_similar` (`true` or a tolerance in per cent), `select_borders`, `select_square` (`across` or `down`), `select_no_area` and `select_flipped` (faces, picked on the part); `select_menu` opens it, `sort_options` Sort's options, `view_options` View options, and `panel` (`arrange` or `density`) scrolls the side panel to that panel. What it shows: `behind` (one of the material's UV textures behind the layout, by the parameter it drives, `checker` for the checker, or `none`), `exposure` (stops), `padding` (`true`, `false` or `{"texture":2048,"px":8,"suggest":true,"use_for_pack":true}`) and `checker` (`true`, `false` or `{"squares":8,"pattern":"letters","set":1}`, `plain`, `letters` or `numbers`, `set` a UV set's number from 0 or `"shown"` to follow the editor's; drawn in the viewport's Wireframe, Solid and Material Preview, on the graphics card or the processor, never in Rendered, nothing saved). `query ui` reports under `uv` the `cursor`, `pivot`, `align_to`, `exposure`, the shape `copied`, the `checker`, the `padding` (with how many islands are `too_close`) and the `density` (`px_per_cm`, `coverage` and `overlap` of the square). |
| | `{"op":"ui","uv":{"islands":[2],"unwrap_options":{"direction":"across","method":"least_stretch","keep":{"place":true,"size":true,"turn":false}},"unwrap":true}}` | The shape tools, as the Unwrap, Shape and Symmetry panels do them, each on the selection in its mode (every island when nothing is picked) and one step to undo; a refusal comes back as the editor's `message`. `unwrap_options` sets Unwrap again's `direction` (`both`, `across`, `down`), `method` (`conformal`, `least_stretch`) and `keep` (`true`, `false`, or `place`, `size`, `turn` each), which `unwrap` then uses. Each tool key is `true`, or an object of its options: `straight` (`keep_pins`), `grid` (`even`, `fit_square`), `rectangle` (`spacing` `surface` or `even`, `inside` `reflatten` or `smooth`, `sides` `average` or `longest`, `pin`), `project` (`separately`, `whole_island`, `scale`), `relax` (`rounds`), `circle` (`even`, `whole_region`), `grow` (a distance, negative to shrink, or `{"by":-4,"unit":"px","texture":2048}`), `weld` (a distance, or `{"within":2,"unit":"mm"}`), `match_seams` (`line_up` `height`, `across` or `place`; `move` `both` or `other`), `cut_angle` (an angle, or `{"angle":30,"unwrap_after":true}`). `shape_options` opens a tool's popover by name (`unwrap`, `grid`, `rectangle`, `project`, `match_seams`, `cut_angle`; `false` shuts them) and `shape_panel` scrolls `unwrap`, `shape` or `symmetry` into view. The `ui` query's `uv.shape` reports the settings, the stretch the last Unwrap again left, the part's mirror plane and share paired, the edges Cut by angle would cut while its options are open, and the selection's box. |
| | `{"op":"ui","uv":{"mode":"vertices","select_side":"+x"}}` | Symmetry: `symmetrize` and `snap_mirror` (`true`, or `plane` `auto`, `x`, `y`, `z`; `line` `vertical` or `horizontal`; `at` `layout`, `selection`, `fitted` (the line the layout is nearest symmetric about, through an island's places on the plane) or `cursor` (through the 2D cursor); `source` `auto`, `plus`, `minus`; `both_ways`); `select_side` selects what is on one side of the part's middle, `+x`, `-x`, `+y`, `-y`, `+z` or `-z`, in the mode there is; `select_mirror` (`true`, or `{"add":true}`) selects the mirror image of the selection. |
| | `{"op":"uv_layout","node":12,"path":"C:/work/shell.svg","line":"#204080","transparent":true}` | A part's layout written as a picture, the application's as the headless session's; see `docs/scripting-api.md`. |
| `ui` | `{"op":"query","what":"ui"}` | Shows what is open, and how far the viewport's picture has got: `viewport_samples`, and `viewport_preparing` while Cycles prepares the graphics card and has shown nothing, and `viewport_standing_in` while Cycles' view renders on CUDA or the processor until the card's programs are built (once after an update). `view_moves_by_hand` counts the times the view was found somewhere other than where the last request left it: the person's own orbits, pans and zooms, their Frame buttons, a studio they clicked, their undo. Nothing a request does to the camera adds to it. A client that keeps the count from its last look knows, when it has risen, that the view is where the person wants it. |
| `screenshot a.png viewport` | `{"op":"screenshot","path":...,"viewport":true}` | Captures just the viewport rather than the whole window. |
| `screenshot a.png graph` | `{"op":"screenshot","path":...,"window":"graph"}` | Captures one of the other windows: `render`, `graph`, `shortcuts`, `connect` or `uv` (the UV editor). They are windows of their own, so the main window's screenshot no longer shows them. Refused if that window is not open. |
| `livelink` | `{"op":"livelink","message":"sync",...}` | A modelling application's scene, pushed as it changes: `hello`, `sync` (upserts and deletes as one undo step, matched objects keeping their Tequila materials) and `camera`. See `docs/livelink-protocol.md`. |
| `export web path=site` | `{"op":"export","format":"web","path":"site","live":true,"photos":false}` | Writes the configurator as a static web folder (live 3D, and with `photos` a queued render of every combination into it); `format` `glb` writes what is shown as a glTF binary instead, `usd` as a USD stage (`.usda`), `usdz` as a USDZ package for AR on an iPhone, iPad or Vision Pro (real size, standing on the ground, materials baked to preview surfaces); `spin` renders a spin viewer into a new `spin` folder under `path` (`columns` 36, `rows` 1, `tilt` 15 degrees, `transparent`). Returns the size, any warnings, and the photo jobs. |
| `queue 1920x1080 256 name=Hero` | `{"op":"queue",...}` | Starts a background render with the document's render settings; it does not block the app. `engine=cycles-gpu` (or `cycles-cpu`, `tequila`, `tequila-gpu`) picks the engine for this job; `tequila-gpu`, Tequila's renderer on the graphics card (experimental), renders there where the card makes the processor's picture, and on the processor otherwise, the job's `message` saying which and why. `configurations=true` queues one job per valid combination of the configurator instead, each captured as that combination, named by `{configuration}` in the filename. `studio=Right` (a name or an index) renders one Studio - one view - as it says, and leaves the scene as it was; `studios=true` queues every Studio, one job each, named by `{view}` (the Studio's file-name suffix or name; `{studio}` is the same, and `{product}` is the product's top group's name). `network=true` sends the render (or with `configurations`, every combination) to the render nodes set up in the Render window's Network rendering section instead; the files land in the render folder as they finish, and appear in the Render window. |
| `jobs` / `stop` | `{"op":"query","what":"jobs"}` / `{"op":"stop"}` | Shows queue progress and output files, or stops the current job. A stopped job still saves its image, and the jobs waiting behind it start. `{"op":"stop","job":7}` stops one job by its id - the one rendering is stopped, one still waiting is taken out of the queue and writes nothing - and `{"op":"stop","all":true}` stops the one rendering and takes out every job waiting. A job paused in the Render window says `Paused` as its `message`; stopped, it still saves its image. |
| | `{"op":"ui","render_view":{"zoom":"100%","at":[0.5,0.5],"pause":true}}` | The Render window's stage, as its toolbar sets it. `zoom` is `"fit"`, a percentage (`"100%"` is one pixel of the render to one pixel of the screen, whatever the display's scaling) or screen pixels to a pixel of the render (`2` is 200%), from 1/16 to 32; `at` is the point of the picture at the stage's middle, as fractions of its width and height, held so the picture's edges stay at the stage's. A zoom opens the window. `pause` holds the render in progress after the pass it is on - its samples kept, the queue waiting behind it - and `false` lets it carry on from them; refused with nothing rendering, and for a render that cannot carry on where it was: a wireframe, and a Cycles render with a time limit, which Cycles times on a clock of its own. `query ui` reports `render_view`: the `zoom` (`"fit"` or the number), `at`, and whether the render is `paused` and `held` (its pass done). |
| | `{"op":"queue","frames":true,"first":0,"last":11}` | The turntable's or exploded view's frames (`animation.set`), one job each, the product turned and its parts as far apart as each frame says (`animation.explode`) and the scene left as it was; numbered by `{frame}` in the file name, which is added when the template names none. A frame whose file is already in the folder is left out, so a stopped turntable is finished by asking again. Answers with the `jobs`, their `count` and `already_rendered`. |
| `changes` | `{"op":"query","what":"history"}` | Shows what undo and redo would do, and whether there is unsaved work. |
| | `{"op":"material","action":"guide"}` | Materials of your own from a short JSON recipe: `guide` (the format, every pattern, tested examples), `preview` (a picture of a recipe on a ball, the scene untouched), `create`, `update`, `recipe` (any material back as one) and `save`. Python: `fs.recipes`. See `docs/materials-authoring.md`. |
| | `{"op":"material","action":"tint","material":4,"color":"#1f4d2b"}` | The same material in another colour, wherever its colour is kept. One undo step. See [Tinting a material](#tinting-a-material). Python: `fs.materials['Seat'].tint('#1f4d2b')`. |
| | `{"op":"plugin","action":"write","plugin":"my.x","files":{...}}` | Plugins made and driven by a script or an AI app (`plugin` names it): `guide`, `list`, `write` (files into the person's plugins folder; a running one restarts), `enable` (asks the person, who confirms in the Plugins window), `run` (a command, with panel `values`), `log` (`lines`, and `total` for how many it has logged) and `restart`. Window only. See `docs/plugins.md`. |
| | `{"op":"open","path":"C:/work/kettle.tequila","discard":true}` / `{"op":"new"}` | Opens a project in place of this one (and lists it under File > Open recent), or starts a new one - the starter scene in the window, an empty one headless. Like `quit`, refused over unsaved work unless `save` or `discard` says what to do with it. Python: `fs.open_project(path)`, `fs.new_project()`. |
| `quit save` / `quit discard` | `{"op":"quit","save":true}` | Closes Tequila cleanly. It refuses while there is unsaved work unless you say which option to take. |

Undo, redo and quit cannot be part of a batch. A scripted camera move is its
own undo step. It never merges into an orbit you just made with the mouse.

In Python:

```python
with fs.batch() as b:                      # one undo step; nothing stays if one fails
    b.apply('material.set_type', material=2, type='velvet')
    b.look(view='front')
job = fs.queue(name='Hero', width=1920, height=1080, samples=256)['job']
print(fs.wait_for_job(job)['output'])
fs.quit(save=True)
```

Queue entries capture their scene, camera, materials and destination when
submitted. Later edits or switching projects do not change those renders.
Snapshots are currently held in memory: after restarting, unfinished entries
without a snapshot report a failure and must be queued again from their source
project. Tequila will not silently render the newly opened scene for an old job.

Restricted MCP access cannot apply `render.set_settings`, including inside a
batch, because it can redirect output files. Use `queue` to adjust resolution,
samples and denoising within the locally configured output location. The
built-in Assistant's own loop (API keys and local models) applies it, less
`output_directory` and `filename_template`: a block that would change either is
refused, and the fields a block leaves out stay as they are.

## The built-in Assistant

To ask for changes in plain language inside Tequila, using OpenAI, Claude,
Gemini, OpenRouter, Mistral, DeepSeek, xAI, Groq, a model on this computer
or your company's AI, see `docs/ASSISTANT.md`. It uses the same
scripting requests described here.

A script can drive the Assistant itself, to try a model or record what it
does: `{"op":"assistant","ask":"make the strap black velvet"}` sends a
request as though typed, `{"op":"assistant","stop":true}` stops it,
`{"op":"assistant","open":true}` shows the panel, and `{"op":"assistant"}`
alone answers with what it is doing: `working`, `phase` (`loading`,
`reading`, `thinking`, `writing`, `calling`, `tools`, `looking` or
`asking`), `doing` in words, `step`, `seconds`, `tokens`, the `chat`'s id
and `title`, who answers (`provider`, `model`, an agent's `settings` and
`account`), what an agent still needs (`setup`: `missing`, `installing`,
`sign in`, `signing in` or `failed`), where each agent stands while the
Connections window is open (`connections`; `{"op":"ui","connect":true}`
opens it), and the `transcript` as the panel shows it. Each
entry of the transcript has a `kind` (`you`, `said`, `thought`, `step`,
`running step`, `failed step`, `picture`, `asked`, `problem`, `note`) and
its `text`; an `asked` one has its `id`, `detail` and, once answered, its
`answer`. A `file` entry is one sent with the message before it.
`attached` lists what waits to be sent, each with a `kind` (`folder`,
`reading`, `ready`, `failed` or `to open`), its name as `text` and what it
is, or why it could not be read, as `detail`; `reading` is `true` until
all of it has been read. `suggestions` lists the ideas an empty chat
offers for the scene as it is, each with its `title`, `detail` and the
`ask` it sends. An `ask` sent while it works lines up, as what a person
types does: `queue` lists those waiting, each with its `id`, `text`, number
of `files`, and `on_its_way` once it is too late to change; `queue_goes`
says when they go, in words.

More for a script to set the panel up with, all optional and in one
request if wanted:

| Field | What it does |
|---|---|
| `use` | who answers: `"claude"`, `"chatgpt"`, `"gemini"`, or a connected provider's name or id |
| `new_chat` | `true` starts a new chat |
| `chat` | opens a past chat by its id |
| `suggestion` | sends one of the ideas an empty chat offers, by its number from 1 |
| `draw` | `true` and `false` start and stop drawing on the view; `{"marks": [...], "add": true}` puts marks on it and adds the picture to the message. A mark is `{"circle": [x, y, x, y]}`, `{"arrow": [x, y, x, y]}`, `{"line": [[x, y], ...]}` or `{"text": "more shine", "at": [x, y]}`, from 0 to 1 across and down the picture, with a `colour` of red, yellow, green or blue. While it is on, the answer's `drawing` has the number of `marks` and the parts `marked` |
| `queue` | what the row of a waiting message does, by its id: `{"remove": N}`, `{"edit": N}` (back in the message box), `{"send": N}` (now, stopping what it is doing) or `{"move": N, "to": 1}` |
| `answer` | `{"id": N, "allow": true}`: the person's answer to a question |
| `draft` | puts words in the message box, without sending them |
| `viewport` | `true` attaches the viewport's picture to the message |
| `attach` | a list of files and folders by their full paths, attached as though dropped on the chat; the next `ask` sends them |
| `clear` | `true` takes off what is attached |
| `drop` | `{"paths": [...], "at": [x, y], "hold": true}` holds files over the window at a point, as a drag does; without `hold` they are let go of there, on the chat or beside it; `{}` takes the drag away |
| `history` | shows or hides the list of past chats |
| `window` | `true` moves the panel into a window of its own (`screenshot` takes it as `"window": "assistant"`) |
| `install`, `retry` | the buttons of the card that says what an agent still needs |

Neither the Assistant's own tools nor a restricted MCP connection can send
it, and it cannot be part of a batch.

## Plugins

A script that should live in Tequila's own menus - with a panel of fields,
told when the selection changes - is a plugin: a folder with a
`plugin.json` and a Python file, run by Tequila against this same API. See
`docs/plugins.md` (`PLUGINS.md` beside a packaged Tequila). The material
library is reachable from scripts too: `docs/materials-authoring.md`.

## Connecting an AI app (MCP)

### Tinting a material

"This leather, but dark green" is one request:

```json
{"op": "material", "action": "tint", "material": 4, "color": "#1f4d2b"}
```

It is there because a material's colour is often not in `base_color`. Of
the 599 presets the library ships, 316 keep theirs inside a pattern: a
leather's brown is in a node that multiplies its grain, a denim's blue is
the three colours its threads are mixed from, a wood's is the stops of a
ramp. On those, `material.set_parameter` with `base_color` changes a value
nothing reads. `tint` finds every colour the material is seen by and moves
them together, and leaves everything else - the pattern, the grain, the
roughness, the bump - as it was.

The rule:

- **The colour asked for becomes the material's main colour.** That is what
  it glows with if it glows (`emission_color`), what it lets through if it
  is clear (`transmission_color`), and its `base_color` otherwise. Under a
  pattern it is the pattern's own colour nearest the value the material
  names - the blue thread of an Oxford cloth, not the white one.
- **The rest of the family keeps its relation to it**: as much lighter or
  darker, as much more or less saturated, as far round the colour wheel.
  A leather's creases stay darker, a denim's pale threads paler, a suede's
  sheen (`fuzz_color`) and a wax's inner glow (`subsurface_color`) follow.
  A pattern keeps its contrast and is not flattened to one colour.
- **A colour of another family is left exactly as it is.** Beside a
  coloured main colour the family is what shares its hue, so white threads
  stay white and the black carbon in a carbon-and-aramid weave stays black.
  Beside a grey one the family is the greys, so a black leather made green
  is green in its creases too, and the rust on a grey steel stays rust.
- **A metal is matched as it is seen**: its measured metal times its base
  colour. A metal reflects no more than the metal under the tint does, so a
  colour brighter than that comes out as near as it gets, and the answer
  says so.
- **A clear material stays as clear as it was.** Its colour is what one
  `transmission_depth` of it lets through, and a part several times that
  thick is far darker. So one that already has a colour has the new colour
  thinned, as a dye is, until it takes as much out of the light as the old
  one did: a pale blue acrylic asked for in amber is a pale amber acrylic,
  and the answer gives the colour it came to. A clear glass, with no depth
  of colour to keep, takes the colour as given.
- **A colour that is only a grey level** - a pattern of numbers wired
  straight into the colour, as a cast iron's mottle is - is given a colour
  node to hold the tint, and looks the same until it is tinted.

`color` is a hex sRGB string, converted as every colour picker converts
it, or three numbers already in the rendering space.

The answer says what was changed:

```json
{"material": 4, "name": "Denim Indigo", "parts": 1,
 "color": "#8c2f2a", "was": "#4c6390",
 "changed": [{"parameter": "base_color", "colors": 3, "in": "pattern"},
             {"parameter": "fuzz_color", "colors": 1, "in": "value"}]}
```

`color` is the main colour now and `was` what it was, as hex sRGB.
`changed` lists each parameter with how many of its colours moved and
whether they sit `in` the `pattern` driving it or in its own `value`;
`kept` counts colours of another family that were left. `notes`, when
there is anything to say, says it in words: that several parts share the
material and all changed (`material.unlink` a part first to change it
alone), that a metal could not be as bright as asked, that a clear material
was kept as clear as it was, that part of the colour is a picture's and was
left.

A material with no colour of its own is refused, and nothing is changed:

    `Soap Film` has no colour to change: a Thin Film material has no colour of its own
    `Label` has no colour to change: its `base_color` comes from a picture (a texture map), which a tint does not repaint

To put a preset on already tinted, give `library` `apply` a `color`:

```json
{"op": "library", "action": "apply", "name": "Leather Tan", "nodes": [12], "color": "#1f4d2b"}
```

The parts get a material of their own named for the colour
(`Leather Tan #1f4d2b`), so it is told from the library's own tan beside
it, and the same tint asked for twice is one material. The answer carries
the same `color`, `was` and `changed`, and the `material` id.

In Python:

```python
seat = fs.materials['Leather Tan']
seat.tint('#1f4d2b')                                   # one undo step
fs.library.apply('Denim Indigo', strap, color='#8c2f2a')
```

The arithmetic is `tequila_materials::tint`, done in Oklab so that equal
steps look equal. `every_shipped_preset_tints_or_says_why_not` tints all
599 shipped presets and holds each to come out the colour asked for, still
compile, and stay put when tinted the same colour again.

Tequila's command-line program is a Model Context Protocol server:
`tequila-cli --mcp`. It lets an AI app use Tequila directly, and needs
nothing else installed - no Python. MCP apps that launch local servers can
start it: the Claude app, Claude Code, Cursor, VS Code with GitHub Copilot,
OpenAI's Codex, Gemini CLI, Windsurf, LM Studio and others. Its tools
cover reading the scene, applying commands and batches, undo, camera, panels,
background renders, screenshots, the material library (`tequila_library`
searches it, `tequila_library_apply` puts a preset on parts, in another
colour with `color`), a material in another colour wherever its colour is
kept (`tequila_material_tint`), one command's
fields and example (`tequila_command`), the guide a page at a time
(`tequila_guide`), one part of the project or one node (`tequila_read`),
simple shapes (`tequila_add_shape`),
procedural materials from recipes (`tequila_material_*`) and writing
plugins (`tequila_plugin_*`). `tequila_screenshot` takes `window` (`uv`,
`graph`, `render`, `preferences`) for one of the windows of their own, so
the UV editor and the Material Graph can be looked at.
**Screenshots, renders and material previews come back as images**, so the
assistant sees the result of what it did. Everything it
sends also appears in Tequila's console as it happens.

`tequila-cli --mcp --assistant MARK` is how Tequila's own chat panel starts
the bridge for an agent it runs: each request carries the mark, and
Tequila asks the person before one leaves the scene (`docs/ASSISTANT.md`).
It is not for other apps.

**Connecting an app:** in Tequila, open the Assistant, open the model
picker and click **Connections…**. Under *AI apps that can use Tequila*, each app Tequila finds has a
**Connect** button that adds Tequila to that app's settings, keeping
everything else there. The original is kept beside it as
`<file>.before-tequila`. A settings file that is not plain JSON, one with
comments say, is left alone and reported, for Tequila to be added by hand.

| App | Settings Tequila is added to | Then |
|---|---|---|
| Claude (desktop) | `claude_desktop_config.json`, every copy the app keeps | Quit it fully and open it again |
| Cursor | `~/.cursor/mcp.json` | Settings → MCP: turn Tequila on if asked |
| VS Code (GitHub Copilot) | `mcp.json` in VS Code's user folder, under `servers` | Copilot Chat, agent mode: Tequila's tools are in the tools list |
| Codex (OpenAI) | `~/.codex/config.toml`, a `[mcp_servers.tequila]` table | New sessions have the tools; `/mcp` lists them |
| Gemini CLI | `~/.gemini/settings.json` | New sessions have the tools; `/mcp` lists them |
| Windsurf | `~/.codeium/windsurf/mcp_config.json` | Refresh its MCP servers, or restart it |
| LM Studio | `~/.lmstudio/mcp.json` | Turn the tequila tools on in a chat, with a model that calls tools |
| Claude Code | none: **Copy the command** | Paste it into a terminal |

Claude Code's command is:

```powershell
claude mcp add tequila -- "C:/Users/you/AppData/Local/Programs/Tequila/tequila-cli.exe" --mcp
```

**Any other MCP app** (Zed, Cline, Continue, Jan, AnythingLLM and others):
**Copy the settings** gives the entry most of them read:

```json
{
  "mcpServers": {
    "tequila": {
      "command": "C:/Users/you/AppData/Local/Programs/Tequila/tequila-cli.exe",
      "args": ["--mcp"]
    }
  }
}
```

**ChatGPT** reaches MCP servers only over the internet. OpenAI's Secure MCP
Tunnel connects it to Tequila without opening anything on this computer to
the internet: see `docs/ASSISTANT.md`. Or connect an OpenAI key to Tequila's
own Assistant.

`python/tequila_mcp.py` is the same bridge in Python, standard library only,
for a checkout without a built `tequila-cli`.

**The guide** teaches an AI how to work in Tequila, and is written in
layers, because an answer of tens of thousands of characters is skipped and
the AI guesses instead:

- **The core** (`skills/tequila/SKILL.md`, under 7,200 characters): how to
  look, change, check a picture and undo, the library first, never a
  guessed field, and which page to open for which job. Every assistant has
  it before it starts: the skill's own first page, the instructions
  Tequila gives the agents in its chat, and the system text of its own
  loop are this one text.
- **A page for each area** (`skills/tequila/reference/`, each under 12,000
  characters): materials, recipes, graph, textures, labels, uv, scene,
  lighting, camera, variants, rendering, image, animation, fixing, files,
  plugins, app, scripting and shots. Each teaches the work in the order a
  person does it, with examples, and says plainly what cannot be done
  through the tools yet and where it is in the window.
- **`tequila_guide`** serves the pages from the binary: a topic in, one
  page out as text; no topic, the list of pages. The request is `guide`
  (`{"op":"guide","topic":"uv"}`; Python: `fs.guide('uv')`), answered by
  the application and by a headless session, and a page is found by other
  names it goes by (`nodes`, `decals`, `render`). So the Claude app reading
  the skill's folder, an AI app asking the bridge, and a local model in
  Tequila's own chat read the same words.

`crates/tequila-scripting/tests/skill_examples.rs` reads every JSON example
in the guide with the parsers Tequila itself uses, checks every tool call
against the tool's own list of what it takes, holds the core and each page
to its size, and checks that the pages there are, the pages the core names
and the pages one page sends its reader on to are the same.

The guide is also an Agent Skill (a folder with a `SKILL.md`), which the Claude
app, Claude Code, Codex and other apps read, and it ships as
`Tequila-Skill.zip` beside Tequila. In the Claude app: **Settings →
Capabilities → Skills → Upload skill** (the **Connections** window has
**Show the skill file**). For Claude Code and Codex, the window's **Add the
skill** unpacks it into `~/.claude/skills/tequila` or
`~/.codex/skills/tequila`.

`--restricted` (for anything reached from outside this computer) leaves out
the tools that reach beyond the open scene - raw requests, imports, saving
to the library, and every plugin tool - and refuses them if called by name.

Tequila has to be open, with its scripting channel on. The bridge finds it
through `~/.tequila/channel.json` and reconnects if Tequila is restarted. A
portable Tequila (a `portable.txt` beside the program) writes the file to
`data/channel.json` beside it instead, where its own `tequila-cli --mcp`
and the `python` folder inside it look.
The ChatGPT desktop app connects only to *remote* MCP servers over HTTP, which
this local bridge is not. For ChatGPT, use an agent that can run commands on
this computer, such as Codex, together with the Python client.

## Sending a model from another application

`Tequila --send <model file>` is what a modelling application's "Send to
Tequila" button runs (`integrations/` has ones for SolidWorks and ZBrush).
If Tequila is open, the model sent from that file before is updated from it,
keeping its materials, labels and names; a file not sent before is imported
and framed. If Tequila is not open, it starts one with the file, on its own,
and returns. It prints one line (`updated`, `imported` or `started Tequila
with`, and the file) and exits 0, or 1 with the reason. The
model is found again by the file it records, so a bridge writes each
document to the same path every time. On a Mac the program is
`Tequila.app/Contents/MacOS/Tequila`.

## Wire protocol

Read `~/.tequila/channel.json` locally for `port`, `token`, and `pid`
(`data/channel.json` beside a portable Tequila's program; `tequila.discovery_file()`
says which). Connect to `127.0.0.1:port`, sending one UTF-8 JSON object per newline:

```json
{"id":1,"token":"<read locally>","op":"query","what":"context"}
```

Replies contain the same `id`, `ok`, and either `result` or `error`.
The Python client checks protocol/PID and matches replies. Pass `expected_pid`
when multiple app instances may be open; discovery points to the last instance
started. Keep the token local. This is a local control API, not a remote service.

For separate instances, launch the app with `TEQUILA_CHANNEL_FILE` set to a
distinct absolute discovery-file path, then use `Client(discovery=that_path)`.
This avoids replacing another session's default discovery file.

Operations:

| Operation | Fields | Result/behavior |
|---|---|---|
| `ping` | none | App, protocol, PID |
| `query` | `what` | api, context, scene, nodes, materials, selection, camera, commands |
| `apply` | `command` object | Journal command, one separate undo step. A command that cannot be read is refused with why and with an example of how it is written; a name that is no command, with the ones it might have meant. `scene.set_visibility` and `scene.set_locked` refuse a state with no `value` (it used to read as false, which hid the part). A `scene.set_shape` from a script may leave `mesh` out: the application builds the new shape under a mesh of its own, and does so too when the mesh named is the one the part has, since the viewport keeps what it built for a mesh by its key. |
| `select` | `nodes`: integer IDs | Replace selection; rejects invalid IDs |
| `frame` | `all`: boolean, default true | Frame all or selection |
| `import` | `path`, optional `parent`, optional `up` | Import a model. `up` says which way up the file was drawn (`file`, `y`, `z`, `x`, `-y`, `-z`, `-x`): `z` stands a CAD model drawn Z up upright; without it, the setting File › Up axis of imports decides. Read on a thread of its own, as the File menu's import is: the window goes on drawing, and other clients are answered, while a big CAD file reads; the reply comes once the model is in the scene. Inside a `batch` it is read where it stands, so the batch stays one undo step. |
| `reimport` | optional `node` (a node of the model; the selection otherwise), optional `path` (the file it records otherwise), optional `tessellation` (`draft`, `medium`, `high`, `ultra`, `detail 55`) | Update an imported model from a newer version of its file, keeping materials, labels and names; returns `matched`, `added` and `removed` (hidden). A CAD model is divided at the tessellation it already has (Medium if it records none); `tessellation` changes it, and with no `path` divides again from the CAD data kept in the project, when there is some |
| `texture_set` | `path` (a folder, a ZIP, or one of its maps), optional `nodes` | Make materials from a PBR texture pack and put the first on `nodes`, or on the selection |
| `preferences` | optional `set` {setting: value}, `reset` (`"all"`, a page, a setting, or a list of settings); optional `page`, `search`, `brief` (one page's settings, those matching words, and a short answer: the pages there are, or after a change only what changed) | The application's own settings, as Edit › Preferences shows them (`docs/04-UX-SPEC.md` §12), kept between sessions. With nothing asked, every setting: `key` (`viewport.gizmo_size`), `page`, `group`, `label`, `help`, `kind` (`toggle`, `number` with `min` and `max`, `choice` with `options`, `folder`, `devices` with `options`: the processor and graphics cards here, `cpu` and `gpu:` with each card's name), `value` and `default`. A `devices` setting (`rendering.view_devices`, `rendering.final_devices`) takes `auto` - Tequila chooses - or some of its options between semicolons: `{"set": {"rendering.final_devices": "gpu:NVIDIA GeForce RTX 3060"}}`. `set` checks every value before taking any - a number is held to its range, a choice must be one of its options - and each acts at once, as in the window. `reset` puts back everything, a page's settings (`general`, `interface`, `viewport`, `navigation`, `keyboard`, `rendering`, `import`, `folders`, `updates`) or the ones named. The reply is every setting afterwards, and `shortcuts`: every keyboard shortcut's `key` (`shortcut.edit.undo`), `group`, `label`, its `keys` as they are (`["Ctrl + Y", "Ctrl + Shift + Z"]`) and its `default`. A shortcut is set like a setting, from a key written out, a list of at most two, or `""` for none - `{"set": {"shortcut.view.screenshot": "F12"}}` - and a key another action had is taken from it; modifiers are `Ctrl` (Cmd on a Mac), `Control` (a Mac's own), `Shift` and `Alt`. The window only; a headless session has no settings. Python: `fs.preferences(**{'viewport.gizmo_size': 150})`, `fs.preferences(reset='viewport')`. |
| `studio_kit` | `piece`: `softbox`, `strip`, `card` or `flag` | A photographer's piece added to the studio, sized to the product and placed for the active camera (the softbox up on its left, the strip behind on the right, the card low on the right, the flag beside the product on the left), facing the product, one undo step: Lighting › Add to the studio. The lights fall off to their edges and are hidden from the camera; the flag is a matte black part the camera never sees. Answers `{"node": id}`. |
| `substance` | `action`: `info` (`path`), `open` (`path`, optional `nodes`, `graph`), `set` (optional `material`, `values` {identifier: number, list or string}, `output_size` in pixels, `seed`, `preset`, `images` {identifier: path or null}, `reset`), `status` (optional `material`), `wait` (optional `timeout`, seconds), `tools` (optional `path`: the folder of Adobe's tools, or null to forget it) | Adobe Substance materials (`docs/02-MATERIAL-SYSTEM.md` §5.6). `info` describes a file's graphs, inputs (type, widget, default, range, choices), outputs (the map each becomes, or why it is unused) and presets, and whether Adobe's `sbsrender` was found; `open` makes it a material on the parts, one undo step; `set` is one `material.set_substance` step; `status` gives each Substance material's state (`rendered`, `waiting`, `rendering`, `failed`, `no_tools` with what to install, `missing`, `unreadable`) and its maps; `wait` blocks the window until renders finish. Headless (`tequila --serve`) answers `info` and `tools`; `tequila --substance-info FILE` prints `info` on the command line. Python: `fs.substance('open', path=..., nodes=[...])`. |
| `save` | optional `path` | Save the project |
| `screenshot` | `path`, optional `viewport` or `window`, optional `settle` (seconds, at most 60) | Deferred window PNG; one pending capture at a time. With `settle`, the capture waits that long at most for the viewport's picture to finish: in the Rendered view, until the picture shown is of that view, answers the newest request (so not the one from before the last change), and has gathered enough samples to look at (64, or 16 when the viewport denoises) or has mostly converged; a moment otherwise. When the time runs out it is taken as it is. `query ui` says how far the picture is: `picture_samples` and `picture_settled`. Python: `fs.screenshot('a.png', viewport=True, settle=12)`. |
| `add_shape` | `shape`: `plane`, `cube`, `cylinder`, `sphere`, `disc`, `backdrop` or `wall`; optional `width`, `depth`, `height`, `radius` (metres) | A simple shape as a new part, as Add › Shape adds one: beside what is in the scene, on the floor, sized to it unless sizes are given (`width` is a cylinder's, sphere's and disc's diameter, and may be written `diameter`, or as half of it, `radius`; on a backdrop `radius` is its curve). One undo step. The reply is the new part's `node` and its `size`. The window only. Python: `fs.add_shape('cylinder', width=0.3, height=0.15)`. |
| `help` | optional `command` | One command, for someone about to send it: its `fields`, an `example` exactly as `apply` takes it, and under `mind` or `parameters` what the example cannot say (a state's `value` is required; the environment's parameter names). Without `command`, every command's name. A wrong name is refused with the ones it might have meant. A page where `query commands` is the whole catalog. Python: `fs.help('scene.set_visibility')`. |
| `guide` | optional `topic` | One page of the guide to working in Tequila, as text (`crates/tequila-scripting/src/guide.rs`): `start` (the core), `materials`, `recipes`, `graph`, `textures`, `labels`, `uv`, `scene`, `lighting`, `camera`, `variants`, `rendering`, `image`, `animation`, `fixing`, `files`, `plugins`, `app`, `scripting`, `shots`. Without `topic`, the pages and a line about each. A name that is no page is refused with the pages there are. Python: `fs.guide('lighting')`. |
| `graph` | `action`: `catalogue` (optional `search`, `family`, `name`, `page`), `read` (`material`, optional `node`, `page`), `add` (`material`, `node`: a name from the catalogue; optional `settings`, `fields`, `inputs`, `label`), `set` (`material`, `node`: an id; `settings`, `fields`, `inputs`, `label`, `muted`), `connect` (`material`, `from`, optional `output`, optional `to` - the surface when absent - and `input`), `disconnect` (`material`, optional `node`, `input`), `remove` (`material`, `node`) | A material's node graph a node at a time (`crates/tequila-scripting/src/graph.rs`). The catalogue is every node a graph can hold, a page of a line each, or whole - purpose, inputs, outputs, settings, fields - for one named or a search that leaves three or fewer. Each change is one `material.set_graph`, one undo step, and is refused in words when the graph it would leave does not compile. Inputs are named as the editor shows them, a surface's by its parameter's key. |
| `uv` | `action`: `islands` (`node`, optional `set`, `page`), `cut` (`node`, optional `set`; `path`: points on the part in the world's metres, or `sharper_than` degrees with optional `islands`; optional `pack`, `reflatten`, `across`), `stitch` (`node`, `islands`) | A part's UV layout read island by island - number, box, share of the part, stretch, and where on the part it lies - and its seams cut and stitched by where they are (`uv.rs`). A cut or a stitch is the `uv.cut` or `uv.stitch` command it comes to, one undo step, and answers with the islands before and after. A path follows the mesh's edges; one with no edge to follow is refused. |
| `improve` | `node`; `subdivide` (1 to 3) or `shade` (degrees); optional `crease` | The parts at and under a node made finer or shaded again, as the Improve model window does; one undo step. With neither, the triangles there are and how many a subdivision would make. |
| `model_units` | `node`; optional `unit` (`mm`, `cm`, `in`, `ft`, `m`), `read_as` | The model a node belongs to, its numbers read in another unit, scaled about the middle of its base, as Units of this model does; one undo step. With no `unit`, its size now and in each unit. |
| `read` | optional `what`, `index`, `node` | One part of the project as it is saved, or one node of the tree: see "What an agent can understand". Python: `fs.read('cameras', index=0)`. |
| `library` | `action`: `search` (optional `search`, `category`, `limit`), `apply`, `save`, `import`, `export`, `delete` | The material library. `search` answers with the presets that have every word of `search` in their name, category, type, tags or description, those with them in their name first, 20 unless `limit` says: each as `name`, `category`, `type` and a line `about` it, with `found` and a `note` when there are more. With neither `search` nor `category`, the `categories` and how many presets each holds. It is the short way to find a preset: `query library` is every preset with its tags and files, a third of a million characters. The others are in `docs/materials-authoring.md`. Python: `fs.library.search('black leather')`. `apply` takes `name`, `nodes` (the selection without), `unlink` and `color`: with `color` the preset is put on in that colour, as under [Tinting a material](#tinting-a-material). It answers with the `material` the parts now have. |
| `render` | `path`, `width`, `height`, `samples`, `wireframe` | Synchronous PNG render. `"wireframe": true` draws the model's edges instead, with the project's Wireframe settings (`render.set_settings` → `wireframe: {edges: mesh\|model, hidden: faint\|hidden\|shown, line_width, line_colour, background_top, background_bottom}`): no ray tracing, a second or two at any size. The console's `render out.png 1920x1080 wireframe` and Python's `render(path, wireframe=True)` say the same. |
| `undo`, `redo` | none | Existing document history |

Paths refer to the app's computer. Python helpers resolve them absolutely.
Scripted PNG exports honor the document's denoising, guide prefilter, denoise
strength, firefly rejection and sample clamp settings. The reply includes
`denoised` so clients can verify filtering actually ran. A requested denoiser
failure is reported as an error rather than silently exporting a noisy image.
Camera commands, undo and redo update the viewport and export camera together;
adopting a saved camera preserves its exact orientation, including roll.
Textures remain external assets. Imported and shared materials should be
inspected before changing them. After creation/import/unlink/paste, query fresh IDs.
`material.paste` gives parts a copy of a material of their own in one step
(Paste material in the app), where `material.assign` shares the one material.
Failed commands are logged in the workspace. A script is not atomic: if its
fifth operation fails, its first four successful edits remain. Do not blindly
undo several steps if a person or another client edited in between.

## Current limits and next steps

- Python runs externally. There is no embedded editor or runtime, and no
  debugging or autocomplete for Python. The console has Tab completion for its
  own commands.
- `render` blocks the UI until it finishes. Use `queue` for anything larger than
  a preview: it renders in the background and reports progress through `jobs`.
- Screenshot replies only confirm that the capture is scheduled. The Python
  helper waits for a complete new PNG and refuses an existing output path, so it
  never returns a stale image.
- `render()` waits for the file with its own timeout (an hour by default,
  `timeout=` to change it), not the connection's, which is sized for edits.
- Requests are not retried automatically. A timeout can mean an edit completed
  but its reply never arrived. Reconnect and check the scene before retrying.
- There is no lock between clients and no revision-conditional write. Two
  scripts editing at once are applied in the order they arrive.
- A ChatGPT cloud conversation cannot reach this local API. Local MCP apps
  can reach it through `tequila_mcp.py`, and command-line agents through the
  Python client. Neither handles cloud credentials or messages.
