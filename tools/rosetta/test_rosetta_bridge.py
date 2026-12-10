#!/usr/bin/env python3
"""Self-test for rosetta_bridge.py. Run: python3 -I tools/test_rosetta_bridge.py   (uses a throw-away collection, touches nothing real)."""
import json, os, shutil, subprocess, sys, tempfile, unittest
HERE = os.path.dirname(os.path.abspath(__file__))

class Bridge(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix='rosetta-bridge-test-')
        shutil.copytree(HERE, self.root + '/tools', ignore=shutil.ignore_patterns('__pycache__'))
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
        self.assertGreaterEqual(self.call('version')['bridge_version'], 2)

if __name__ == '__main__': unittest.main()
