import base64
import difflib
import inspect
import io
import json
import socketserver
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path

import tequila
import tequila_mcp
from tequila_mcp import Bridge, handle, serve, TOOLS

# What the stand-in application says of its window: the Rendered view,
# its picture barely begun.
UI = {'viewport': 'rendered', 'picture_samples': 3, 'picture_settled': False}

# A 1x1 PNG, for a screenshot the fake application "takes".
PNG = base64.b64decode(
    'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==')

NODES = {'nodes': [
    {'id': 1, 'name': 'Quest 3', 'kind': 'group', 'visible': True},
    {'id': 360, 'name': 'part 12', 'kind': 'part', 'material': 2, 'material_name': 'Strap Felt', 'visible': True,
     'bounds': {'min': [0, 0, 0], 'max': [0.1, 0.2, 0.3], 'size': [0.1, 0.2, 0.3]}},
    {'id': 361, 'name': 'Lens', 'kind': 'part', 'material': 3, 'material_name': 'Glass', 'visible': True,
     'bounds': {'min': [0, 0, 0], 'max': [1, 1, 1], 'size': [1, 1, 1]}},
]}


class FakeTequila:
    """Just enough of the channel to answer what the bridge asks."""

    def __init__(self):
        self.received = []
        received = self.received
        plugin_log = []

        class Handler(socketserver.StreamRequestHandler):
            def handle(self):
                for line in self.rfile:
                    req = json.loads(line)
                    received.append(req)
                    op = req['op']
                    result = req
                    ok = True
                    if op == 'ping':
                        result = {'protocol': 1, 'pid': 123}
                    elif op == 'query' and req.get('what') == 'nodes':
                        result = NODES
                    elif op == 'screenshot':
                        Path(req['path']).write_bytes(PNG)
                        result = {'path': req['path'], 'pending': True}
                    elif op == 'ui' or (op == 'query' and req.get('what') == 'ui'):
                        result = dict(UI)
                    elif op == 'library' and req.get('action') == 'search':
                        result = {'total': 602, 'found': 1, 'presets': [{'name': 'Leather Black', 'category': 'Leather', 'type': 'plastic', 'about': 'Fine grain.'}]}
                    elif op == 'apply' and req['command'].get('command') == 'refuse':
                        ok, result = False, 'no such material'
                    elif op == 'plugin' and req['action'] == 'run':
                        # It runs on its own: its lines arrive a moment later.
                        threading.Timer(0.3, plugin_log.extend, [['working', f"finished `{req['command']}`"]]).start()
                        result = {'sent': True}
                    elif op == 'plugin' and req['action'] == 'log':
                        lines = (['old line'] * 3 + plugin_log)[-req.get('lines', 40):]
                        result = {'plugin': req['plugin'], 'lines': lines, 'total': 3 + len(plugin_log), 'running': True}
                    reply = {'id': req['id'], 'ok': ok}
                    reply['result' if ok else 'error'] = result
                    self.wfile.write(json.dumps(reply).encode() + b'\n')
                    self.wfile.flush()

        self.server = socketserver.ThreadingTCPServer(('127.0.0.1', 0), Handler)
        self.server.daemon_threads = True
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.directory = tempfile.TemporaryDirectory()
        self.discovery = Path(self.directory.name) / 'channel.json'
        self.discovery.write_text(json.dumps(dict(port=self.server.server_address[1], token='t', pid=123)))

    def close(self):
        self.server.shutdown()
        self.server.server_close()
        self.directory.cleanup()


class BridgeTests(unittest.TestCase):
    def setUp(self):
        self.app = FakeTequila()
        self.bridge = Bridge(self.app.discovery)

    def tearDown(self):
        self.bridge.close()
        self.app.close()

    def rpc(self, method, params=None, ident=1):
        return handle(self.bridge, {'jsonrpc': '2.0', 'id': ident, 'method': method, 'params': params or {}})

    def call(self, name, arguments=None):
        return self.rpc('tools/call', {'name': name, 'arguments': arguments or {}})['result']

    def test_initialize_speaks_the_clients_protocol_version(self):
        result = self.rpc('initialize', {'protocolVersion': '2025-03-26', 'capabilities': {}})['result']
        self.assertEqual(result['protocolVersion'], '2025-03-26')
        self.assertIn('tools', result['capabilities'])
        self.assertEqual(result['serverInfo']['name'], 'tequila')
        unknown = self.rpc('initialize', {'protocolVersion': '1999-01-01'})['result']
        self.assertEqual(unknown['protocolVersion'], tequila_mcp.PROTOCOL_VERSIONS[0])

    def test_every_listed_tool_has_a_handler_and_a_valid_schema(self):
        tools = self.rpc('tools/list')['result']['tools']
        names = [t['name'] for t in tools]
        self.assertEqual(len(names), len(set(names)))
        for t in tools:
            self.assertTrue(hasattr(Bridge, 'tool_' + t['name'].removeprefix('tequila_')), t['name'])
            schema = t['inputSchema']
            self.assertEqual(schema['type'], 'object')
            for required in schema['required']:
                self.assertIn(required, schema['properties'])

    def test_apply_forwards_the_command_exactly(self):
        result = self.call('tequila_apply', {'command': {'command': 'material.set_type', 'material': 2, 'type': 'velvet'}})
        self.assertFalse(result['isError'])
        sent = self.app.received[-1]
        self.assertEqual(sent['op'], 'apply')
        self.assertEqual(sent['command'], {'command': 'material.set_type', 'material': 2, 'type': 'velvet'})

    def test_a_refusal_is_a_result_the_assistant_reads(self):
        result = self.call('tequila_apply', {'command': {'command': 'refuse'}})
        self.assertTrue(result['isError'])
        self.assertIn('no such material', result['content'][0]['text'])
        # The connection survives a refusal.
        self.assertFalse(self.call('tequila_scene')['isError'])

    def test_nodes_are_filtered_and_slimmed(self):
        result = json.loads(self.call('tequila_nodes', {'filter': 'strap'})['content'][0]['text'])
        self.assertEqual(result['count'], 1)
        node = result['nodes'][0]
        self.assertEqual(node['id'], 360)
        self.assertEqual(node['size'], [0.1, 0.2, 0.3])
        self.assertNotIn('bounds', node)
        parts = json.loads(self.call('tequila_nodes', {'parts_only': True})['content'][0]['text'])
        self.assertEqual(parts['count'], 2)

    def test_a_screenshot_comes_back_as_an_image(self):
        result = self.call('tequila_screenshot', {'viewport': True})
        self.assertFalse(result['isError'])
        picture = result['content'][0]
        self.assertEqual(picture['type'], 'image')
        self.assertEqual(picture['mimeType'], 'image/png')
        self.assertEqual(base64.b64decode(picture['data']), PNG)
        asked = next(r for r in self.app.received if r['op'] == 'screenshot')
        self.assertTrue(asked['viewport'])
        # It gives the picture time to finish, unless told otherwise, and
        # says with the picture whether it had.
        self.assertEqual(asked['settle'], 12)
        self.assertIn('NOT finished', result['content'][1]['text'])
        UI.update(picture_samples=64, picture_settled=True)
        try:
            result = self.call('tequila_screenshot', {'viewport': True, 'settle': 0})
        finally:
            UI.update(picture_samples=3, picture_settled=False)
        self.assertEqual([r for r in self.app.received if r['op'] == 'screenshot'][-1]['settle'], 0)
        self.assertIn('finished enough to judge', result['content'][1]['text'])

    def test_the_library_comes_first(self):
        """The library has a tool of its own, searched and short; the
        instructions and the tools that make a material say to look there
        first."""
        from tequila_mcp import INSTRUCTIONS
        self.assertIn('library first', INSTRUCTIONS)
        described = {t['name']: t['description'] for t in TOOLS}
        self.assertIn('LOOK HERE FIRST', described['tequila_library'])
        self.assertIn('tequila_library', described['tequila_material_create'])
        found = json.loads(self.call('tequila_library', {'search': 'black leather', 'limit': 5})['content'][0]['text'])
        self.assertEqual(found['presets'][0]['name'], 'Leather Black')
        sent = self.app.received[-1]
        self.assertEqual((sent['op'], sent['action'], sent['search'], sent['limit']), ('library', 'search', 'black leather', 5))
        self.call('tequila_library_apply', {'name': 'Leather Black', 'nodes': [360]})
        sent = self.app.received[-1]
        self.assertEqual((sent['op'], sent['action'], sent['name'], sent['nodes']), ('library', 'apply', 'Leather Black', [360]))
        self.call('tequila_command', {'command': 'scene.set_visibility'})
        self.assertEqual((self.app.received[-1]['op'], self.app.received[-1]['command']), ('help', 'scene.set_visibility'))
        self.call('tequila_add_shape', {'shape': 'cylinder', 'width': 0.3, 'height': 0.15})
        sent = self.app.received[-1]
        self.assertEqual((sent['op'], sent['shape'], sent['width'], sent['height']), ('add_shape', 'cylinder', 0.3, 0.15))

    def test_a_moved_view_is_the_persons(self):
        """The person turns and zooms the view while the AI works. An
        assistant that found it closer after its material changes framed
        the model again each time; the instructions say whose a moved view
        is, and the tool that frames says what it is not for."""
        from tequila_mcp import INSTRUCTIONS
        self.assertIn("The view is the person's as well", INSTRUCTIONS)
        self.assertIn('do not frame it or move it back', INSTRUCTIONS)
        described = {t['name']: t['description'] for t in TOOLS}
        self.assertIn('not after a material edit', described['tequila_frame'])

    def test_a_look_says_when_the_person_moved_the_view(self):
        """Tequila counts the person's own view moves; a screenshot says so
        when the count has risen since the last one, once, and never at a
        first look or from an application that does not count."""
        said = lambda: self.call('tequila_screenshot', {'settle': 0})['content'][1]['text']
        self.assertNotIn('moved the view', said())
        try:
            UI.update(view_moves_by_hand=2)
            self.assertNotIn('moved the view', said(), 'a first count has nothing to differ from')
            self.assertNotIn('moved the view', said())
            UI.update(view_moves_by_hand=3)
            self.assertIn('The person has moved the view since your last look', said())
            self.assertNotIn('moved the view', said(), 'said once')
        finally:
            UI.pop('view_moves_by_hand', None)

    def test_a_tint_is_one_tool(self):
        """The same material in another colour is one call, on a material
        or as a preset is put on; the bridge says to use it rather than
        base_color, and sends the colour as it was given."""
        from tequila_mcp import INSTRUCTIONS
        self.assertIn('tequila_material_tint', INSTRUCTIONS)
        tools = {t['name']: t for t in TOOLS}
        self.assertEqual(tools['tequila_material_tint']['inputSchema']['required'], ['material', 'color'])
        self.assertIn('color', tools['tequila_library_apply']['inputSchema']['properties'])
        self.assertIn('tequila_material_tint', tools['tequila_library_apply']['description'])
        self.call('tequila_material_tint', {'material': 2, 'color': '#1f4d2b', 'preview': False})
        sent = self.app.received[-1]
        self.assertEqual((sent['op'], sent['action'], sent['material'], sent['color']), ('material', 'tint', 2, '#1f4d2b'))
        self.call('tequila_library_apply', {'name': 'Leather Tan', 'nodes': [360], 'color': '#1f4d2b'})
        sent = self.app.received[-1]
        self.assertEqual((sent['action'], sent['name'], sent['color']), ('apply', 'Leather Tan', '#1f4d2b'))
        self.call('tequila_library_apply', {'name': 'Leather Tan', 'nodes': [360]})
        self.assertNotIn('color', self.app.received[-1])

    def test_look_passes_from_through(self):
        self.call('tequila_look', {'from': [0, 1, 3], 'at': [0, 0, 0]})
        sent = self.app.received[-1]
        self.assertEqual((sent['op'], sent['from'], sent['at']), ('look', [0, 1, 3], [0, 0, 0]))

    def test_the_graph_uv_and_model_tools_send_their_requests(self):
        sent = lambda: {k: v for k, v in self.app.received[-1].items() if k not in ('id', 'token')}
        self.call('tequila_graph_nodes', {'search': 'voronoi'})
        self.assertEqual(sent(), {'op': 'graph', 'action': 'catalogue', 'search': 'voronoi'})
        self.call('tequila_graph_read', {'material': 3, 'node': 2})
        self.assertEqual(sent(), {'op': 'graph', 'action': 'read', 'material': 3, 'node': 2})
        # A wire's `from`, which Python cannot name an argument.
        self.call('tequila_graph_edit', {'material': 3, 'action': 'connect', 'from': 2, 'output': 'Distance', 'input': 'base_color'})
        self.assertEqual(sent(), {'op': 'graph', 'action': 'connect', 'material': 3, 'from': 2, 'output': 'Distance', 'input': 'base_color'})
        refused = self.call('tequila_graph_edit', {'material': 3, 'action': 'catalogue'})
        self.assertTrue(refused['isError'])
        self.call('tequila_uv_islands', {'node': 12})
        self.assertEqual(sent(), {'op': 'uv', 'action': 'islands', 'node': 12})
        self.call('tequila_uv_cut', {'node': 12, 'path': [[0, 0.2, 0], [0, 0, 0]], 'pack': True})
        self.assertEqual(sent(), {'op': 'uv', 'action': 'cut', 'node': 12, 'path': [[0, 0.2, 0], [0, 0, 0]], 'pack': True})
        self.call('tequila_uv_stitch', {'node': 12, 'islands': [2, 5]})
        self.assertEqual(sent(), {'op': 'uv', 'action': 'stitch', 'node': 12, 'islands': [2, 5]})
        self.call('tequila_improve', {'node': 3, 'subdivide': 1})
        self.assertEqual(sent(), {'op': 'improve', 'node': 3, 'subdivide': 1})
        self.call('tequila_model_units', {'node': 1, 'unit': 'mm'})
        self.assertEqual(sent(), {'op': 'model_units', 'node': 1, 'unit': 'mm'})
        self.call('tequila_queue', {'frames': True, 'first': 0, 'last': 11})
        self.assertEqual(sent(), {'op': 'queue', 'frames': True, 'first': 0, 'last': 11})
        self.call('tequila_stop', {'all': True})
        self.assertEqual(sent(), {'op': 'stop', 'all': True})
        self.call('tequila_stop')
        self.assertEqual(sent(), {'op': 'stop'})

    def test_the_long_answers_are_asked_for_a_part_at_a_time(self):
        sent = lambda: {k: v for k, v in self.app.received[-1].items() if k not in ('id', 'token')}
        # With nothing asked, what there is to ask for - never the whole.
        self.call('tequila_material_guide')
        self.assertEqual(sent(), {'op': 'material', 'action': 'guide', 'topic': 'contents'})
        self.call('tequila_material_guide', {'topic': 'leather'})
        self.assertEqual(sent()['topic'], 'leather')
        self.call('tequila_preferences')
        self.assertEqual(sent(), {'op': 'preferences', 'brief': True})
        self.call('tequila_preferences', {'page': 'viewport'})
        self.assertEqual(sent(), {'op': 'preferences', 'brief': True, 'page': 'viewport'})
        self.call('tequila_preferences', {'set': {'viewport.gizmo_size': 120}})
        self.assertEqual(sent(), {'op': 'preferences', 'brief': True, 'set': {'viewport.gizmo_size': 120}})

    def test_running_a_plugin_command_waits_for_what_it_logs(self):
        result = self.call('tequila_plugin_run', {'id': 'my.test', 'command': 'go', 'values': {'n': 2}})
        said = json.loads(result['content'][0]['text'])
        self.assertTrue(said['finished'])
        # Only what it logged after the command was sent.
        self.assertEqual(said['log'], ['working', 'finished `go`'])
        run = next(r for r in self.app.received if r['op'] == 'plugin' and r['action'] == 'run')
        self.assertEqual(run['values'], {'n': 2})
        self.assertEqual(run['plugin'], 'my.test')

    def test_unknown_tools_and_methods_are_protocol_errors(self):
        self.assertEqual(self.rpc('tools/call', {'name': 'tequila_explode'})['error']['code'], -32602)
        self.assertEqual(self.rpc('resources/list')['error']['code'], -32601)
        self.assertIsNone(handle(self.bridge, {'jsonrpc': '2.0', 'method': 'notifications/initialized'}))

    def test_a_closed_application_is_explained(self):
        self.app.close()
        self.app = FakeTequila()  # tearDown closes this one
        bridge = Bridge(Path(tempfile.gettempdir()) / 'no-such-channel.json')
        result = handle(bridge, {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call', 'params': {'name': 'tequila_scene'}})['result']
        self.assertTrue(result['isError'])
        self.assertIn('open', result['content'][0]['text'])


class ClientTests(unittest.TestCase):
    """The Python client itself, as its documentation has scripts call it."""

    def setUp(self):
        self.app = FakeTequila()

    def tearDown(self):
        self.app.close()

    def test_studios_and_help_are_called_as_documented(self):
        # `help` was once put between `studios` and its @property, and took it.
        with tequila.Client(self.app.discovery) as fs:
            fs.studios.apply('product-studio-medium', front='-z')
            fs.help('scene.set_visibility')
            fs.help()
        studio, one, every = self.app.received[1:]
        self.assertEqual((studio['op'], studio['action'], studio['preset'], studio['front']),
                         ('studio_preset', 'apply', 'product-studio-medium', '-z'))
        self.assertEqual((one['op'], one['command']), ('help', 'scene.set_visibility'))
        self.assertEqual(every['op'], 'help')
        self.assertNotIn('command', every)

    def test_a_property_takes_nothing(self):
        # One that does was meant to be called, and has a neighbour's decorator.
        for kind in vars(tequila).values():
            for name, member in vars(kind).items() if isinstance(kind, type) else ():
                if isinstance(member, property):
                    self.assertEqual(list(inspect.signature(member.fget).parameters), ['self'], f'{kind.__name__}.{name}')


class RestrictedTests(unittest.TestCase):
    """What ChatGPT reaches through the tunnel: the scene, nothing beyond it."""

    def setUp(self):
        self.app = FakeTequila()
        self.bridge = Bridge(self.app.discovery, restricted=True)

    def tearDown(self):
        self.bridge.close()
        self.app.close()

    def call(self, name, arguments=None):
        return handle(self.bridge, {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call',
                                    'params': {'name': name, 'arguments': arguments or {}}})

    def test_tools_that_reach_outside_the_scene_are_not_offered(self):
        names = {t['name'] for t in handle(self.bridge, {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/list'})['result']['tools']}
        self.assertNotIn('tequila_request', names)
        self.assertNotIn('tequila_import', names)
        self.assertFalse(any(n.startswith('tequila_plugin') for n in names))
        self.assertIn('tequila_apply', names)
        save = next(t for t in self.bridge.tools() if t['name'] == 'tequila_save')
        self.assertNotIn('path', save['inputSchema']['properties'])
        # The unrestricted list is untouched.
        self.assertIn('path', next(t for t in TOOLS if t['name'] == 'tequila_save')['inputSchema']['properties'])

    def test_hidden_tools_cannot_be_called_by_name(self):
        self.assertEqual(self.call('tequila_request', {'request': {'op': 'quit', 'discard': True}})['error']['code'], -32602)
        self.assertEqual(self.call('tequila_import', {'path': 'C:/x.glb'})['error']['code'], -32602)
        self.assertNotIn('quit', [r['op'] for r in self.app.received])

    def test_paths_are_refused(self):
        command = {'command': 'render.set_settings', 'render': {'output_directory': 'C:/outside', 'filename_template': 'redirected'}}
        for name, arguments in [('tequila_apply', {'command': command}),
                                ('tequila_batch', {'ops': [{'op': 'apply', 'command': command}]})]:
            result = self.call(name, arguments)['result']
            self.assertTrue(result['isError'])
            self.assertIn('controlled locally', result['content'][0]['text'])
        self.assertFalse(any(r['op'] in ('apply', 'batch') for r in self.app.received))
        for name, arguments in [('tequila_save', {'path': 'C:/Windows/evil.tequila'}),
                                ('tequila_queue', {'folder': 'C:/Windows'}),
                                ('tequila_batch', {'ops': [{'op': 'screenshot', 'path': 'C:/Windows/x.png'}]}),
                                ('tequila_batch', {'ops': [{'op': 'save', 'path': 'C:/x.tequila'}]})]:
            result = self.call(name, arguments)['result']
            self.assertTrue(result['isError'], name)
        self.assertFalse(any(r['op'] in ('save', 'screenshot', 'queue', 'batch') for r in self.app.received))

    def test_scene_work_still_goes_through(self):
        result = self.call('tequila_batch', {'ops': [{'op': 'select', 'nodes': [1]}, {'op': 'look', 'view': 'front'}]})['result']
        self.assertFalse(result['isError'])
        self.assertEqual(self.app.received[-1]['op'], 'batch')


class BuiltInBridgeTests(unittest.TestCase):
    """`tequila --mcp` offers these same tools, from a copy built into it."""

    def test_the_built_in_bridge_carries_these_tools_exactly(self):
        built_in = Path(tequila_mcp.__file__).resolve().parent.parent / 'crates' / 'tequila-cli' / 'src' / 'mcp_tools.json'
        if not built_in.is_file():
            self.skipTest('not in the source tree')
        written = json.dumps(TOOLS, indent=1) + '\n'
        carried = built_in.read_text(encoding='utf-8')
        if carried != written:
            diff = ''.join(difflib.unified_diff(carried.splitlines(True), written.splitlines(True),
                                                'mcp_tools.json', 'TOOLS'))
            self.fail('crates/tequila-cli/src/mcp_tools.json is no longer json.dumps(TOOLS, indent=1). '
                      'Write it again, from the python folder:\n'
                      r"""  python -c "import json, tequila_mcp; open('../crates/tequila-cli/src/mcp_tools.json', 'w', """
                      r"""newline='\n').write(json.dumps(tequila_mcp.TOOLS, indent=1) + '\n')" """ '\n' + diff)


class StdioTests(unittest.TestCase):
    """The program itself, as an MCP client would start it."""

    def test_the_server_answers_over_stdio(self):
        lines = [
            {'jsonrpc': '2.0', 'id': 1, 'method': 'initialize', 'params': {'protocolVersion': '2025-06-18'}},
            {'jsonrpc': '2.0', 'method': 'notifications/initialized'},
            {'jsonrpc': '2.0', 'id': 2, 'method': 'tools/list'},
        ]
        stdin = '\n'.join(json.dumps(l) for l in lines) + '\n'
        process = subprocess.run([sys.executable, str(Path(tequila_mcp.__file__))], input=stdin,
                                 capture_output=True, text=True, timeout=30)
        replies = [json.loads(l) for l in process.stdout.splitlines() if l.strip()]
        self.assertEqual([r['id'] for r in replies], [1, 2], process.stderr)
        self.assertEqual(len(replies[1]['result']['tools']), len(TOOLS))

    def test_names_in_any_language_arrive_as_written(self):
        # As an AI app writes it: UTF-8, not escaped. The unknown tool's
        # name comes back in the error, so what the server read shows.
        name = '测试 日本語 한국어 हिन्दी Español'
        line = json.dumps({'jsonrpc': '2.0', 'id': 3, 'method': 'tools/call', 'params': {'name': name}}, ensure_ascii=False)
        process = subprocess.run([sys.executable, str(Path(tequila_mcp.__file__))], input=(line + '\n').encode('utf-8'),
                                 capture_output=True, timeout=30)
        reply = json.loads(process.stdout.decode('utf-8').strip())
        self.assertEqual(reply['error']['message'], f'Unknown tool: {name}', process.stderr)

    def test_garbage_is_a_parse_error_not_a_crash(self):
        out = io.StringIO()
        serve(Bridge(), io.StringIO('not json\n{"jsonrpc":"2.0","id":5,"method":"ping"}\n'), out)
        replies = [json.loads(l) for l in out.getvalue().splitlines()]
        self.assertEqual(replies[0]['error']['code'], -32700)
        self.assertEqual(replies[1], {'jsonrpc': '2.0', 'id': 5, 'result': {}})


if __name__ == '__main__':
    unittest.main()
