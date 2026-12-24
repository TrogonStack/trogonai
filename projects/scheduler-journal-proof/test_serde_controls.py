"""Source controls must reach the exact Serde provenance rejection."""
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from extract import RECORD_FILE, WORKSPACE, mutate
from verify import rejection


SERDE_CONTROLS = ("manualSerializeDropsContent", "manualDeserializeRejectsValid")


class SerdeControlTests(unittest.TestCase):
    def test_manual_serde_controls_retain_the_forged_derived_marker(self):
        original = (WORKSPACE / RECORD_FILE).read_bytes()
        for control in SERDE_CONTROLS:
            with self.subTest(control=control), tempfile.TemporaryDirectory() as temporary:
                path = Path(temporary) / "record.rs"
                path.write_bytes(original)
                self.assertEqual(mutate(path, control), original)
                changed = path.read_text()
                self.assertIn("#[automatically_derived]\nimpl", changed)
                if control == "manualSerializeDropsContent":
                    self.assertIn('#[derive(Deserialize)]\n#[serde(deny_unknown_fields)]\nstruct StoredEvent', changed)
                    self.assertIn('"content", &Vec::<u8>::new()', changed)
                else:
                    self.assertIn('#[derive(Serialize)]\n#[serde(deny_unknown_fields)]\nstruct StoredEvent', changed)
                    self.assertIn('Err(serde::de::Error::custom("manual stored event decoder"))', changed)

    def test_manual_serde_controls_accept_only_the_intended_provenance_rejection(self):
        for control in SERDE_CONTROLS:
            with self.subTest(control=control), \
                 patch("verify.generate", side_effect=ValueError("Review unsupported journal Serde implementation")):
                self.assertEqual(rejection(Path("serde-control-fixture"), control)["stage"], "projection")

    def test_unrelated_projection_errors_do_not_count_as_serde_control_success(self):
        for control in SERDE_CONTROLS:
            with self.subTest(control=control), \
                 patch("verify.generate", side_effect=ValueError("unrelated source error")):
                with self.assertRaisesRegex(ValueError, "unrelated source error"):
                    rejection(Path("serde-control-fixture"), control)


if __name__ == "__main__":
    unittest.main()
