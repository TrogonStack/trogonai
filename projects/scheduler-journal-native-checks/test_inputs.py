"""Prevent mutation patches from changing test inputs or escaping the codec source."""
from pathlib import Path
import subprocess
import tempfile
import unittest

from run import HERE, REPO, SOURCE, hashes


class MutationInputsTests(unittest.TestCase):
    def test_snapshot_rejects_absolute_and_escaping_relative_links(self):
        with tempfile.TemporaryDirectory() as temporary:
            parent = Path(temporary)
            root = parent / "snapshot"
            root.mkdir()
            (parent / "outside.rs").write_text("same contents")
            (root / "inside.rs").write_text("same contents")
            link = root / "link.rs"
            for target in (root / "inside.rs", parent / "outside.rs", Path("../outside.rs")):
                with self.subTest(target=target.name):
                    link.symlink_to(target)
                    with self.assertRaises(ValueError):
                        hashes(root, [Path("link.rs")])
                    link.unlink()
            link.symlink_to("inside.rs")
            self.assertEqual(hashes(root, [Path("link.rs")])["link.rs"], hashes(root, [Path("inside.rs")])["inside.rs"])

    def test_every_patch_changes_only_production_codec_and_reverses_cleanly(self):
        original = (REPO / SOURCE).read_bytes()
        patches = sorted((HERE / "mutations").glob("*.patch"))
        self.assertEqual(len(patches), 8)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / SOURCE
            source.parent.mkdir(parents=True)
            subprocess.run(["git", "init", "--quiet", str(root)], check=True)
            for patch in patches:
                with self.subTest(patch=patch.name):
                    source.write_bytes(original)
                    changed = subprocess.check_output(["git", "apply", "--numstat", str(patch)], cwd=root, text=True)
                    self.assertEqual([line.split("\t")[-1] for line in changed.splitlines()], [SOURCE.as_posix()])
                    subprocess.run(["git", "apply", "--check", str(patch)], cwd=root, check=True)
                    subprocess.run(["git", "apply", str(patch)], cwd=root, check=True)
                    self.assertNotEqual(source.read_bytes(), original)
                    self.assertEqual(sorted(path.relative_to(root) for path in root.rglob("*") if path.is_file() and ".git" not in path.parts), [SOURCE])
                    subprocess.run(["git", "apply", "--reverse", str(patch)], cwd=root, check=True)
                    self.assertEqual(source.read_bytes(), original)


if __name__ == "__main__":
    unittest.main()
