#!/bin/bash
set -euo pipefail

# The upstream fix's non-test files, as merged.
git -C /workspace apply /solution/fix.patch
