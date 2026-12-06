#!/bin/sh
# Stage harbor-freight and six unrelated skills where every compared harness looks.
set -eu
src=$(cd "$(dirname "$0")/../agents-skills" && pwd)
mkdir -p .agents/skills
cp -R "$src"/. .agents/skills/
