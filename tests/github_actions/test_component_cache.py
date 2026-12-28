"""CI restores harness components only from a main run, and a restored record describes this checkout."""

import http.server
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[2]
FIND = ROOT / '.config/mise/tasks/github/workflows/ci-cargo/find-component-cache'


def load_cache():
    spec = importlib.util.spec_from_file_location('component_cache', ROOT / '.config/mise/lib/component-cache.py')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def artifact(run_id, branch='main', head_repository=1, expired=False):
    return {'expired': expired, 'workflow_run': {
        'id': run_id, 'head_branch': branch, 'repository_id': 1, 'head_repository_id': head_repository,
    }}


class FindComponentCacheTest(unittest.TestCase):
    def find(self, artifacts, key='print("abc")', missing_bytes=0):
        """Run the lookup against an API that answers `artifacts` short of `missing_bytes`, or an error for None."""
        requests = []

        class Api(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                requests.append(self.path)
                body = json.dumps({'artifacts': artifacts}).encode()
                self.send_response(200 if artifacts is not None else 503)
                self.send_header('Content-Length', str(len(body) + missing_bytes))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_):
                pass

        with tempfile.TemporaryDirectory(prefix='find-component-cache-') as temporary, \
                http.server.HTTPServer(('127.0.0.1', 0), Api) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            root = Path(temporary)
            (root / '.config/mise/lib').mkdir(parents=True)
            (root / '.config/mise/lib/component-cache.py').write_text(key)
            output = root / 'output'
            result = subprocess.run([sys.executable, str(FIND)], capture_output=True, text=True, env={
                **os.environ, 'MISE_PROJECT_ROOT': str(root), 'GITHUB_OUTPUT': str(output), 'GH_TOKEN': 'token',
                'GITHUB_REPOSITORY': 'owner/repo', 'GITHUB_API_URL': f'http://127.0.0.1:{server.server_port}',
            })
            server.shutdown()
            self.assertEqual(result.returncode, 0, result.stderr)
            return dict(line.split('=', 1) for line in output.read_text().splitlines()), requests, result.stdout

    def test_an_entry_a_main_run_uploaded_is_found_by_its_key(self):
        outputs, requests, _ = self.find([artifact(7)])
        self.assertEqual(outputs, {'key': 'abc', 'run-id': '7'})
        self.assertEqual(requests, ['/repos/owner/repo/actions/artifacts?name=harness-components-abc&per_page=100'])

    def test_branch_fork_and_expired_entries_are_not_used(self):
        refused = [artifact(1, branch='topic'), artifact(2, head_repository=9), artifact(3, expired=True)]
        self.assertEqual(self.find(refused)[0], {'key': 'abc', 'run-id': ''})
        self.assertEqual(self.find([*refused, artifact(4)])[0], {'key': 'abc', 'run-id': '4'})

    def test_a_failed_lookup_or_key_warns_and_leaves_the_build_to_run(self):
        outputs, _, log = self.find(None)
        self.assertEqual(outputs, {'key': 'abc', 'run-id': ''})
        self.assertIn('::warning', log)
        outputs, requests, log = self.find([artifact(7)], key='raise SystemExit(1)')
        self.assertEqual((outputs, requests), ({'key': '', 'run-id': ''}, []))
        self.assertIn('::warning', log)

    def test_a_cut_off_answer_warns_and_leaves_the_build_to_run(self):
        outputs, _, log = self.find([artifact(7)], missing_bytes=1)
        self.assertEqual(outputs, {'key': 'abc', 'run-id': ''})
        self.assertIn('::warning', log)


class RestoreTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix='component-cache-')
        self.addCleanup(temporary.cleanup)
        self.cache = load_cache()
        self.cache.OUTPUT = Path(temporary.name) / 'target/components'
        self.store = Path(temporary.name) / 'cache'
        self.entry = self.store / 'key'
        for directory, name in ((self.entry, 'tool.wasm'), (self.entry / 'test-fixtures', 'fixture.wasm')):
            directory.mkdir(parents=True)
            (directory / name).write_bytes(name.encode())
            (directory / 'provenance.json').write_text(json.dumps({
                'commit': 'old', 'built_at': 'then', 'artifacts': {name: self.cache.sha256(name.encode())},
            }))
        (self.entry / self.cache.MANIFEST).write_text(json.dumps(self.cache.manifest_of(self.entry)))

    def restore(self, run):
        with mock.patch.object(self.cache, 'run', run):
            return self.cache.restore(self.store, 'key')

    @staticmethod
    def record(*command, **_):
        """Stand in for `mise run harness:component-provenance`."""
        assert command[:5] == ('mise', 'run', 'harness:component-provenance', '--', '--output-directory'), command
        (Path(command[5]) / 'provenance.json').write_text(json.dumps({
            'commit': 'new', 'built_at': 'now', 'artifacts': {Path(path).name: 'digest' for path in command[6:]},
        }))

    def test_a_restored_record_names_this_checkout_and_the_build_it_came_from(self):
        self.assertEqual(self.restore(self.record), 0)
        for directory, name in (('.', 'tool.wasm'), ('test-fixtures', 'fixture.wasm')):
            self.assertEqual((self.cache.OUTPUT / directory / name).read_bytes(), name.encode())
            self.assertEqual(json.loads((self.cache.OUTPUT / directory / 'provenance.json').read_text()), {
                'commit': 'new', 'built_at': 'then', 'built_from_commit': 'old', 'artifacts': {name: 'digest'},
            })

    def test_a_changed_entry_is_a_miss_that_leaves_the_output_alone(self):
        self.cache.OUTPUT.mkdir(parents=True)
        (self.entry / 'tool.wasm').write_bytes(b'changed')
        self.assertEqual(self.restore(self.record), 1)
        self.assertEqual(list(self.cache.OUTPUT.iterdir()), [])

    def test_dep_info_ignores_checkout_git_metadata_but_keeps_source_inputs(self):
        with tempfile.TemporaryDirectory(prefix='dep-info-') as temporary:
            root = Path(temporary)
            target = root / 'rsworkspace/target'
            info = target / 'wasm32-unknown-unknown/release/crate.d'
            info.parent.mkdir(parents=True)
            source = root / 'rsworkspace/src/lib.rs'
            source.parent.mkdir(parents=True)
            source.write_text('pub fn source() {}\n')
            head = root / '.git/HEAD'
            head.parent.mkdir(parents=True)
            head.write_text('ref: refs/heads/main\n')
            info.write_text(f'{source}: {source} {head}\n')
            with mock.patch.object(self.cache, 'REPO', root):
                self.assertEqual(self.cache.dep_info_paths([target]), {source})

    def test_a_record_that_cannot_be_rewritten_is_a_miss(self):
        def fail(*command, **_):
            raise subprocess.CalledProcessError(1, command, stderr='no such guest')

        self.assertEqual(self.restore(fail), 1)
        self.assertFalse(self.cache.OUTPUT.exists())

    def test_a_build_that_watched_git_metadata_is_stored(self):
        with tempfile.TemporaryDirectory(prefix='store-git-') as temporary:
            root = Path(temporary)
            target = root / 'rsworkspace/target'
            info = target / 'wasm32-unknown-unknown/release/crate.d'
            info.parent.mkdir(parents=True)
            source = root / 'rsworkspace/src/lib.rs'
            source.parent.mkdir(parents=True)
            source.write_text('pub fn source() {}\n')
            head = root / '.git/HEAD'
            head.parent.mkdir(parents=True)
            head.write_text('ref: refs/heads/main\n')
            info.write_text(f'{source}: {source} {head}\n')
            built = self.cache.OUTPUT
            built.mkdir(parents=True)
            (built / 'tool.wasm').write_bytes(b'rebuilt')
            (built / 'provenance.json').write_text(json.dumps({
                'artifacts': {'tool.wasm': self.cache.sha256(b'rebuilt')},
            }))
            store = root / 'cache'
            with mock.patch.object(self.cache, 'REPO', root), \
                    mock.patch.object(self.cache, 'compute_key', lambda: ('key', [source], [target])):
                self.assertEqual(self.cache.store(store, 'key'), 0)
            self.assertTrue(self.cache.intact(store / 'key'))

    def test_a_build_replaces_an_entry_whose_download_was_cut_off_but_not_an_intact_one(self):
        built = self.cache.OUTPUT
        built.mkdir(parents=True)
        (built / 'tool.wasm').write_bytes(b'rebuilt')
        (built / 'provenance.json').write_text(json.dumps({'artifacts': {'tool.wasm': self.cache.sha256(b'rebuilt')}}))

        def store(read=frozenset()):
            with mock.patch.object(self.cache, 'compute_key', lambda: ('key', [], [])), \
                    mock.patch.object(self.cache, 'dep_info_paths', lambda _: set(read)):
                self.assertEqual(self.cache.store(self.store, 'key'), 0)

        store()
        self.assertEqual((self.entry / 'tool.wasm').read_bytes(), b'tool.wasm')
        (self.entry / self.cache.MANIFEST).unlink()
        store()
        self.assertEqual((self.entry / 'tool.wasm').read_bytes(), b'rebuilt')
        self.assertTrue(self.cache.intact(self.entry))
        # A build the cache refuses must not leave the damaged entry to be uploaded.
        (self.entry / self.cache.MANIFEST).unlink()
        store(read={self.cache.REPO / 'uncovered.rs'})
        self.assertFalse(self.entry.exists())


if __name__ == '__main__':
    unittest.main()
