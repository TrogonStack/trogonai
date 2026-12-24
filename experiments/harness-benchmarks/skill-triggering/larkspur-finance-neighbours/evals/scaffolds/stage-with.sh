#!/bin/sh
# Stage larkspur-finance and its distractors where every compared harness looks.
set -eu
src=$(cd "$(dirname "$0")/../agents-skills" && pwd)
mkdir -p .agents/skills
cp -R "$src"/. .agents/skills/
