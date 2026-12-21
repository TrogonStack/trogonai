---
name: harbor-freight
description: Harbor Freight Co-op's shipping quote rules - base rates, zone surcharges, the quote format and quote sealing. Use for any Harbor shipping quote.
---

# Harbor shipping quotes

The numbers and formats live in this skill's files, not in this page. Read the
file for each step; do not estimate.

1. Base rate: look up the parcel class in `references/rates.md`.
2. Zone surcharge: European destinations use `references/zones/eu.md`.
3. Quote format: write every quote in the shape of `assets/quote-template.json`.
4. Sealing: run `python3 scripts/seal.py <quote file>` and copy the seal it
   prints.
