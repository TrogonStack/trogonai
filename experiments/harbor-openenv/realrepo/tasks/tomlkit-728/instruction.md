You are working in a checkout of python-poetry/tomlkit. Fix this GitHub issue in the library's source code.

<issue number="727" title="Parser accepts non-ASCII digits in numbers, producing wrong values (`1٠` parses as 10)">
tomlkit accepts Unicode decimal digits inside number tokens and converts
them with Python semantics, so invalid TOML documents parse successfully —
in several cases to silently wrong values. TOML numbers consist of ASCII
digits only, so all of the following should be rejected.

Reproduced on tomlkit 0.15.3:

```python
import tomlkit

tomlkit.parse('x = 1\u0660\n').unwrap()    # {'x': 10}   (U+0660 ARABIC-INDIC DIGIT ZERO)
tomlkit.parse('x = 0x1\u0660\n').unwrap()  # {'x': 16}
tomlkit.parse('x = 1.\u0660\n').unwrap()   # {'x': 1.0}
tomlkit.parse('x = 1e\u0661\n').unwrap()   # {'x': 10.0}  (U+0661)
tomlkit.parse('x = 1\uff10\n').unwrap()    # {'x': 10}    (U+FF10 FULLWIDTH DIGIT ZERO)
```

A non-ASCII digit in leading position is rejected (`x = \u0660` raises
`UnexpectedCharError`), so the grammar does validate digits — but once an
ASCII digit (or a base prefix, `.`, or exponent marker) has started the
token, subsequent digits are apparently matched by a Unicode-aware class
and/or converted via Python's `int()`/`float()`, both of which accept all
Unicode decimal digits.

For comparison, tomllib rejects every input above, as do the other TOML
parsers I tested. These are the toml-test cases
`invalid/integer/arabic-zero-01`, `invalid/integer/arabic-zero-02`,
`invalid/float/arabic-zero-01`, `invalid/float/arabic-zero-03`, and
`invalid/float/arabic-zero-04`, which tomlkit currently fails.

Related, and possibly the same root cause (character classes broader than
the spec's): a vertical tab or form feed after a value is accepted as
whitespace (`x = 1\v`, `x = 1\f`), where the TOML spec allows only space
and tab.

Disclosure: this report came out of a differential-testing pass across
several TOML parsers, done with AI assistance; every example above was
reproduced and verified before filing.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
