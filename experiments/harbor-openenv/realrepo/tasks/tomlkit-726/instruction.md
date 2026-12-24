You are working in a checkout of python-poetry/tomlkit. Fix this GitHub issue in the library's source code.

<issue number="725" title="0.15.3: `str`-based Enum values are written as `'Color.RED'` instead of their value">
Since 0.15.3, a value that is a `str` subclass with its own `__str__`, such as a `(str, Enum)` member, is written using `__str__` instead of its string value. 0.15.2 wrote the value.

```python
import enum, tomlkit

class Color(str, enum.Enum):
    RED = "red"

doc = tomlkit.document()
doc["color"] = Color.RED
print(tomlkit.dumps(doc))
```

| tomlkit | Python 3.10.19 | Python 3.12.3 |
|---|---|---|
| 0.15.2 (PyPI) | `color = "red"` | `color = "red"` |
| 0.15.3 (PyPI) | `color = "Color.RED"` | `color = "Color.RED"` |

If `__str__` returns text with a quote, the output is not valid TOML. For example, with `def __str__(self): return 'shown "x'` the output is `k = "shown "x"`, and `tomlkit.parse` rejects it.

It starts at 73078ea ("Speed up escaping strings and keys when writing TOML", #709). When no character needs escaping, `escape_string` in `tomlkit/_utils.py` now returns `str(s)`. For a `str` subclass that calls the subclass's `__str__`. Before #709 the result was built from the characters of `s`, so it was always the underlying string. `return str.__str__(s)` keeps the speed-up and returns the underlying text; with that one-line change on master (3cdcbde) the example prints `color = "red"` and the test suite passes (803 passed, 1 skipped, `tests/test_toml_tests.py` excluded because its data files are not in the checkout).

Found while testing code-review tools on recent tomlkit commits; reproduced with the PyPI wheels above.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
