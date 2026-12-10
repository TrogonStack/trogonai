You are working in a checkout of python-poetry/tomlkit. Fix this GitHub issue in the library's source code.

<issue number="731" title="Deleting one of several nested dotted keys in an inline table writes invalid TOML">
**Describe the bug**

When an inline table holds two or more dotted keys under the same two-level prefix, deleting one of them writes `prefix = {}` next to the keys that are left. That defines the table twice, so neither `tomllib` nor tomlkit can read the output back.

```python
import tomlkit

doc = tomlkit.parse("x = {a.b.c = 1, a.b.d = 2}\n")
del doc["x"]["a"]["b"]["c"]

print(doc.unwrap())         # {'x': {'a': {'b': {'d': 2}}}}  (correct)
print(tomlkit.dumps(doc))   # x = {a.b = {}, a.b.d = 2}
tomlkit.parse(tomlkit.dumps(doc))
# tomlkit.exceptions.KeyAlreadyPresent: Key "b" already exists.
```

`tomllib.loads` rejects it too: `Cannot mutate immutable namespace ('a', 'b', 'd')`.

The same happens when deleting the last or a middle key (`x = {a.b.c = 1, a.b.d = 2, a.b.e = 3}` gives `x = {a.b.c = 1, a.b = {}, a.b.e = 3}`), with deeper prefixes (`a.b.c.d` / `a.b.c.e`), and when the inline table sits inside a `[table]`.

**Expected**

`x = { a.b.d = 2}` (or any valid TOML that reads back as `{'x': {'a': {'b': {'d': 2}}}}`).

**Cause**

Each dotted line is stored as its own `a` -> `b` chain, so `x["a"]["b"]` is an `OutOfOrderTableProxy` over the two `b` parts. When `__delitem__` empties one part, `_remove_table()` removes it from `self._container`. For a single-level prefix that is the inline table's own container, but for `x["a"]["b"]` it is the merged `_internal_container` of the `x["a"]` proxy, which is never rendered. The emptied `b` stays in the real first `a` part, and `InlineTable._render_dotted()` then writes it as `a.b = {}` (the fallback added in #664 for #662).

Tested on master at 3cdcbde with Python 3.12.

I have a fix with regression tests and can open a PR.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
