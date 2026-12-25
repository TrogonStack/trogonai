"""Enforce declared Lean propositions before executing or submitting repository checks."""

from copy import deepcopy
import json
from unittest.mock import patch

import repository_checks as checks
import repository_cli as cli
import repository_gap_plan
import repository_impact
import repository_project as project
import repository_requirements as requirements
from test_repository_project import RepositoryCase


class StatementBindingTests(RepositoryCase):
    def prepare(self, examples="lean"):
        project.initialize(self.root, "sample", "checks", examples)
        self.settings = json.loads(self.config.read_bytes())
        self.spec = next(spec for spec in self.settings["checks"] if spec["method"] == "lean")
        self.theorem = self.spec["theorems"][0]
        self.statement = self.spec["statements"][self.theorem]
        self.rule = {
            "id": "removal-rule",
            "given": "The schedule has been removed",
            "when": "A client requests resume",
            "then": "The schedule remains removed",
            "checks": [self.spec["id"]],
            "implementation": [],
            "assumptions": [],
            "unknowns": [],
            "decisions": [],
            "obligations": [{"check": self.spec["id"], "theorem": self.theorem, "statement": self.statement}],
        }
        self.manifest = self.root / requirements.MANIFEST
        self.document = {"version": 3, "requirements": [self.rule], "decisions": []}
        self.write()

    def write(self):
        self.config.write_text(json.dumps(self.settings))
        self.manifest.write_text(json.dumps(self.document))
        self.commit()

    def command(self, action, *flags):
        with patch("sys.argv", ["trogon", str(self.root), "verify", action, *flags]):
            return cli.dispatch(cli.parse())

    @staticmethod
    def observed(spec, _files):
        return spec["theorems"], [spec["control"]], {
            "toolchain": checks.ev.TOOLCHAIN, "refuted": spec["theorems"][0],
        }

    def test_public_check_rejects_weaker_config_statement_before_producer(self):
        self.prepare()
        self.spec["statements"][self.theorem] = (
            "canResume Schedule.deleted = false ∨ canResume Schedule.paused = true"
        )
        self.write()
        with patch.object(checks, "_lean", side_effect=self.observed) as invoke:
            with self.assertRaisesRegex(ValueError, "statement differs"):
                self.command("check")
            invoke.assert_not_called()

    def test_public_focused_check_and_submit_reject_before_services(self):
        self.prepare()
        self.rule['obligations'][0]['statement'] = 'True'
        self.write()
        with patch.object(checks, '_lean') as invoke, patch.object(cli.service, 'check_service') as service:
            for action, flags in (('check', ('--only', self.spec['id'])), ('submit', ())):
                with self.subTest(action=action), self.assertRaisesRegex(ValueError, 'statement differs'):
                    self.command(action, *flags)
            invoke.assert_not_called()
            service.assert_not_called()

    def test_direct_collect_and_empty_focused_selection_enforce_binding(self):
        self.prepare()
        repo = self.load()
        self.rule['obligations'][0]['statement'] = 'True'
        self.manifest.write_text(json.dumps(self.document))
        with patch.object(checks, 'run') as invoke, patch.object(repository_impact, 'impact') as select:
            select.return_value = {'affected': []}
            for execute in (lambda: repo.collect(self.state / 'unused'),
                            lambda: repository_impact.check(repo, repo.commit)):
                with self.assertRaisesRegex(ValueError, 'Commit'):
                    execute()
            invoke.assert_not_called()
            select.assert_not_called()

    def test_invalid_obligation_contracts_are_rejected(self):
        self.prepare()
        original = deepcopy(self.document)
        valid = deepcopy(self.rule['obligations'][0])
        cases = (
            (None, 'at most 64'), ([valid] * 65, 'at most 64'),
            ([valid, valid], 'repeated formal obligation'),
            ([dict(valid, extra='unexpected')], 'invalid formal obligation fields'),
            ([{'check': valid['check'], 'theorem': valid['theorem']}], 'invalid formal obligation fields'),
            ([dict(valid, check='unknown')], 'must be linked'),
            ([dict(valid, theorem='unknown')], 'configured inventory'),
            ([dict(valid, statement='True')], 'statement differs'),
        )
        for bindings, message in cases:
            with self.subTest(bindings=bindings):
                self.document = deepcopy(original)
                self.document['requirements'][0]['obligations'] = bindings
                self.write()
                with self.assertRaisesRegex(ValueError, message):
                    self.load()

    def test_unselected_rule_cannot_hide_invalid_binding(self):
        self.prepare()
        other = deepcopy(self.spec)
        other['id'] = 'independent'
        self.settings['checks'].append(other)
        self.rule['obligations'][0]['statement'] = 'True'
        self.write()
        with patch.object(checks, '_lean') as invoke:
            with self.assertRaisesRegex(ValueError, 'statement differs'):
                self.command('check', '--only', 'independent')
            invoke.assert_not_called()

    def test_configured_pin_is_required_and_includes_hypotheses(self):
        self.prepare()
        self.spec['statements'][self.theorem] = '(h : True) : canResume Schedule.deleted = false'
        self.rule['obligations'][0]['statement'] = self.spec['statements'][self.theorem]
        self.write()
        self.load()
        self.spec['statements'][self.theorem] = self.statement
        self.write()
        with self.assertRaisesRegex(ValueError, 'statement differs'):
            self.load()
        del self.spec['statements']
        self.write()
        with self.assertRaisesRegex(ValueError, 'pin the configured Lean statement'):
            self.load()

    def test_non_lean_obligations_reject(self):
        self.prepare(['lean', 'tlc', 'hydro'])
        for method in ('tlc', 'hydro'):
            spec = next(row for row in self.settings['checks'] if row['method'] == method)
            self.rule['checks'] = [spec['id']]
            self.rule['obligations'][0]['check'] = spec['id']
            self.write()
            with self.subTest(method=method), self.assertRaisesRegex(ValueError, 'require a Lean check'):
                self.load()

    def test_empty_obligations_admit_checks_with_explicit_unproved_gap(self):
        self.prepare()
        self.rule['obligations'] = []
        self.write()
        with patch.object(checks, '_lean', side_effect=self.observed):
            self.assertEqual(self.command('check')['stage'], 'checked')
        report = self.command('requirements')
        self.assertIn('missing-formal-obligations', report['requirements'][0]['gaps'])
        plan = self.command('plan')
        self.assertIn('define-formal-obligation', [row['kind'] for row in plan['engineering_work']])
        for document in (report, plan):
            self.assertFalse(document['mathematical_verification'])
            self.assertEqual(document['guarantee'], 'unproved')
            self.assertEqual(document['source_correspondence'], 'unproved')

    def test_hidden_committed_v3_downgrade_and_deletion_reject(self):
        self.prepare()
        original = self.manifest.read_bytes()
        legacy = deepcopy(self.document)
        legacy['version'] = 2
        del legacy['requirements'][0]['obligations']
        for flag in ('assume-unchanged', 'skip-worktree'):
            self.git('update-index', '--' + flag, str(requirements.MANIFEST))
            try:
                for raw in (json.dumps(legacy).encode(), None):
                    with self.subTest(flag=flag, deleted=raw is None):
                        if raw is None:
                            self.manifest.unlink()
                        else:
                            self.manifest.write_bytes(raw)
                        with self.assertRaisesRegex(ValueError, 'Commit the exact version 3'):
                            self.command('check')
                        self.manifest.write_bytes(original)
            finally:
                self.git('update-index', '--no-' + flag, str(requirements.MANIFEST))

    def test_bad_root_version_or_duplicate_keys_cannot_disable_enforcement(self):
        self.prepare()
        for raw in (
            '[]', 'null', '{"version":4,"requirements":[]}',
            '{"version":true,"requirements":[]}', '{"version":"3","requirements":[]}',
            '{"version":2,"version":3,"requirements":[],"decisions":[]}',
            '{"version":2,"requirements":[],"decisions":[],"extra":true}',
        ):
            self.manifest.write_text(raw)
            self.commit()
            with self.subTest(raw=raw), self.assertRaises(ValueError):
                self.command('check')

    def test_legacy_details_stay_advisory_and_historical_reconstruction_is_pure(self):
        self.prepare()
        bound = self.load()
        config = self.config.read_bytes()
        self.manifest.write_text('not JSON')
        historical = project.Project.from_config(self.root, self.state, bound.commit, config)
        self.assertEqual(historical.config, bound.config)
        for version in (1, 2):
            self.document['version'] = version
            self.rule.pop('obligations', None)
            if version == 1:
                self.document.pop('decisions', None)
                self.rule.pop('decisions', None)
            else:
                self.document['decisions'] = []
                self.rule['decisions'] = ['removed-decision']
            self.rule['checks'] = ['removed-check']
            self.rule['implementation'] = [{'path': 'absent.rs', 'symbol': 'decide'}]
            self.write()
            with self.subTest(version=version), patch.object(checks, '_lean', side_effect=self.observed):
                self.assertEqual(self.command('check')['stage'], 'checked')
            with self.assertRaisesRegex(ValueError, 'configured check IDs'):
                self.command('requirements')

    def test_matched_declarations_remain_unproved_and_fresh_checks_repair_evidence(self):
        self.prepare()
        report = self.command('requirements')
        rule = report['requirements'][0]
        self.assertEqual(rule['obligations'][0]['configuration_binding'], 'matched')
        self.assertEqual(rule['obligations'][0]['authority'], 'declared-only')
        self.assertEqual(rule['status'], 'unproved')
        self.assertFalse(rule['mathematical_verification'])
        from contextlib import redirect_stdout
        from io import StringIO
        output = StringIO()
        with redirect_stdout(output):
            requirements.show(report)
        self.assertIn(self.theorem, output.getvalue())
        self.assertIn(self.statement, output.getvalue())
        with patch.object(checks, '_lean', side_effect=self.observed) as invoke:
            first = self.command('check')
            directory = self.state / 'checks' / first['commit']
            (directory / 'report.json').write_text('corrupt')
            self.assertEqual(first, self.command('check'))
            self.assertEqual(invoke.call_count, 2)
