"""The Bazel cache report flags a tripped breaker and a cold main push without failing the job."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
REPORT = ROOT / '.config/mise/tasks/github/workflows/ci-bazel/cache-report'


def metrics(**counts):
    runners = [{'name': name.replace('_', ' '), 'count': count} for name, count in counts.items()]
    return json.dumps({'buildMetrics': {'actionSummary': {'runnerCount': runners}}}) + '\n'


class BazelCacheReportTest(unittest.TestCase):
    def run_report(self, files, **env):
        with tempfile.TemporaryDirectory(prefix='bazel-cache-report-') as temporary:
            temp = Path(temporary)
            health = temp / 'bazel-cache-health'
            health.mkdir()
            for name, content in files.items():
                (health / name).write_text(content)
            summary = temp / 'summary.md'
            environ = {k: v for k, v in os.environ.items() if not k.startswith(('GITHUB_', 'SUNNY_GO_'))}
            environ.update(RUNNER_TEMP=str(temp), GITHUB_STEP_SUMMARY=str(summary), **env)
            result = subprocess.run([sys.executable, str(REPORT)], env=environ, capture_output=True, text=True)
            return result, summary.read_text()

    def test_a_tripped_breaker_on_a_cold_main_push_is_an_error_and_a_warning(self):
        result, summary = self.run_report(
            {
                'coverage.bep.json': metrics(total=25693, remote_cache_hit=845, internal=15418, processwrapper_sandbox=9430),
                'coverage.log': 'WARNING: Remote Cache: Call not executed due to a high failure rate\n',
            },
            SUNNY_GO_BAZEL_CACHE='grpc://cache:9092',
            GITHUB_EVENT_NAME='push',
            GITHUB_REF='refs/heads/main',
        )
        self.assertEqual(result.returncode, 0)
        self.assertIn('::error title=Bazel remote cache turned off::coverage', result.stdout)
        self.assertIn('::warning title=Low Bazel remote cache hit rate::coverage: 845 of 10275', result.stdout)
        self.assertIn('| `coverage` | 25693 | 845 | 8% | tripped |', summary)

    def test_a_warm_pull_request_reports_without_annotations(self):
        result, summary = self.run_report(
            {'lint.bep.json': metrics(total=5285, remote_cache_hit=4772, internal=13), 'lint.log': ''},
            SUNNY_GO_BAZEL_CACHE='grpc://cache:9092',
            GITHUB_EVENT_NAME='pull_request',
            GITHUB_REF='refs/pull/1/merge',
        )
        self.assertEqual(result.returncode, 0)
        self.assertNotIn('::', result.stdout)
        self.assertIn('| `lint` | 5285 | 4772 | 91% | closed |', summary)

    def test_no_recorded_command_and_a_broken_file_still_pass(self):
        result, summary = self.run_report({})
        self.assertEqual(result.returncode, 0)
        self.assertIn('No Bazel command in this job recorded cache metrics.', summary)
        result, summary = self.run_report({'lint.bep.json': '{not json\n'}, SUNNY_GO_BAZEL_CACHE='grpc://cache:9092')
        self.assertEqual(result.returncode, 0)
        self.assertIn('| `lint` | 0 | 0 | n/a | closed |', summary)

    def test_unexpected_build_event_shapes_are_skipped(self):
        odd = '[1, 2]\n"text"\n' + json.dumps({'buildMetrics': {'actionSummary': {'runnerCount': [
            {'name': 'remote cache hit', 'count': 'many'},
            'not a runner',
            {'name': 'total', 'count': '40'},
        ]}}}) + '\n'
        result, summary = self.run_report({'lint.bep.json': odd}, SUNNY_GO_BAZEL_CACHE='grpc://cache:9092')
        self.assertEqual(result.returncode, 0)
        self.assertNotIn('Bazel cache report failed', result.stdout)
        self.assertIn('| `lint` | 40 | 0 | 0% | closed |', summary)

    def test_an_endpoint_cache_config_rejects_counts_as_no_remote_cache(self):
        result, summary = self.run_report(
            {
                'lint.bep.json': metrics(total=100, remote_cache_hit=1),
                'lint.log': 'WARNING: Remote Cache: Call not executed due to a high failure rate\n',
            },
            SUNNY_GO_BAZEL_CACHE='http://cache:9092',
            GITHUB_EVENT_NAME='push',
            GITHUB_REF='refs/heads/main',
        )
        self.assertEqual(result.returncode, 0)
        self.assertNotIn('::', result.stdout)
        self.assertIn('This runner has no remote cache', summary)


if __name__ == '__main__':
    unittest.main()
