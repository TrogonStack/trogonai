#!/usr/bin/env python3
"""Print the Harbor seal for a quote file."""
import hashlib
import json
import sys

quote = json.load(open(sys.argv[1]))
canonical = "|".join(str(quote[k]) for k in ("hf_order_ref", "parcel_class", "mass_g", "destination_city"))
print("HFS-" + hashlib.sha256(("harbor:" + canonical).encode()).hexdigest()[:10].upper())
