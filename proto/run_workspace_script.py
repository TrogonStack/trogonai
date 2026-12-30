"""Runs the workspace script at the path given first.

The contract validator and the crate generator find the repository root relative
to their own files, so they run from the test's private copy of the workspace
instead of the runfiles, whose links lead back to the source tree.
"""

import runpy
import sys

script = sys.argv.pop(1)
sys.argv[0] = script
runpy.run_path(script, run_name="__main__")
