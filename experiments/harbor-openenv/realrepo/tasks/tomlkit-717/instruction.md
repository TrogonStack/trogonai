You are working in a checkout of python-poetry/tomlkit. Fix this GitHub issue in the library's source code.

<issue number="632" title="tomlkit 0.15.1 fails on out-of-order table header">
tomlkit 0.15.1 and earlier fail to parse out-of-order table header. The following example is valid TOML and loads fine with stdlib `tomllib`.

```python
import tomllib, tomlkit

doc = """\
[a]
b.c = 1
b.d = 2

[x]
y = 1

[a.b.e]
f = 3
"""

tomllib.loads(doc)   # OK
tomlkit.loads(doc)   # ParseError: Key "b" already exists. at line 9 col 0
```

We noticed this problem while parsing the `pyproject.toml` file of `geventhttpclient-2.5.0` https://raw.githubusercontent.com/geventhttpclient/geventhttpclient/refs/tags/2.5.0/pyproject.toml . See https://github.com/python-wheel-build/fromager/issues/1356
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
