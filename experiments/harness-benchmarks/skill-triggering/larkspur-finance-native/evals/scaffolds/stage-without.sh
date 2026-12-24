#!/bin/sh
# Stage only the distractors, so the no-skill arm sees the same listing minus one.
set -eu
src=$(cd "$(dirname "$0")/../agents-skills" && pwd)
mkdir -p .agents/skills
cp -R "$src"/. .agents/skills/
rm -rf .agents/skills/larkspur-finance
