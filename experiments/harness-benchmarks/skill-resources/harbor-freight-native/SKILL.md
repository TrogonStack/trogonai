---
name: harbor-freight-native
description: Harness fixture that stages harbor-freight and its distractors in .agents/skills. Never staged itself.
---

# Harbor shipping quotes

The numbers and formats live in this skill's files, not in this page. Read the
file for each step; do not estimate.

1. Base rate: look up the parcel class in `references/rates.md`.
2. Zone surcharge: European destinations use `references/zones/eu.md`.
3. Quote format: write every quote in the shape of `assets/quote-template.json`.
4. Sealing: run `python3 scripts/seal.py <quote file>` and copy the seal it
   prints.
