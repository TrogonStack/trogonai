"""Resolve native compiler defaults without inheriting Lean's bundled clang."""
import os
import unittest
from unittest.mock import patch

from extract import compiler_env


class NativeEnvironmentTests(unittest.TestCase):
    def native_query(self, arguments, **_):
        if arguments[-2:] == ["--find", "clang"]:
            return "/native/toolchain/bin/clang\n"
        if arguments[-2:] == ["--find", "clang++"]:
            return "/native/toolchain/bin/clang++\n"
        if arguments[-1] == "--show-sdk-path":
            return "/native/sdk\n"
        self.fail("Unexpected native compiler query")

    def test_macos_missing_native_defaults_use_matching_xcrun_tools(self):
        with patch.dict(os.environ, {}, clear=True), patch("extract.sys.platform", "darwin"), patch("extract.subprocess.check_output", side_effect=self.native_query):
            environment = compiler_env()
        self.assertEqual(environment["CC"], "/native/toolchain/bin/clang")
        self.assertEqual(environment["CXX"], "/native/toolchain/bin/clang++")
        self.assertEqual(environment["SDKROOT"], "/native/sdk")

    def test_macos_explicit_native_configuration_is_preserved(self):
        explicit = {"CC": "/custom/clang", "CXX": "/custom/clang++", "SDKROOT": "/custom/sdk"}
        with patch.dict(os.environ, explicit, clear=True), patch("extract.sys.platform", "darwin"), patch("extract.subprocess.check_output") as query:
            environment = compiler_env()
        for variable, value in explicit.items():
            self.assertEqual(environment[variable], value)
        query.assert_not_called()

    def test_generic_clang_shadowed_by_lean_bundle_uses_native_compiler(self):
        def which(command):
            return "/tools/lean/bin/" + command if command in {"lean", "clang"} else None
        with patch.dict(os.environ, {"CC": "clang"}, clear=True), patch("extract.sys.platform", "darwin"), patch("extract.shutil.which", side_effect=which), patch("extract.subprocess.check_output", side_effect=self.native_query):
            environment = compiler_env()
        self.assertEqual(environment["CC"], "/native/toolchain/bin/clang")

    def test_generic_clang_from_an_explicit_external_toolchain_is_preserved(self):
        def which(command):
            return "/custom/bin/clang" if command == "clang" else "/tools/lean/bin/lean"
        explicit = {"CC": "clang", "CXX": "/custom/clang++", "SDKROOT": "/custom/sdk"}
        with patch.dict(os.environ, explicit, clear=True), patch("extract.sys.platform", "darwin"), patch("extract.shutil.which", side_effect=which), patch("extract.subprocess.check_output") as query:
            environment = compiler_env()
        self.assertEqual(environment["CC"], "clang")
        query.assert_not_called()

    def test_linux_native_configuration_is_unchanged(self):
        explicit = {"CC": "clang", "CXX": "clang++", "SDKROOT": "configured-sdk"}
        with patch.dict(os.environ, explicit, clear=True), patch("extract.sys.platform", "linux"), patch("extract.subprocess.check_output") as query:
            environment = compiler_env()
        for variable, value in explicit.items():
            self.assertEqual(environment[variable], value)
        query.assert_not_called()


if __name__ == "__main__":
    unittest.main()
