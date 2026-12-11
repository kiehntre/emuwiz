#!/usr/bin/env python3
"""Self-test for rosetta_bridge.py. Run: python3 -I tools/test_rosetta_bridge.py   (uses a throw-away collection, touches nothing real)."""
import json, os, shutil, subprocess, sys, tempfile, unittest
HERE = os.path.dirname(os.path.abspath(__file__))

class Bridge(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix='rosetta-bridge-test-')
        os.makedirs(self.root + '/tools')   # only the shippable bundle: the bridge must not need the private research engine
        for name in ('rosetta_bridge.py', 'rosetta_providers.py', 'rosetta_systems.py'): shutil.copy(os.path.join(HERE, name), self.root + '/tools/' + name)
        self.jobs = self.root + '/research/centre/jobs'
        os.makedirs(self.jobs + '/J1')
        with open(self.jobs + '/J1/log.txt', 'w') as f:
            f.write('EVENT {"ev": "item", "i": 1, "total": 1, "game": "G.md", "profile": "p", "mode": "independent"}\nline two\nline three\n')
        with open(self.jobs + '/latest', 'w') as f: f.write('J1')
        self.env = {'PATH': os.environ['PATH'], 'HOME': self.root + '/home'}

    def tearDown(self): shutil.rmtree(self.root, ignore_errors=True)

    def call(self, *args):
        r = subprocess.run([sys.executable, '-I', self.root + '/tools/rosetta_bridge.py', *args], input='', capture_output=True, text=True, env=self.env)
        return json.loads(r.stdout.strip().splitlines()[-1])

    def test_status_from_offset_is_not_a_job_id(self):   # the live activity panel always passes --from N
        for n, want in ((0, ['line two', 'line three']), (2, ['line three']), (3, [])):
            d = self.call('job-status', '--from', str(n))
            self.assertEqual(d['job_id'], 'J1', f'--from {n} must follow the latest job, not a job called {n!r}')
            self.assertEqual(d['lines'], want)
            self.assertEqual(d['next_line'], 3)
        self.assertEqual(self.call('job-status', 'J1', '--from', '2')['lines'], ['line three'])   # an explicit id still works

    def test_status_reports_progress_from_events(self):
        d = self.call('job-status', '--from', '0')
        self.assertEqual(d['progress'], {'i': 1, 'total': 1, 'game': 'G.md', 'profile': 'p'})

    def test_version_is_reported(self):
        self.assertGreaterEqual(self.call('version')['bridge_version'], 3)

    def test_systems_come_from_the_profile_table_and_unsupported_ones_are_refused(self):
        systems = self.call('systems')['systems']
        self.assertTrue(systems['megadrive']['supported'] and systems['snes']['supported'])
        self.assertFalse(systems['nes']['supported']); self.assertTrue(systems['nes']['reason'])
        r = subprocess.run([sys.executable, '-I', self.root + '/tools/rosetta_bridge.py', 'job-start'], input='{"system": "nes", "games": [], "mode": "independent"}',
                           capture_output=True, text=True, env=self.env)
        self.assertIn('not supported yet', r.stdout)

class CapabilityRecording(unittest.TestCase):
    """A capability check on an edited, unsaved model or address must not mark the SAVED profile."""
    def setUp(self):
        self.home = tempfile.mkdtemp(prefix='rosetta-caps-test-')
        self.old_home = os.environ.get('HOME'); os.environ['HOME'] = self.home
        import importlib.util
        spec = importlib.util.spec_from_file_location('providers_under_test', HERE + '/rosetta_providers.py')
        self.P = importlib.util.module_from_spec(spec); spec.loader.exec_module(self.P)
        def chat(p, messages, tools=None, **kw):
            if tools: return {'choices': [{'message': {'tool_calls': [{'function': {'arguments': '{"a": 17, "b": 25}'}}]}}]}
            return {'choices': [{'message': {'content': 'ok'}}]}
        self.P.chat = chat
        self.P.save({'name': 'home', 'base_url': 'http://127.0.0.1:8080/v1', 'model': 'A'})

    def tearDown(self):
        if self.old_home is None: os.environ.pop('HOME', None)
        else: os.environ['HOME'] = self.old_home
        shutil.rmtree(self.home, ignore_errors=True)

    def draft(self, **kw): return {**self.P.get('home'), **kw}

    def test_a_draft_model_that_passes_does_not_mark_the_saved_model(self):
        caps = self.P.capabilities(self.draft(model='B'))
        self.assertTrue(caps['tool calling'][0])                       # the window still sees the draft's result
        self.assertIsNone(self.P.get('home')['tools_ok'])              # the saved model A is not marked tool-capable

    def test_a_draft_address_does_not_mark_the_saved_profile(self):
        self.P.capabilities(self.draft(base_url='http://127.0.0.1:9999/v1'))
        self.assertIsNone(self.P.get('home')['tools_ok'])

    def test_the_saved_model_and_address_are_recorded(self):
        self.P.capabilities(self.draft(base_url='http://127.0.0.1:8080/v1/'))   # a trailing slash is the same address
        self.assertTrue(self.P.get('home')['tools_ok'])

class Ask(unittest.TestCase):
    """The grounded question path: facts are built from what is known, errors are plain, and nothing is invented for another file."""
    def setUp(self):
        import http.server, threading
        self.root = tempfile.mkdtemp(prefix='rosetta-ask-test-')
        shutil.copytree(HERE, self.root + '/tools', ignore=shutil.ignore_patterns('__pycache__'))
        cat = self.root + '/discoveries/catalogue/megadrive'; os.makedirs(cat)
        json.dump({'system': 'megadrive', 'game': 'Test Game', 'files': [{'name': 'Test Game (USA).md'}],
                   'discoveries': [{'title': 'Level select', 'status': 'verified_in_emulator'}]}, open(cat + '/test-game.json', 'w'))
        json.dump({'system': 'megadrive', 'game': 'Other Game', 'files': [{'name': 'Other Game (Europe).md'}],
                   'discoveries': [{'title': 'Sound test', 'status': 'unverified_lead'}]}, open(cat + '/other.json', 'w'))
        outer = self; outer.seen = []; outer.mode = 'ok'
        class H(http.server.BaseHTTPRequestHandler):
            def log_message(self, *a): pass
            def do_POST(self):
                n = int(self.headers.get('Content-Length', 0)); outer.seen.append(json.loads(self.rfile.read(n)))
                if outer.mode == '404': self.send_response(404); self.end_headers(); return
                body = {'choices': [{'message': {'content': '' if outer.mode == 'empty' else 'It has a level select.'}}], 'usage': {'prompt_tokens': 50, 'completion_tokens': 7}}
                self.send_response(200); self.send_header('Content-Type', 'application/json'); self.end_headers(); self.wfile.write(json.dumps(body).encode())
        self.srv = http.server.HTTPServer(('127.0.0.1', 0), H); self.port = self.srv.server_address[1]
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.env = {'PATH': os.environ['PATH'], 'HOME': self.root + '/home'}

    def tearDown(self): self.srv.shutdown(); shutil.rmtree(self.root, ignore_errors=True)

    def ask(self, model='m', port=None, file_name='Test Game (USA).md', question='What is hidden?', history=None):
        d = {'profile': {'name': 'p', 'base_url': 'http://127.0.0.1:%d/v1' % (port or self.port), 'model': model}, 'question': question,
             'game': {'title': 'Test Game', 'platform': 'MegaDrive', 'file_name': file_name, 'system': 'megadrive', 'size': 524288, 'verified': True}}
        if history: d['history'] = history
        r = subprocess.run([sys.executable, '-I', self.root + '/tools/rosetta_bridge.py', 'ask'], input=json.dumps(d), capture_output=True, text=True, env=self.env)
        return json.loads(r.stdout.strip().splitlines()[-1])

    def test_the_answer_is_grounded_in_the_exact_file_and_says_so(self):
        r = self.ask()
        self.assertEqual(r['answer'], 'It has a level select.')
        self.assertEqual(r['grounded']['exact'], 1); self.assertEqual(r['grounded']['same_game'], 0); self.assertTrue(r['grounded']['emulator'])
        sent = json.dumps(self.seen[-1])
        self.assertIn('Level select', sent); self.assertIn('Test Game (USA).md', sent); self.assertNotIn('Sound test', sent)

    def test_earlier_turns_go_to_the_model_before_the_new_question(self):
        r = self.ask(question='And where?', history=[{'q': 'What is hidden?', 'a': 'A sound test.'}])
        self.assertIn('answer', r)
        roles = [(m['role'], m['content'][:20]) for m in self.seen[-1]['messages']]
        self.assertEqual([x[0] for x in roles], ['system', 'user', 'assistant', 'user'])
        self.assertEqual(self.seen[-1]['messages'][1]['content'], 'What is hidden?')
        self.assertEqual(self.seen[-1]['messages'][2]['content'], 'A sound test.')
        self.assertIn('And where?', self.seen[-1]['messages'][3]['content'])

    def test_a_note_for_a_different_file_is_never_offered_as_true_for_this_one(self):
        r = self.ask(file_name='Test Game (Europe).md')           # same game name, other revision file: not an exact match
        self.assertEqual(r['grounded']['exact'], 0); self.assertEqual(r['grounded']['same_game'], 1)
        self.assertIn('NOT shown to apply', json.dumps(self.seen[-1])); self.assertIn('none.', json.dumps(self.seen[-1]))

    def test_a_loose_files_name_with_region_and_extension_still_finds_the_same_game_but_only_as_unverified(self):
        d = {'profile': {'name': 'p', 'base_url': 'http://127.0.0.1:%d/v1' % self.port, 'model': 'm'}, 'question': 'q',
             'game': {'title': 'Other Game (USA).md', 'platform': 'MegaDrive', 'file_name': 'Other Game (USA).md', 'system': 'megadrive', 'size': 1, 'verified': False}}
        r = subprocess.run([sys.executable, '-I', self.root + '/tools/rosetta_bridge.py', 'ask'], input=json.dumps(d), capture_output=True, text=True, env=self.env)
        g = json.loads(r.stdout.strip().splitlines()[-1])['grounded']
        self.assertEqual((g['exact'], g['same_game']), (0, 1))

    def test_plain_failures(self):
        self.assertIn('No model is chosen', self.ask(model='')['ask_error'])
        self.assertIn('Type a question', self.ask(question='  ')['ask_error'])
        self.mode = '404'; self.assertIn('does not know this model', self.ask()['ask_error'])
        self.mode = 'empty'; self.assertIn('empty answer', self.ask()['ask_error'])
        unreachable = self.ask(port=1)['ask_error']
        self.assertIn('Could not reach the model server', unreachable)
        self.assertIn('Ollama', unreachable)                    # the usual-address hint is always there when nothing answers


if __name__ == '__main__': unittest.main()
