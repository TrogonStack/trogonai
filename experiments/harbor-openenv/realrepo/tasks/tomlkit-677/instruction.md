You are working in a checkout of python-poetry/tomlkit. Fix this GitHub issue in the library's source code.

<issue number="675" title="`update()` on an out-of-order table raises `IndexError` after a sub-table fragment was popped">
**Versions tested:** tomlkit 0.15.2 from PyPI (the newest release on 2026-10-21) and the `master` branch at
`eddd27e43a62fe58707c311bfad2f52e72493f53` (its head on 2026-10-21); Python 3.11.10 on Linux.

**Reproduce** (one command):

```
python3 -c '
import tomlkit
doc = tomlkit.parse("[y.y.b]\nc = 1\n[y]\nd = 1\n[y.b]\ne = 2\n[y.y]\n")
doc["y"]["y"].pop("b")
doc["y"].update({"y": [{"z": 1}], "b": {"e": -0.5}})
print(tomlkit.dumps(doc))
'
```

The document is valid TOML: `tomllib.loads` reads it as `{'y': {'y': {'b': {'c': 1}}, 'd': 1, 'b': {'e': 2}}}`.

**Expected:** the update succeeds and the document can be dumped.

**Observed** (the same on both versions):

```
  File ".../tomlkit/container.py", line 1262, in __setitem__
    old_value = self._tables[map_indices[0]][key]
                ~~~~~~~~~~~~^^^^^^^^^^^^^^^^
IndexError: list index out of range
```

Setting the two keys one at a time (`doc["y"]["y"] = [{"z": 1}]`, then `doc["y"]["b"] = {"e": -0.5}`) after the same `pop` does not
raise. We have not looked for the cause.

Found while testing tomlkit's editing API against the standard library's `tomllib` with generated documents.


Possibly related: #196 (out-of-order sections), though that report is about `_insert_after`, not `update()`.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
