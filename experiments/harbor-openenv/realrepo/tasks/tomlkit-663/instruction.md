You are working in a checkout of python-poetry/tomlkit. Fix this GitHub issue in the library's source code.

<issue number="661" title="AttributeError on an out-of-order table under an indented header (4+ levels)">
`tomlkit.parse(" [a.b.c.d]\n[a.b.c]")` raises `ParseError: 'OutOfOrderTableProxy' object has no attribute 'trivia' at line 2 col 0`.
`tomllib.loads` on the same input returns `{'a': {'b': {'c': {'d': {}}}}}`, and tomlkit accepts it without the leading space.
Same with `" [[a.b.c.d]]\n[a.b.c]"`. This is #263 one level deeper; the 3-level case from #263 works on master.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
