"""Every command in Tequila's catalog, as a Python call.

Generated from the build's command catalog by
`cargo run -p tequila-scripting --example bindings`. Do not edit: a test
fails when this falls behind the build.

Each call applies one command through the bus, as the same click would:
one undo step, journalled, validated. A field left out is left out of the
command, and Tequila says so if the command needs it.

    import tequila
    with tequila.open('kettle.tequila') as fs:
        fs.commands.material.set_type(material=2, type='velvet')
"""

CATALOG = (
    'material.add_decal',
    'material.set_decals',
    'scene.import',
    'scene.reimport',
    'scene.add_group',
    'scene.delete_nodes',
    'scene.split_parts',
    'scene.unwrap_uvs',
    'uv.cut',
    'uv.stitch',
    'uv.transform',
    'uv.reflatten',
    'uv.pack',
    'uv.straighten',
    'uv.even_density',
    'uv.add_set',
    'uv.copy_set',
    'uv.delete_set',
    'uv.move_set',
    'uv.set_positions',
    'uv.place_islands',
    'uv.set_pins',
    'scene.rename',
    'scene.set_shape',
    'scene.set_transform',
    'scene.set_visibility',
    'scene.set_layer_visibility',
    'scene.set_locked',
    'scene.set_rays',
    'scene.set_values',
    'scene.set_pivot',
    'scene.set_pattern',
    'scene.reparent',
    'scene.group',
    'scene.ungroup',
    'scene.set_metadata',
    'scene.set_uv_guides',
    'scene.set_units',
    'material.assign',
    'material.unlink',
    'material.paste',
    'material.set_parameter',
    'material.rename',
    'material.set_graph',
    'material.set_type',
    'material.set_texture',
    'material.set_procedural',
    'material.set_gradient',
    'material.set_mapping',
    'material.set_placement',
    'material.set_substance',
    'lighting.set_preset',
    'lighting.set_custom',
    'environment.set_parameter',
    'environment.set_pins',
    'environment.set_sky',
    'scene.add_light',
    'scene.set_light',
    'scene.add_cutaway',
    'scene.set_cutaway',
    'scene.set_measurements',
    'material.set_multi_materials',
    'scene.set_model_sets',
    'studio.set',
    'studio.apply',
    'studio.turn_product',
    'animation.set',
    'animation.explode',
    'configurator.set',
    'configurator.choose',
    'material.set_templates',
    'camera.add',
    'camera.remove',
    'camera.select',
    'camera.set',
    'camera.rename',
    'image.set_style',
    'image.set_color_management',
    'render.set_settings',
    'studio_preset.apply',
)

_UNSET = object()


class _Commands:
    def __init__(self, client):
        self._client = client

    def _apply(self, command, fields):
        return self._client.apply(command, **{k: v for k, v in fields.items() if v is not _UNSET})


class MaterialCommands(_Commands):
    """The `material.*` commands."""

    def add_decal(self, *, material=_UNSET, name=_UNSET, path=_UNSET, role=_UNSET):
        r"""`material.add_decal`: A label, an image projected onto a material. Artwork as PNG, JPEG, TIFF, TGA, BMP, WebP, GIF, JPEG XL, DDS, Photoshop (PSD, PSB) or SVG (drawn 4096 pixels on its long side, or more for a larger document, up to 8192); or a video (MP4, MOV and the rest the system plays), sent with `time` in seconds, whose frame then is the picture (kept under "Video frames" among Tequila's settings).

        { "command": "material.add_decal", "material": 1, "name": "Logo", "path": "logo.png", "role": "color" }
        """
        return self._apply('material.add_decal', {'material': material, 'name': name, 'path': path, 'role': role})

    def set_decals(self, *, decals=_UNSET, material=_UNSET):
        r"""`material.set_decals`: A material's whole stack of labels at once.

        { "command": "material.set_decals", "decals": [ { "enabled": true, "mapping": { "axis": "z", "blend_sharpness": 6, "flip_u": false, "flip_v": false, "offset": [0, 0], "pivot": [0, 0], "projection": "uv", "real_world_units": false, "rigid": true, "rotation": 0, "scale": [1, 1, 1], "uv_set": 0, "wrap_u": "repeat", "wrap_v": "repeat" }, "metallic": false, "name": "Logo", "opacity": 1, "roughness": 0.35, "texture": 1 } ], "material": 1 }
        """
        return self._apply('material.set_decals', {'decals': decals, 'material': material})

    def assign(self, *, material=_UNSET, nodes=_UNSET):
        r"""`material.assign`: One material on these nodes, linked: editing it changes every part it is on.

        { "command": "material.assign", "material": 1, "nodes": [2] }
        """
        return self._apply('material.assign', {'material': material, 'nodes': nodes})

    def unlink(self, *, node=_UNSET):
        r"""`material.unlink`: A node given its own copy of its material, so it can be edited alone.

        { "command": "material.unlink", "node": 2 }
        """
        return self._apply('material.unlink', {'node': node})

    def paste(self, *, material=_UNSET, nodes=_UNSET):
        r"""`material.paste`: A copy of `material` put on these nodes as a material of their own, in one step: Paste material. The copy is named as an unlinked one is (`Paint 2`) and shared by the parts it was pasted on together, so editing it changes none of the parts the original is on. A group stands for every part in it.

        { "command": "material.paste", "material": 1, "nodes": [3] }
        """
        return self._apply('material.paste', {'material': material, 'nodes': nodes})

    def set_parameter(self, *, material=_UNSET, parameter=_UNSET, value=_UNSET):
        r"""`material.set_parameter`: One parameter of a material, by its key (`base_color`, `specular_roughness`, ...).

        { "command": "material.set_parameter", "material": 1, "parameter": "base_color", "value": [0.2, 0.4, 0.8] }
        """
        return self._apply('material.set_parameter', {'material': material, 'parameter': parameter, 'value': value})

    def rename(self, *, material=_UNSET, name=_UNSET):
        r"""`material.rename`: A material's name.

        { "command": "material.rename", "material": 1, "name": "Anodized" }
        """
        return self._apply('material.rename', {'material': material, 'name': name})

    def set_graph(self, *, definition=_UNSET, material=_UNSET):
        r"""`material.set_graph`: The material's whole node graph, replaced.

        { "command": "material.set_graph", "definition": { "base_color": [0.5, 0.5, 0.5], "base_diffuse_roughness": 0, "base_metalness": 0, "base_weight": 1, "coat_color": [1, 1, 1], "coat_darkening": 1, "coat_ior": 1.5, "coat_roughness": 0.02, "coat_weight": 0, "displacement_detail": 0.0005, "edge_radius": 0, "edge_samples": 8, "emission_color": [1, 1, 1], "emission_luminance": 0, "flake_color": [0.9, 0.9, 0.9], "flake_roughness": 0.3, "flake_size": 0.00005, "flake_spread": 0.3, "flake_weight": 0, "fuzz_clump": 0, "fuzz_color": [1, 1, 1], "fuzz_color_variation": 0.2, "fuzz_comb": 0, "fuzz_curl": 0.3, "fuzz_density": 0, "fuzz_lean": 0.35, "fuzz_length": 0.002, "fuzz_roughness": 0.3, "fuzz_thickness": 0.00004, "fuzz_weight": 0, "geometry_occlusion": 1, "geometry_opacity": 1, "geometry_thin_walled": false, "graph": { "decals": [], "links": [ { "from": 2, "socket": "param:specular_roughness", "to": 1 } ], "nodes": [ { "id": 2, "kind": "constant", "position": [0, 0], "value": { "float": 0.35 } } ], "output": 1 }, "id": "mat_00000001", "medium_priority": 0, "metal_ior": { "k": [7.475, 6.4, 5.303], "n": [1.345, 0.965, 0.617] }, "name": "graph", "specular_color": [1, 1, 1], "specular_ior": 1.5, "specular_rotation": 0, "specular_roughness": 0.2, "specular_roughness_anisotropy": 0, "specular_weight": 1, "subsurface_color": [0.8, 0.8, 0.8], "subsurface_radius": [1, 1, 1], "subsurface_scatter_anisotropy": 0, "subsurface_weight": 0, "thin_film_ior": 1.4, "thin_film_thickness": 500, "thin_film_weight": 0, "transmission_color": [1, 1, 1], "transmission_depth": 0, "transmission_dispersion_abbe": 0, "transmission_scatter": [0, 0, 0], "transmission_scatter_anisotropy": 0, "transmission_tint": [1, 1, 1], "transmission_weight": 0, "type": "diffuse", "volume_density": 1, "volume_emission_color": [1, 1, 1], "volume_emission_strength": 0 }, "material": 1 }
        """
        return self._apply('material.set_graph', {'definition': definition, 'material': material})

    def set_type(self, *, material=_UNSET, type=_UNSET):
        r"""`material.set_type`: A material's type (plastic, metal, glass, velvet, ...), keeping what carries over.

        { "command": "material.set_type", "material": 1, "type": "glass_solid" }
        """
        return self._apply('material.set_type', {'material': material, 'type': type})

    def set_texture(self, *, color_space=_UNSET, material=_UNSET, param=_UNSET, path=_UNSET, role=_UNSET):
        r"""`material.set_texture`: Drive a parameter from a texture, or stop driving it. This is §4.2's "enabling the texture toggle next to a parameter inserts a Texture Map node connected to that input" — one command, because from the user's side it is one action and has to undo as one.

        { "color_space": "srgb", "command": "material.set_texture", "material": 1, "param": "base_color", "path": "maps/panel.png", "role": "color" }
        """
        return self._apply('material.set_texture', {'color_space': color_space, 'material': material, 'param': param, 'path': path, 'role': role})

    def set_procedural(self, *, material=_UNSET, param=_UNSET, procedural=_UNSET, seed=_UNSET):
        r"""`material.set_procedural`: Drive a parameter from a procedural pattern rather than from a file. `None` detaches, leaving the literal, exactly as a texture does.

        { "command": "material.set_procedural", "material": 1, "param": "base_color", "procedural": { "basis": "perlin", "frequency": 4, "gain": 0.5, "kind": "noise", "lacunarity": 2, "octaves": 4 }, "seed": 7 }
        """
        return self._apply('material.set_procedural', {'material': material, 'param': param, 'procedural': procedural, 'seed': seed})

    def set_gradient(self, *, gradient=_UNSET, material=_UNSET, param=_UNSET):
        r"""`material.set_gradient`: The colour ramp a parameter's procedural is read through.

        { "command": "material.set_gradient", "gradient": [ { "at": 0, "color": [0.05, 0.05, 0.05] }, { "at": 1, "color": [0.8, 0.8, 0.8] } ], "material": 1, "param": "base_color" }
        """
        return self._apply('material.set_gradient', {'gradient': gradient, 'material': material, 'param': param})

    def set_mapping(self, *, axis=_UNSET, blend_sharpness=_UNSET, flip_u=_UNSET, flip_v=_UNSET, material=_UNSET, offset=_UNSET, param=_UNSET, pivot=_UNSET, projection=_UNSET, real_world_units=_UNSET, rigid=_UNSET, rotation=_UNSET, scale=_UNSET, uv_set=_UNSET, wrap_u=_UNSET, wrap_v=_UNSET):
        r"""`material.set_mapping`: How a parameter's texture is laid onto the surface: the projection, the scale, the rotation and the rest of §5.3's shared controls.

        { "axis": "z", "blend_sharpness": 6, "command": "material.set_mapping", "flip_u": true, "flip_v": false, "material": 1, "offset": [0, 0], "param": "base_color", "pivot": [0, 0], "projection": "uv", "real_world_units": false, "rigid": false, "rotation": 0.5, "scale": [1, 1, 1], "uv_set": 1, "wrap_u": "repeat", "wrap_v": "repeat" }
        """
        return self._apply('material.set_mapping', {'axis': axis, 'blend_sharpness': blend_sharpness, 'flip_u': flip_u, 'flip_v': flip_v, 'material': material, 'offset': offset, 'param': param, 'pivot': pivot, 'projection': projection, 'real_world_units': real_world_units, 'rigid': rigid, 'rotation': rotation, 'scale': scale, 'uv_set': uv_set, 'wrap_u': wrap_u, 'wrap_v': wrap_v})

    def set_placement(self, *, material=_UNSET, offset=_UNSET, scale=_UNSET, turn=_UNSET):
        r"""`material.set_placement`: Where the whole material sits on its parts: an offset in scene units along the part's own axes, a turn in degrees about its X, Y and Z, and a size (2 is twice as big). Every pattern and every projected picture in the material's graph follows it at once - wood grain, carbon weave, brushed lines, a box-mapped picture - on every part that wears the material; a picture laid on by the UVs keeps to its UV layout.

        { "command": "material.set_placement", "material": 1, "offset": [0.01, 0, -0.005], "scale": 1.5, "turn": [0, 0, 30] }
        """
        return self._apply('material.set_placement', {'material': material, 'offset': offset, 'scale': scale, 'turn': turn})

    def set_substance(self, *, material=_UNSET, substance=_UNSET):
        r"""`material.set_substance`: A Substance material's file, graph and input values (`docs/02` §5.6), or `null` to make it an ordinary material that keeps the maps it has.

        { "command": "material.set_substance", "material": 1, "substance": { "file": "materials/bricks.sbsar", "file_hash": "9e3779b97f4a7c15", "graph": "pkg://bricks", "images": {}, "maps": {}, "values": { "$outputsize": "10,10", "brick_color": "0.6,0.25,0.15,1" } } }
        """
        return self._apply('material.set_substance', {'material': material, 'substance': substance})

    def set_multi_materials(self, *, multi_materials=_UNSET):
        r"""`material.set_multi_materials`: The whole list, and the active variant of each assigned to its parts.

        { "command": "material.set_multi_materials", "multi_materials": [ { "active": 0, "id": 7, "name": "Colourways", "parts": [2], "variants": [ "mat_00000001" ] } ] }
        """
        return self._apply('material.set_multi_materials', {'multi_materials': multi_materials})

    def set_templates(self, *, templates=_UNSET):
        r"""`material.set_templates`: The list of Material Templates. Applying one is ordinary assignments, grouped.

        { "command": "material.set_templates", "templates": [ { "name": "Fasteners", "rules": [ { "match": "name", "material": "mat_00000001", "pattern": "bolt*" }, { "color": [0.25, 0.25, 0.25], "match": "colour", "material": "mat_00000001", "tolerance": 0.05 }, { "key": "layer", "match": "metadata", "material": "mat_00000001", "pattern": "HARDWARE" }, { "match": "material", "material": "mat_00000001", "pattern": "Steel*" } ] } ] }
        """
        return self._apply('material.set_templates', {'templates': templates})


class SceneCommands(_Commands):
    """The `scene.*` commands."""

    def import_(self, *, payload=_UNSET):
        r"""`scene.import`: A model read from a file, its nodes, meshes and materials added as one step.

        { "command": "scene.import", "payload": { "materials": [ { "base_color": [0.5, 0.5, 0.5], "base_diffuse_roughness": 0, "base_metalness": 0, "base_weight": 1, "coat_color": [1, 1, 1], "coat_darkening": 1, "coat_ior": 1.5, "coat_roughness": 0.02, "coat_weight": 0, "displacement_detail": 0.0005, "edge_radius": 0, "edge_samples": 8, "emission_color": [1, 1, 1], "emission_luminance": 0, "flake_color": [0.9, 0.9, 0.9], "flake_roughness": 0.3, "flake_size": 0.00005, "flake_spread": 0.3, "flake_weight": 0, "fuzz_clump": 0, "fuzz_color": [1, 1, 1], "fuzz_color_variation": 0.2, "fuzz_comb": 0, "fuzz_curl": 0.3, "fuzz_density": 0, "fuzz_lean": 0.35, "fuzz_length": 0.002, "fuzz_roughness": 0.3, "fuzz_thickness": 0.00004, "fuzz_weight": 0, "geometry_occlusion": 1, "geometry_opacity": 1, "geometry_thin_walled": false, "id": "mat_00000001", "medium_priority": 0, "metal_ior": { "k": [7.475, 6.4, 5.303], "n": [1.345, 0.965, 0.617] }, "name": "Shell", "specular_color": [1, 1, 1], "specular_ior": 1.5, "specular_rotation": 0, "specular_roughness": 0.2, "specular_roughness_anisotropy": 0, "specular_weight": 1, "subsurface_color": [0.8, 0.8, 0.8], "subsurface_radius": [1, 1, 1], "subsurface_scatter_anisotropy": 0, "subsurface_weight": 0, "thin_film_ior": 1.4, "thin_film_thickness": 500, "thin_film_weight": 0, "transmission_color": [1, 1, 1], "transmission_depth": 0, "transmission_dispersion_abbe": 0, "transmission_scatter": [0, 0, 0], "transmission_scatter_anisotropy": 0, "transmission_tint": [1, 1, 1], "transmission_weight": 0, "type": "plastic", "volume_density": 1, "volume_emission_color": [1, 1, 1], "volume_emission_strength": 0 } ], "meshes": [ { "data": "RlNNRVNIAAABAAAAAwAAAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgD8AAIA/AAAAAAAAAAAAAAAAAAAAAAAAgD8AAAAAAAAAAAAAAAAAAIA/AAAAAAAAAAABAAAAAgAAAAAAAAA=", "key": 1 } ], "nodes": [ { "children": [], "id": 50, "kind": "Group", "locked": false, "name": "X", "transform": [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1], "visible": true } ], "roots": [50], "textures": [ { "id": 7, "path": "maps/Leather037_Color.jpg", "role": "color" } ] } }
        """
        return self._apply('scene.import', {'payload': payload})

    def reimport(self, *, payload=_UNSET):
        r"""`scene.reimport`: An updated version of an imported model, matched to it part by part (`crate::reimport`).

        { "command": "scene.reimport", "payload": { "added": { "materials": [], "meshes": [ { "data": "RlNNRVNIAAABAAAAAwAAAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgD8AAIA/AAAAAAAAAAAAAAAAAAAAAAAAgD8AAAAAAAAAAAAAAAAAAIA/AAAAAAAAAAABAAAAAgAAAAAAAAA=", "key": 1 } ], "nodes": [ { "children": [], "id": 51, "kind": "Part", "layers": [ "Outer" ], "locked": false, "mesh": 1, "name": "Lid", "parent": 1, "path_key": "Bracket#1/Lid#1", "transform": [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1], "visible": true } ], "roots": [51] }, "hidden": [3], "updates": [ { "layers": [ "Outer", "Shell, inner" ], "material": 1, "mesh": 1, "metadata": { "Revision": "B" }, "node": 2, "path_key": "Bracket#1/Housing#1", "transform": [1, 0, 0, 0, 0, 1, 0, 0.5, 0, 0, 1, 0, 0, 0, 0, 1] }, { "metadata": {}, "node": 1, "path_key": "Bracket#1" } ] } }
        """
        return self._apply('scene.reimport', {'payload': payload})

    def add_group(self, *, name=_UNSET, parent=_UNSET):
        r"""`scene.add_group`: An empty group, under `parent` or at the top.

        { "command": "scene.add_group", "name": "Sub", "parent": 1 }
        """
        return self._apply('scene.add_group', {'name': name, 'parent': parent})

    def delete_nodes(self, *, nodes=_UNSET):
        r"""`scene.delete_nodes`: Nodes and everything under them, removed.

        { "command": "scene.delete_nodes", "nodes": [2, 3] }
        """
        return self._apply('scene.delete_nodes', {'nodes': nodes})

    def split_parts(self, *, node=_UNSET):
        r"""`scene.split_parts`: Turn one part into a group of parts, one per connected shell of its mesh. For the models that arrive as a single lump because the file had no way to say otherwise — an STL, an OBJ with no groups — which is the only way to get at the pieces afterwards.

        { "command": "scene.split_parts", "node": 2 }
        """
        return self._apply('scene.split_parts', {'node': node})

    def unwrap_uvs(self, *, cone_degrees=_UNSET, crease_degrees=_UNSET, in_place=_UNSET, margin=_UNSET, method=_UNSET, node=_UNSET, respect_cuts=_UNSET):
        r"""`scene.unwrap_uvs`: A part's surface laid out flat as its first UV set (`crate::uv`), so labels and textures can be placed on it anywhere; the sets it had move up one. With `respect_cuts`, the islands of its first set are kept, each laid out again whole. With `in_place`, the set it names is laid out again where it is - its islands kept, with `respect_cuts` - and no set moves. Each piece is laid out by `method`: `conformal`, or `least_stretch` from there.

        { "command": "scene.unwrap_uvs", "cone_degrees": 66, "crease_degrees": 60, "in_place": 1, "margin": 0.005, "method": "conformal", "node": 2, "respect_cuts": true }
        """
        return self._apply('scene.unwrap_uvs', {'cone_degrees': cone_degrees, 'crease_degrees': crease_degrees, 'in_place': in_place, 'margin': margin, 'method': method, 'node': node, 'respect_cuts': respect_cuts})

    def rename(self, *, name=_UNSET, node=_UNSET):
        r"""`scene.rename`: A node's name.

        { "command": "scene.rename", "name": "Renamed", "node": 2 }
        """
        return self._apply('scene.rename', {'name': name, 'node': node})

    def set_shape(self, *, mesh=_UNSET, node=_UNSET, shape=_UNSET):
        r"""`scene.set_shape`: A shape from Add › Shape given new dimensions: its mesh built again from them (`shape`: what it is, `width`, `depth`, `height` and a backdrop's curve `radius`, in metres) under the mesh key given.

        { "command": "scene.set_shape", "mesh": 12, "node": 2, "shape": { "depth": 0.9, "height": 0.63, "radius": 0.135, "shape": "backdrop", "width": 2.7 } }
        """
        return self._apply('scene.set_shape', {'mesh': mesh, 'node': node, 'shape': shape})

    def set_transform(self, *, transforms=_UNSET):
        r"""`scene.set_transform`: Takes a transform per node rather than one node, because moving a selection of six parts is one action and has to be one undo step. A shared transform would be meaningless — each part has its own place — so the pairs are explicit.

        { "command": "scene.set_transform", "transforms": [ { "matrix": [1, 0, 0, 1.5, 0, 1, 0, -2.25, 0, 0, 1, 0.125, 0, 0, 0, 1], "node": 2 } ] }
        """
        return self._apply('scene.set_transform', {'transforms': transforms})

    def set_visibility(self, *, states=_UNSET):
        r"""`scene.set_visibility`: A flag per node rather than one flag for all, so that "Isolate" — show these, hide everything else — is a single command and therefore a single undo step. Two commands would leave the user pressing Ctrl+Z twice for one menu item, with the first press appearing to do nothing.

        { "command": "scene.set_visibility", "states": [ { "node": 2, "value": false } ] }
        """
        return self._apply('scene.set_visibility', {'states': states})

    def set_layer_visibility(self, *, layer=_UNSET, visible=_UNSET):
        r"""`scene.set_layer_visibility`: Every node on a CAD layer, as the file named it, shown or hidden as one step.

        { "command": "scene.set_layer_visibility", "layer": "Construction", "visible": false }
        """
        return self._apply('scene.set_layer_visibility', {'layer': layer, 'visible': visible})

    def set_locked(self, *, states=_UNSET):
        r"""`scene.set_locked`: A lock per node: a locked node, and everything under it, refuses edits until unlocked.

        { "command": "scene.set_locked", "states": [ { "node": 2, "value": true } ] }
        """
        return self._apply('scene.set_locked', {'states': states})

    def set_rays(self, *, states=_UNSET):
        r"""`scene.set_rays`: Which rays see each node (`Rays`): camera, diffuse, glossy, transmission and shadow, and holdout; and `catcher`, which makes it a shadow catcher as the floor is.

        { "command": "scene.set_rays", "states": [ { "node": 2, "rays": { "camera": true, "diffuse": true, "glossy": false, "holdout": true, "shadow": true, "transmission": true } } ] }
        """
        return self._apply('scene.set_rays', {'states': states})

    def set_values(self, *, states=_UNSET):
        r"""`scene.set_values`: The colour and the number each node says of itself to its material (`PartValues`), read in the graph by Object Info's Color and Number.

        { "command": "scene.set_values", "states": [ { "colour": [0.8, 0.1, 0.05], "node": 2, "number": 2 } ] }
        """
        return self._apply('scene.set_values', {'states': states})

    def set_pivot(self, *, pivots=_UNSET):
        r"""`scene.set_pivot`: The point a node rotates and scales about.

        { "command": "scene.set_pivot", "pivots": [ { "at": [0.5, -1.25, 2], "node": 2 } ] }
        """
        return self._apply('scene.set_pivot', {'pivots': pivots})

    def set_pattern(self, *, group=_UNSET, pattern=_UNSET):
        r"""`scene.set_pattern`: A group made a pattern: one of its parts repeated along a line (`step` between copies) or around a circle (`centre`, `axis`, `angle` in radians), by copies that share its mesh and material. The copies it had are taken away and laid out again from the part as it is, under the ids given; without a pattern, they are taken away and the group and the part stay.

        { "command": "scene.set_pattern", "group": 1, "pattern": { "copies": [40, 41], "count": 3, "kind": "line", "source": 2, "step": [0.03, 0, 0] } }
        """
        return self._apply('scene.set_pattern', {'group': group, 'pattern': pattern})

    def reparent(self, *, index=_UNSET, node=_UNSET, parent=_UNSET):
        r"""`scene.reparent`: A node moved under another parent (or to the top), at `index` among its siblings or last.

        { "command": "scene.reparent", "index": 3, "node": 2, "parent": 1 }
        """
        return self._apply('scene.reparent', {'index': index, 'node': node, 'parent': parent})

    def group(self, *, name=_UNSET, nodes=_UNSET):
        r"""`scene.group`: Collect nodes under a new group.

        { "command": "scene.group", "name": "Fasteners", "nodes": [2, 3] }
        """
        return self._apply('scene.group', {'name': name, 'nodes': nodes})

    def ungroup(self, *, group=_UNSET):
        r"""`scene.ungroup`: Dissolve a group, promoting its children.

        { "command": "scene.ungroup", "group": 1 }
        """
        return self._apply('scene.ungroup', {'group': group})

    def set_metadata(self, *, key=_UNSET, node=_UNSET, value=_UNSET):
        r"""`scene.set_metadata`: One metadata field on a node, set, or removed with no value.

        { "command": "scene.set_metadata", "key": "Mass_g", "node": 2, "value": "42.1" }
        """
        return self._apply('scene.set_metadata', {'key': key, 'node': node, 'value': value})

    def set_uv_guides(self, *, guides=_UNSET, node=_UNSET):
        r"""`scene.set_uv_guides`: The guides on a part's UV layout, the whole list at once: lines across the layout at a place along `u` or `v`, which the UV editor's moves and handles snap to. Saved with the part; nothing that renders changes.

        { "command": "scene.set_uv_guides", "guides": [ { "u": 0.5 }, { "v": 0.25 } ], "node": 2 }
        """
        return self._apply('scene.set_uv_guides', {'guides': guides, 'node': node})

    def set_units(self, *, mode=_UNSET, unit=_UNSET):
        r"""`scene.set_units`: The unit lengths are shown in. They are stored in metres either way; `mode` says whether the scene keeps its size (`KeepSceneSize`) or keeps its numbers and is rescaled to them (`ScaleScene`), with its lights and cameras.

        { "command": "scene.set_units", "mode": "ScaleScene", "unit": "Inch" }
        """
        return self._apply('scene.set_units', {'mode': mode, 'unit': unit})

    def add_light(self, *, light=_UNSET, name=_UNSET):
        r"""`scene.add_light`: A light, under `parent` or at the top.

        { "command": "scene.add_light", "light": { "affects_diffuse": true, "affects_specular": true, "casts_shadows": true, "color": [1, 1, 1], "enabled": true, "height": 1, "intensity": 1500, "intensity_unit": "lm", "layer": 0, "shape": "Area", "two_sided": false, "visible_to_camera": true, "width": 1 }, "name": "Key" }
        """
        return self._apply('scene.add_light', {'light': light, 'name': name})

    def set_light(self, *, light=_UNSET, node=_UNSET):
        r"""`scene.set_light`: Every field of a light but its placement, which is the node's transform and goes through `scene.set_transform` like any other node's.

        { "command": "scene.set_light", "light": { "affects_diffuse": true, "affects_specular": true, "casts_shadows": true, "color": [1, 1, 1], "enabled": true, "falloff": 2, "inner_degrees": 12, "intensity": 400, "intensity_unit": "cd", "layer": 3, "outer_degrees": 30, "shape": "Spot", "temperature": 3200, "visible_to_camera": true }, "node": 2 }
        """
        return self._apply('scene.set_light', {'light': light, 'node': node})

    def add_cutaway(self, *, cutaway=_UNSET, name=_UNSET, parent=_UNSET, transform=_UNSET):
        r"""`scene.add_cutaway`: A cutaway volume, placed. The transform comes with it, because a cutter is sized to what it is meant to cut and a separate move would be a second undo step for one action.

        { "command": "scene.add_cutaway", "cutaway": { "cap": "color", "cap_color": [0.9, 0.2, 0.1], "enabled": false, "shape": "cylinder" }, "name": "Section", "parent": 1, "transform": [1, 0, 0, 0.5, 0, 1, 0, -1, 0, 0, 1, 2, 0, 0, 0, 1] }
        """
        return self._apply('scene.add_cutaway', {'cutaway': cutaway, 'name': name, 'parent': parent, 'transform': transform})

    def set_cutaway(self, *, cutaway=_UNSET, node=_UNSET):
        r"""`scene.set_cutaway`: Every field of a cutaway but its placement.

        { "command": "scene.set_cutaway", "cutaway": { "cap": "own", "enabled": true, "shape": "plane" }, "node": 2 }
        """
        return self._apply('scene.set_cutaway', {'cutaway': cutaway, 'node': node})

    def set_measurements(self, *, measurements=_UNSET):
        r"""`scene.set_measurements`: The whole list, as pins and decals are edited: adding, removing and hiding are all edits to the list.

        { "command": "scene.set_measurements", "measurements": [ { "a": { "node": 2, "point": [0.25, -1.5, 3] }, "b": { "point": [-2, 0.5, 0.125] }, "visible": false } ] }
        """
        return self._apply('scene.set_measurements', {'measurements': measurements})

    def set_model_sets(self, *, model_sets=_UNSET):
        r"""`scene.set_model_sets`: The sets, and which is shown.

        { "command": "scene.set_model_sets", "model_sets": { "active": 0, "sets": [ { "always_visible": true, "name": "Chassis A", "nodes": [1] } ] } }
        """
        return self._apply('scene.set_model_sets', {'model_sets': model_sets})


class UvCommands(_Commands):
    """The `uv.*` commands."""

    def cut(self, *, edges=_UNSET, node=_UNSET, reflatten=_UNSET, set=_UNSET):
        r"""`uv.cut`: A part's UV set `set` cut along edges of the part, each named by the mesh vertices at its two ends (`crate::uv::seams`): the pieces of an island it divides are moved apart, and with `reflatten` laid out flat again in place, which also opens a cut inside an island.

        { "command": "uv.cut", "edges": [ [0, 1], [1, 2] ], "node": 2, "reflatten": true, "set": 0 }
        """
        return self._apply('uv.cut', {'edges': edges, 'node': node, 'reflatten': reflatten, 'set': set})

    def stitch(self, *, edges=_UNSET, node=_UNSET, set=_UNSET):
        r"""`uv.stitch`: Islands of a part's UV set joined along seams, each named by the mesh vertices at its ends: the smaller island turned, scaled and moved onto the larger so the seam meets, and shut.

        { "command": "uv.stitch", "edges": [ [0, 1] ], "node": 2, "set": 0 }
        """
        return self._apply('uv.stitch', {'edges': edges, 'node': node, 'set': set})

    def transform(self, *, islands=_UNSET, matrix=_UNSET, node=_UNSET, pivot=_UNSET, set=_UNSET, vertices=_UNSET):
        r"""`uv.transform`: Islands, or vertices with every corner on the same place, moved by a 2 by 3 affine `matrix` (`[a, b, tx, c, d, ty]`: u' = a u + b v + tx) about a `pivot`: `origin`, `selection`, `islands` (each about its own middle) or a point `[u, v]`. Refused where it would fold the layout.

        { "command": "uv.transform", "islands": [0, 2], "matrix": [0, -1, 0.25, 1, 0, 0], "node": 2, "pivot": "islands", "set": 0, "vertices": [] }
        """
        return self._apply('uv.transform', {'islands': islands, 'matrix': matrix, 'node': node, 'pivot': pivot, 'set': set, 'vertices': vertices})

    def reflatten(self, *, islands=_UNSET, node=_UNSET, pins=_UNSET, repack=_UNSET, set=_UNSET):
        r"""`uv.reflatten`: Islands laid out flat again by conformal maps, their cuts kept, `pins` (mesh vertices) held where they are. With fewer than two pins an island keeps its place, size and turn; with `repack`, the whole layout is packed again after.

        { "command": "uv.reflatten", "islands": [1], "node": 2, "pins": [3, 7], "repack": false, "set": 0 }
        """
        return self._apply('uv.reflatten', {'islands': islands, 'node': node, 'pins': pins, 'repack': repack, 'set': set})

    def pack(self, *, islands=_UNSET, margin=_UNSET, node=_UNSET, normalize=_UNSET, orient=_UNSET, region=_UNSET, rotate=_UNSET, set=_UNSET):
        r"""`uv.pack`: Islands, all of them when none are listed, packed into the unit square or a `region` `[u0, v0, u1, v1]`, as large as they fit, `margin` apart: turned a quarter if `rotate` allows, `normalize`d to one density first, `orient`ed to their tightest box.

        { "command": "uv.pack", "islands": [], "margin": 0.01, "node": 2, "normalize": true, "orient": true, "region": [0.5, 0, 1, 0.5], "rotate": false, "set": 0 }
        """
        return self._apply('uv.pack', {'islands': islands, 'margin': margin, 'node': node, 'normalize': normalize, 'orient': orient, 'region': region, 'rotate': rotate, 'set': set})

    def straighten(self, *, edge=_UNSET, islands=_UNSET, node=_UNSET, set=_UNSET, to=_UNSET):
        r"""`uv.straighten`: Islands turned so their principal axis, or an `edge`, lies `horizontal`, `vertical` or whichever is `nearest`.

        { "command": "uv.straighten", "edge": [3, 4], "islands": [0], "node": 2, "set": 0, "to": "horizontal" }
        """
        return self._apply('uv.straighten', {'edge': edge, 'islands': islands, 'node': node, 'set': set, 'to': to})

    def even_density(self, *, islands=_UNSET, match=_UNSET, node=_UNSET, set=_UNSET):
        r"""`uv.even_density`: Islands scaled so each is as dense, texture to surface, as their average, or as the island `match` names.

        { "command": "uv.even_density", "islands": [0, 1, 2], "match": 1, "node": 2, "set": 0 }
        """
        return self._apply('uv.even_density', {'islands': islands, 'match': match, 'node': node, 'set': set})

    def add_set(self, *, node=_UNSET):
        r"""`uv.add_set`: A new UV set after a part's others: the part unwrapped, a layout to start from that does not fold.

        { "command": "uv.add_set", "node": 2 }
        """
        return self._apply('uv.add_set', {'node': node})

    def copy_set(self, *, from_=_UNSET, node=_UNSET, to=_UNSET):
        r"""`uv.copy_set`: A copy of a part's UV set `from`, put at `to` among them. The labels and textures of what the part wears follow the sets that move.

        { "command": "uv.copy_set", "from": 0, "node": 2, "to": 1 }
        """
        return self._apply('uv.copy_set', {'from': from_, 'node': node, 'to': to})

    def delete_set(self, *, node=_UNSET, set=_UNSET):
        r"""`uv.delete_set`: A part's UV set removed. The labels and textures of what the part wears follow the sets that move; one on the set removed reads the first.

        { "command": "uv.delete_set", "node": 2, "set": 1 }
        """
        return self._apply('uv.delete_set', {'node': node, 'set': set})

    def move_set(self, *, from_=_UNSET, node=_UNSET, to=_UNSET):
        r"""`uv.move_set`: A part's UV set `from` moved to `to` among them. The labels and textures of what the part wears follow it, and the sets it passes.

        { "command": "uv.move_set", "from": 1, "node": 2, "to": 0 }
        """
        return self._apply('uv.move_set', {'from': from_, 'node': node, 'to': to})

    def set_positions(self, *, node=_UNSET, set=_UNSET, uv=_UNSET, vertices=_UNSET):
        r"""`uv.set_positions`: UV vertices of a part's UV set put at new places: `vertices[i]`, by the layout's own number for it (`crate::uv::UvLayout::uv_vertices`), at `uv[i]`, `[u, v]`. What a tool that reshapes the layout - a path laid straight, an island laid out as a grid, relaxed, welded or mirrored, vertices lined up, one island's shape laid over another's - worked out, as one step, where no one affine map does it. Refused where it would fold the layout.

        { "command": "uv.set_positions", "node": 2, "set": 0, "uv": [ [0.25, 0.5], [0.75, 0.5] ], "vertices": [3, 7] }
        """
        return self._apply('uv.set_positions', {'node': node, 'set': set, 'uv': uv, 'vertices': vertices})

    def place_islands(self, *, islands=_UNSET, maps=_UNSET, node=_UNSET, set=_UNSET):
        r"""`uv.place_islands`: Islands of a part's UV set each moved whole by an affine map of its own, `maps` one `[a, b, tx, c, d, ty]` for each of `islands`: what arranging them comes down to (spread, sorted, sized alike, fitted, swapped, turned upright), as one step.

        { "command": "uv.place_islands", "islands": [0, 2], "maps": [ [1, 0, 0.1, 0, 1, 0], [0, -1, 1, 1, 0, 0] ], "node": 2, "set": 0 }
        """
        return self._apply('uv.place_islands', {'islands': islands, 'maps': maps, 'node': node, 'set': set})

    def set_pins(self, *, node=_UNSET, set=_UNSET, vertices=_UNSET):
        r"""`uv.set_pins`: The pinned vertices of a part's UV set `set`, the whole list at once, each by its mesh vertex (`crate::uv::pins`): held where they are when an island is laid out flat again, relaxed or reshaped round them. Saved with the part; nothing that renders changes.

        { "command": "uv.set_pins", "node": 2, "set": 0, "vertices": [3, 7] }
        """
        return self._apply('uv.set_pins', {'node': node, 'set': set, 'vertices': vertices})


class LightingCommands(_Commands):
    """The `lighting.*` commands."""

    def set_preset(self, *, preset=_UNSET):
        r"""`lighting.set_preset`: The lighting preset: performance, basic, product, interior or jewelry.

        { "command": "lighting.set_preset", "preset": "Interior" }
        """
        return self._apply('lighting.set_preset', {'preset': preset})

    def set_custom(self, *, config=_UNSET):
        r"""`lighting.set_custom`: The Custom panel's integrator configuration.

        { "command": "lighting.set_custom", "config": { "adaptive_sampling_threshold": 0.005, "caustics": true, "direct_lighting": true, "global_illumination": true, "ground_illumination": true, "interior_mode": true, "light_source_materials": true, "max_bounces": 12, "max_transmission_bounces": 16, "regularization_roughness": 0.09, "regularization_start_bounce": 3, "russian_roulette_start_bounce": 3, "shadows": true } }
        """
        return self._apply('lighting.set_custom', {'config': config})


class EnvironmentCommands(_Commands):
    """The `environment.*` commands."""

    def set_parameter(self, *, parameter=_UNSET, value=_UNSET):
        r"""`environment.set_parameter`: One parameter of the environment: brightness, rotation, background, ground and the like.

        { "command": "environment.set_parameter", "parameter": "rotation", "value": 0.75 }
        """
        return self._apply('environment.set_parameter', {'parameter': parameter, 'value': value})

    def set_pins(self, *, pins=_UNSET):
        r"""`environment.set_pins`: The whole stack at once.

        { "command": "environment.set_pins", "pins": [ { "angular_size": [0.18, 1.5], "blend": "add", "color": [1, 1, 1], "direction": [0.24999999, 0.86602545, -0.43301266], "enabled": true, "intensity": 4, "kind": "light", "lighting": true, "name": "Top strip", "roll": 0, "shape": "rectangle", "show_in_background": false, "softness": 0.35 }, { "angular_size": [0.6, 0.45000002], "blend": "over", "color": [1, 1, 1], "direction": [0.46986896, 0.19866933, -0.86008936], "enabled": true, "image": "window.png", "intensity": 1, "kind": "image", "lighting": true, "name": "Window", "roll": 0, "shape": "rectangle", "show_in_background": true, "softness": 0 }, { "angular_size": [6.2831855, 6.2831855], "blend": "over", "color": [1, 1, 1], "direction": [0, -1, 0], "enabled": true, "intensity": 1, "kind": "gradient", "lighting": false, "name": "Backdrop", "radial": true, "roll": 0, "shape": "rectangle", "show_in_background": true, "softness": 0, "stops": [ { "color": [0.1, 0.1, 0.1], "t": 0 }, { "color": [0.7, 0.7, 0.7], "t": 1 } ] } ] }
        """
        return self._apply('environment.set_pins', {'pins': pins})

    def set_sky(self, *, sky=_UNSET):
        r"""`environment.set_sky`: A physical sky, or `None` for an image.

        { "command": "environment.set_sky", "sky": { "ground_albedo": 0.2, "intensity": 1, "sun": [0.45, 0.574, -0.685], "sun_disc": true, "sun_intensity": 4, "turbidity": 2 } }
        """
        return self._apply('environment.set_sky', {'sky': sky})


class StudioCommands(_Commands):
    """The `studio.*` commands."""

    def set(self, *, studios=_UNSET):
        r"""`studio.set`: The list of Studios. Editing a Studio does not apply it.

        { "command": "studio.set", "studios": [ { "environment": { "background": { "color": [0.05, 0.05, 0.05], "image": null, "mode": "Environment" }, "brightness": 1, "contrast": 1, "ground": { "bounce": false, "bounce_color": [1, 1, 1], "bounce_contact_falloff": 0, "bounce_strength": 1, "enabled": true, "flatten": false, "occlusion_shadows": false, "product_light": true, "reflection_alpha": "coverage", "reflection_blur": 0, "reflection_fade_by": "height", "reflection_fade_distance": 0, "reflection_fresnel": false, "reflection_length": 1, "reflections": 0, "shadow_color": [0, 0, 0], "shadows": true, "size": 0 }, "height": 0, "image": null, "rotation": 1.25, "size": 0 }, "filename_suffix": "Right", "lights": [ { "enabled": false, "name": "Rim" }, { "enabled": true, "layer": 1 } ], "model_set": null, "name": "Hero", "product_yaw": -0.942478, "variants": [ { "active": 0, "multi_material": 7 } ] } ] }
        """
        return self._apply('studio.set', {'studios': studios})

    def apply(self, *, index=_UNSET):
        r"""`studio.apply`: Make the scene what a Studio says, in one step.

        { "command": "studio.apply", "index": 0 }
        """
        return self._apply('studio.apply', {'index': index})

    def turn_product(self, *, yaw=_UNSET):
        r"""`studio.turn_product`: Turn the product to `yaw` radians about its vertical axis, as a Studio's view or a frame of a turntable does; nothing else moves.

        { "command": "studio.turn_product", "yaw": 0.5 }
        """
        return self._apply('studio.turn_product', {'yaw': yaw})


class AnimationCommands(_Commands):
    """The `animation.*` commands."""

    def set(self, *, animation=_UNSET):
        r"""`animation.set`: The product turning, or its parts coming apart, over frames, or `None` for a still. Setting it moves nothing until a frame is shown.

        { "animation": { "fps": 24, "frames": 36, "interpolation": "linear", "keys": [ { "frame": 0, "product_yaw": 0 }, { "frame": 36, "product_yaw": 6.2831855 } ] }, "command": "animation.set" }
        """
        return self._apply('animation.set', {'animation': animation})

    def explode(self, *, amount=_UNSET):
        r"""`animation.explode`: Show the product `amount` apart with the animation's exploded view: 0 together, 1 each part as far as its move takes it. Each part moves by the difference from what it was shown at, in its own axes; 0 puts every part back where it stood.

        { "amount": 1, "command": "animation.explode" }
        """
        return self._apply('animation.explode', {'amount': amount})


class ConfiguratorCommands(_Commands):
    """The `configurator.*` commands."""

    def set(self, *, configurator=_UNSET):
        r"""`configurator.set`: The configurator: its options, rules and layout. Setting it does not apply a configuration.

        { "command": "configurator.set", "configurator": { "current": [0, 0], "options": [ { "choices": [ { "label": "Red", "swatch": [0.5, 0.05, 0.04], "target": 0 }, { "label": "Cream", "target": 1 } ], "drives": "material", "id": 1, "multi_material": 7, "name": "Body", "style": "swatches" }, { "choices": [ { "label": "Hero", "target": 0 } ], "drives": "studio", "id": 2, "name": "View", "style": "buttons" } ], "placement": "bottom", "rules": [ { "choice": 1, "kind": "excludes", "option": 1, "other": 2, "other_choice": 0 } ], "subtitle": "Pick a finish", "title": "Kettle" } }
        """
        return self._apply('configurator.set', {'configurator': configurator})

    def choose(self, *, choices=_UNSET):
        r"""`configurator.choose`: Show a configuration: every option's choice applied, in one step. Refused when it breaks a rule.

        { "choices": [0, 0], "command": "configurator.choose" }
        """
        return self._apply('configurator.choose', {'choices': choices})


class CameraCommands(_Commands):
    """The `camera.*` commands."""

    def add(self, *, camera=_UNSET):
        r"""`camera.add`: Save the current view as a new camera.

        { "camera": { "basis": [0.83205026, 0, -0.5547002, -0.13433959, 0.9702303, -0.20150937, 0.53818697, 0.24218413, 0.8072804], "dof": { "aperture": "Circular", "enabled": false, "f_number": 8, "focus_distance": 743.23615, "keep_focus": false }, "focal_length_mm": 50, "iso": 100, "name": "Hero", "position": [400, 220, 600], "sensor_width_mm": 36, "shutter_speed_seconds": 0.01, "target": [0, 40, 0], "type": "Perspective", "up": [-0.13433959, 0.9702303, -0.20150937] }, "command": "camera.add" }
        """
        return self._apply('camera.add', {'camera': camera})

    def remove(self, *, index=_UNSET):
        r"""`camera.remove`: A saved camera, removed.

        { "command": "camera.remove", "index": 1 }
        """
        return self._apply('camera.remove', {'index': index})

    def select(self, *, index=_UNSET):
        r"""`camera.select`: Which saved camera is the active one.

        { "command": "camera.select", "index": 0 }
        """
        return self._apply('camera.select', {'index': index})

    def set(self, *, camera=_UNSET, index=_UNSET):
        r"""`camera.set`: Replace a saved camera, which is what every lens control and every orbit of the viewport amounts to.

        { "camera": { "basis": [0.9486834, 0, -0.3162278, -0.16903086, 0.8451543, -0.5070926, 0.26726124, 0.5345225, 0.8017837], "dof": { "aperture": "Circular", "enabled": false, "f_number": 8, "focus_distance": 3.7416575, "keep_focus": false }, "focal_length_mm": 50, "iso": 100, "name": "Hero", "position": [1, 2, 3], "sensor_width_mm": 36, "shutter_speed_seconds": 0.01, "target": [0, 0, 0], "type": "Perspective", "up": [-0.16903086, 0.8451543, -0.5070926] }, "command": "camera.set", "index": 0 }
        """
        return self._apply('camera.set', {'camera': camera, 'index': index})

    def rename(self, *, index=_UNSET, name=_UNSET):
        r"""`camera.rename`: A saved camera's name.

        { "command": "camera.rename", "index": 0, "name": "Three quarter" }
        """
        return self._apply('camera.rename', {'index': index, 'name': name})


class ImageCommands(_Commands):
    """The `image.*` commands."""

    def set_style(self, *, style=_UNSET):
        r"""`image.set_style`: One command for the whole style rather than one per control: §9.3 classifies every one of them as `Display`, so there is nothing to be gained by telling them apart, and a style is small enough to carry whole.

        { "command": "image.set_style", "style": { "blacks": 0, "bloom": 0, "bloom_radius": 0.03, "chromatic_aberration": 0, "contrast": 1, "display_transform": "PBR Neutral", "exposure": 0.75, "glare": 0, "highlights": -0.4, "saturation": 1, "shadows": 0, "sharpening": 0, "temperature": 5200, "tint": 0, "type": "Photographic", "vignette": 0.3, "whites": 0 } }
        """
        return self._apply('image.set_style', {'style': style})

    def set_color_management(self, *, color_management=_UNSET):
        r"""`image.set_color_management`: Choose an OCIO config's display and view, or `None` to go back to the built-in transforms.

        { "color_management": { "config": "studio/config.ocio", "display": "sRGB", "view": "ACES 1.0 - SDR Video" }, "command": "image.set_color_management" }
        """
        return self._apply('image.set_color_management', {'color_management': color_management})


class RenderCommands(_Commands):
    """The `render.*` commands."""

    def set_settings(self, *, render=_UNSET):
        r"""`render.set_settings`: One command for the whole block rather than one per control, for the same reason the image style is one: none of it reaches the renderer until Render is pressed, so there is nothing to be gained by telling the settings apart.

        { "command": "render.set_settings", "render": { "adaptive": true, "adaptive_threshold": null, "alpha_mode": "none", "clamp_direct": null, "clamp_indirect": 12, "denoise": true, "denoise_cadence": 4, "denoise_strength": 1, "depth": "32", "dpi": 300, "engine": "cycles-gpu", "filename_template": "{project}_{camera}_{date}", "format": "exr", "jpeg_quality": 92, "kind": "photo", "layers": [], "max_samples": 512, "max_seconds": 600, "output_directory": "renders", "pixel_filter": null, "prefilter_guides": true, "preview_denoise": true, "region": [10, 20, 320, 240], "reject_fireflies": true, "relight": false, "resolution": [3840, 2160], "spectral": "auto", "wireframe": { "background_bottom": [0.11, 0.11, 0.115], "background_top": [0.2, 0.2, 0.21], "edges": "mesh", "hidden": "faint", "line_colour": [0.82, 0.82, 0.84], "line_width": 1.5 }, "write_passes": true, "write_text_metadata": false, "write_xmp": false } }
        """
        return self._apply('render.set_settings', {'render': render})


class Studio_presetCommands(_Commands):
    """The `studio_preset.*` commands."""

    def apply(self, *, options=_UNSET, preset=_UNSET):
        r"""`studio_preset.apply`: A whole studio from a preset, framed to the product: environment and floor, lights, cameras and views, image style, render and lighting settings, and the preset's materials added to assign. One step to undo. The product's geometry and its materials are never touched; its top nodes are moved to stand where the studio expects them (`crate::preset::fit`).

        { "command": "studio_preset.apply", "options": { "front": "-x", "keep_cameras": true, "keep_lights": false, "keep_placement": false }, "preset": { "cameras": [ { "basis": [1, 0, 0, 0, 1, 0, 0, 0, 1], "dof": { "aperture": "Circular", "enabled": false, "f_number": 8, "focus_distance": 1, "keep_focus": false }, "focal_length_mm": 50, "iso": 100, "name": "Camera 1", "position": [0, 0, 0], "sensor_width_mm": 36, "shutter_speed_seconds": 0.01, "target": [0, 0, 0], "type": "Perspective", "up": [0, 1, 0] } ], "description": "", "environment": { "background": { "color": [0.05, 0.05, 0.05], "image": null, "mode": "Environment" }, "brightness": 1, "contrast": 1, "ground": { "bounce": false, "bounce_color": [1, 1, 1], "bounce_contact_falloff": 0, "bounce_strength": 1, "enabled": true, "flatten": false, "occlusion_shadows": false, "product_light": true, "reflection_alpha": "coverage", "reflection_blur": 0, "reflection_fade_by": "height", "reflection_fade_distance": 0, "reflection_fresnel": false, "reflection_length": 1, "reflections": 0, "shadow_color": [0, 0, 0], "shadows": true, "size": 0 }, "height": 0, "image": null, "rotation": 0, "size": 0 }, "family": "Samples", "format": "tequila.studio-preset", "framing": { "base_offset_m": 0, "reference_radius_m": 0.1, "scale": "cameras" }, "id": "sample-studio", "image_style": { "blacks": 0, "bloom": 0, "bloom_radius": 0.03, "chromatic_aberration": 0, "contrast": 1, "display_transform": "Camera", "exposure": 0, "glare": 0.25, "highlights": 0, "saturation": 1, "shadows": 0, "sharpening": 0, "temperature": 6500, "tint": 0, "type": "Photographic", "vignette": 0, "whites": 0 }, "lighting": { "custom": { "adaptive_sampling_threshold": 0.01, "caustics": false, "direct_lighting": true, "global_illumination": true, "ground_illumination": false, "interior_mode": false, "light_source_materials": true, "max_bounces": 6, "max_transmission_bounces": 8, "regularization_roughness": 0.09, "regularization_start_bounce": 2, "russian_roulette_start_bounce": 3, "shadows": true }, "preset": "Product" }, "lights": [ { "light": { "affects_diffuse": true, "affects_specular": true, "casts_shadows": true, "color": [1, 1, 1], "enabled": true, "height": 1, "intensity": 1500, "intensity_unit": "lm", "layer": 0, "shape": "Area", "two_sided": false, "visible_to_camera": true, "width": 1 }, "name": "Key", "transform": [1, 0, 0, 0, 0, 1, 0, 0.5, 0, 0, 1, 0.6, 0, 0, 0, 1] } ], "material_rules": [ { "material": "Steel", "pattern": "Metal; Screws*" } ], "materials": [], "name": "Sample Studio", "notes": "", "preset_version": "1", "render": { "adaptive": true, "adaptive_threshold": null, "alpha_mode": "none", "clamp_direct": null, "clamp_indirect": null, "denoise": true, "denoise_cadence": 4, "denoise_strength": 1, "depth": "8", "dpi": 300, "engine": "cycles-gpu", "filename_template": "{project}_{camera}_{date}", "format": "png", "jpeg_quality": 92, "kind": "photo", "layers": [], "max_samples": 256, "max_seconds": null, "output_directory": "", "pixel_filter": null, "prefilter_guides": true, "preview_denoise": true, "region": null, "reject_fireflies": true, "relight": false, "resolution": [1920, 1080], "spectral": "auto", "wireframe": { "background_bottom": [0.11, 0.11, 0.115], "background_top": [0.2, 0.2, 0.21], "edges": "mesh", "hidden": "faint", "line_colour": [0.82, 0.82, 0.84], "line_width": 1.5 }, "write_passes": false, "write_text_metadata": false, "write_xmp": false }, "size": "Small", "studios": [], "tags": [], "version": 1 } }
        """
        return self._apply('studio_preset.apply', {'options': options, 'preset': preset})


class Commands:
    """The whole catalog, by group: `commands.material.set_type(...)`."""

    def __init__(self, client):
        self.material = MaterialCommands(client)
        self.scene = SceneCommands(client)
        self.uv = UvCommands(client)
        self.lighting = LightingCommands(client)
        self.environment = EnvironmentCommands(client)
        self.studio = StudioCommands(client)
        self.animation = AnimationCommands(client)
        self.configurator = ConfiguratorCommands(client)
        self.camera = CameraCommands(client)
        self.image = ImageCommands(client)
        self.render = RenderCommands(client)
        self.studio_preset = Studio_presetCommands(client)
