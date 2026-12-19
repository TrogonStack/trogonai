import copy
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from factory_loops import CLONE, FUNCTION, SOURCE, resolve_loops
from factory_results import ACCEPT, ASSERTIONS, PREFIX

LOOP = "_RNvMs2_Cshost_9sha1_smolNtB5_9Sha1State7process.0"


class LoopDiscoveryControls(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.workspace = Path(self.temporary.name)
        self.target = self.workspace / "target/kani/profile/out"
        self.target.mkdir(parents=True)
        (self.workspace / "Cargo.lock").write_text(
            '[[package]]\nname = "sha1_smol"\nversion = "1.0.1"\n')
        self.linked = self.target / "accepted.out"
        self.linked.touch()
        self.metadata = {
            "crate_name": "trogon_scheduler",
            "unsupported_features": [],
            "proof_harnesses": [{
                "pretty_name": PREFIX + name, "crate_name": "trogon_scheduler",
                "original_file": SOURCE, "goto_file": str(self.target / "accepted.symtab.out"),
                "attributes": {"kind": "Proof", "should_panic": False,
                               "stubs": [], "verified_stubs": []},
                "is_automatically_generated": False, "has_loop_contracts": False,
            } for name in ASSERTIONS],
        }
        self.output = [{"loops": [{
            "name": LOOP,
            "sourceLocation": {"function": FUNCTION,
                               "file": "/registry/sha1_smol-1.0.1/src/lib.rs",
                               "line": "429", "column": "9"},
        }, {
            "name": "_Rother.0",
            "sourceLocation": {"function": "sha1_smol::Blocks::input", "file": "other.rs",
                               "line": "236", "column": "9"},
        }]}]
        alloc = "buffa::alloc"
        parent_links = (
            f"{alloc}::collections::btree::node::NodeRef::<"
            f"{alloc}::collections::btree::node::marker::Mut<'_>,"
            "trogon_decider_runtime::HeaderName,trogon_decider_runtime::HeaderValue,"
            f"{alloc}::collections::btree::node::marker::Internal>"
            "::correct_childrens_parent_links::<std::ops::RangeInclusive<usize>>"
        )
        for name, function, file, line, column in (
            ("_Rtree_clone.0", CLONE, "map.rs", "272", "25"),
            ("_Rtree_clone.1", CLONE, "map.rs", "253", "25"),
            ("_Rtree_parent.0", parent_links, "node.rs", "558", "9"),
        ):
            self.output[0]["loops"].append({
                "name": name, "sourceLocation": {
                    "function": function,
                    "file": "/compiler/lib/rustlib/src/rust/library/alloc/src/collections/btree/" + file,
                    "line": line, "column": column,
                },
            })

    def run_discovery(self, returncode=0, stdout=None):
        (self.target / "scheduler.kani-metadata.json").write_text(json.dumps(self.metadata))
        result = subprocess.CompletedProcess([], returncode,
                                             json.dumps(self.output) if stdout is None else stdout, "")
        with patch("factory_loops.subprocess.run", return_value=result) as invoked:
            value = resolve_loops(self.workspace, self.workspace / "tools", self.workspace / "loops.log")
        self.assertEqual(invoked.call_args.args[0][1:3], ["--show-loops", "--json-ui"])
        return value

    def test_current_compiled_identifier_is_discovered_without_fixed_crate_hash(self):
        for name in (LOOP, LOOP.replace("Cshost", "Csother_platform")):
            self.output[0]["loops"][0]["name"] = name
            value = self.run_discovery()
            self.assertTrue(value["unwindset"].startswith(f"memcmp.0:17,{name}:17,"))
            self.assertEqual([loop["bound"] for loop in value["loops"]], [17, 1, 1, 1])
            self.assertEqual(value["loops"][0]["bound"], 17)
            self.assertNotIn(str(self.workspace), json.dumps(value))

    def test_missing_or_ambiguous_codegen_profiles_are_rejected(self):
        original = copy.deepcopy(self.metadata)
        for harnesses in ([], original["proof_harnesses"][:-1],
                          original["proof_harnesses"] + [original["proof_harnesses"][0]]):
            self.metadata["proof_harnesses"] = harnesses
            with self.assertRaises(ValueError):
                self.run_discovery()
        self.metadata = original
        (self.target / "stale.kani-metadata.json").write_text(json.dumps(original))
        with self.assertRaises(ValueError):
            self.run_discovery()

    def test_partial_selected_profiles_can_coexist_with_one_complete_profile(self):
        partial = copy.deepcopy(self.metadata)
        partial["proof_harnesses"] = partial["proof_harnesses"][:1]
        (self.target / "selected.kani-metadata.json").write_text(json.dumps(partial))
        self.run_discovery()
        partial["proof_harnesses"][0]["pretty_name"] = PREFIX + "unexpected"
        (self.target / "selected.kani-metadata.json").write_text(json.dumps(partial))
        with self.assertRaises(ValueError):
            self.run_discovery()

    def test_tree_loop_provenance_and_inventory_cannot_be_weakened(self):
        original = copy.deepcopy(self.output)
        for mutate in (
            lambda loops: loops.pop(),
            lambda loops: loops.append(copy.deepcopy(loops[-1])),
            lambda loops: loops[-1]["sourceLocation"].update(line="559"),
            lambda loops: loops[-1]["sourceLocation"].update(file="/other/node.rs"),
            lambda loops: loops[-1]["sourceLocation"].update(function="unrelated::parent_links"),
            lambda loops: loops[-1].update(name="_Rtree_parent.1"),
        ):
            self.output = copy.deepcopy(original)
            mutate(self.output[0]["loops"])
            with self.assertRaises(ValueError):
                self.run_discovery()

    def test_stubbed_or_unsupported_or_wrong_source_harness_is_rejected(self):
        original = copy.deepcopy(self.metadata)
        for field, value in (("unsupported_features", ["feature"]),):
            self.metadata = copy.deepcopy(original)
            self.metadata[field] = value
            with self.assertRaises(ValueError):
                self.run_discovery()
        for change in (
            lambda h: h["attributes"].update(stubs=["replacement"]),
            lambda h: h.update(original_file="other.rs"),
            lambda h: h.update(has_loop_contracts=True),
        ):
            self.metadata = copy.deepcopy(original)
            change(self.metadata["proof_harnesses"][0])
            with self.assertRaises(ValueError):
                self.run_discovery()

    def test_missing_binary_and_outside_target_artifact_are_rejected(self):
        self.linked.unlink()
        with self.assertRaises(ValueError):
            self.run_discovery()
        outside = self.workspace / "outside.out"
        outside.touch()
        accepted = next(h for h in self.metadata["proof_harnesses"] if h["pretty_name"] == PREFIX + ACCEPT)
        accepted["goto_file"] = str(self.workspace / "outside.symtab.out")
        with self.assertRaises(ValueError):
            self.run_discovery()

    def test_wrong_version_or_process_source_provenance_is_rejected(self):
        original = copy.deepcopy(self.output)
        for field, value in (("function", "other::Sha1State::process"), ("file", "/other/src/lib.rs"),
                             ("line", "430"), ("column", "10")):
            self.output = copy.deepcopy(original)
            self.output[0]["loops"][0]["sourceLocation"][field] = value
            with self.assertRaises(ValueError):
                self.run_discovery()
        self.output = original
        (self.workspace / "Cargo.lock").write_text(
            '[[package]]\nname = "sha1_smol"\nversion = "1.0.2"\n')
        with self.assertRaises(ValueError):
            self.run_discovery()

    def test_missing_duplicate_or_injectable_loop_identifier_is_rejected(self):
        original = copy.deepcopy(self.output)
        for loops in ([], [original[0]["loops"][0]] * 2):
            self.output = [{"loops": loops}]
            with self.assertRaises(ValueError):
                self.run_discovery()
        self.output = original
        self.output[0]["loops"][0]["name"] += ":0,other"
        with self.assertRaises(ValueError):
            self.run_discovery()

    def test_cbmc_failure_or_missing_or_duplicate_json_inventory_is_rejected(self):
        with self.assertRaises(ValueError):
            self.run_discovery(returncode=10)
        for output in ([], {}, [{"loops": []}, {"loops": []}]):
            with self.assertRaises((ValueError, TypeError)):
                self.run_discovery(stdout=json.dumps(output))


if __name__ == "__main__":
    unittest.main()
