#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
exec mise exec github:leanprover/lean4@4.34.0 python@3.14.5 -- python3 -B verify.py
