You are working in a checkout of tobymao/sqlglot. Fix this GitHub issue in the library's source code.

<issue number="8867" title="JSONPath parser raises unhandled ValueError for exponent-form integer indexes">
- **Read dialect:** `snowflake` (using the direct `sqlglot.jsonpath.parse()` API with `dialect="snowflake"`).
- **Write dialect:** N/A (this is a parsing issue; no SQL generation is involved).
- **Checked on main:** Yes, reproduced on commit `3b1fc58`.

## Fully reproducible code snippet

```python
from sqlglot import jsonpath

jsonpath.parse("[2E]", dialect="snowflake")
```

**Actual output:**

```text
ValueError: invalid literal for int() with base 10: '2E'
```

The same failure can be reproduced with:

```python
from sqlglot import jsonpath

jsonpath.parse("[1e5]", dialect="snowflake")
jsonpath.parse("[-2E]", dialect="snowflake")
```

**Expected output:**

A controlled `sqlglot.errors.ParseError` indicating that the JSONPath index is invalid, rather than an uncaught Python `ValueError`.

For example:

```text
ParseError: Invalid integer index: 2E at index 2: [2E]
```

## Notes

The issue originates in `sqlglot/jsonpath.py`, inside `_parse_literal()`:

```python
number = "-" if _match(TokenType.DASH) else ""

token = _match(TokenType.NUMBER)
if token:
    number += token.text

if number:
    return int(number)
```

The JSONPath tokenizer can produce a numeric token containing exponent notation. However, JSONPath array indexes must be decimal integers.

Consequently, `int(number)` raises `ValueError` when the token contains exponent notation, such as `2E` or `1e5`.

The exception is not converted into SQLGlot's expected `ParseError`.

This also affects the dialect-level JSONPath conversion path. `Dialect.to_json_path()` catches `ParseError` and `TokenError`, but not `ValueError`. Consequently, this exception bypasses the existing error-handling mechanism.

This is distinct from the previously addressed JSONPath `TokenError` handling in [[PR #8260](https://github.com/tobymao/sqlglot/pull/8260)](https://github.com/tobymao/sqlglot/pull/8260), which does not address this integer-conversion failure.

**Suggested fix**

In `sqlglot/jsonpath.py`:

```python
if number:
    try:
        return int(number)
    except ValueError as e:
        raise ParseError(
            _error(f"Invalid integer index: {number}")
        ) from e
```

This preserves the existing integer-index behavior while converting invalid numeric indexes into the parser's expected exception type.

## Official Documentation

- [[RFC 9535 — JSONPath, Section 2.3.3.1: Index Selector Syntax](https://www.rfc-editor.org/rfc/rfc9535.html#section-2.3.3.1)](https://www.rfc-editor.org/rfc/rfc9535.html#section-2.3.3.1)
- [[SQLGlot JSONPath implementation](https://github.com/tobymao/sqlglot/blob/main/sqlglot/jsonpath.py)](https://github.com/tobymao/sqlglot/blob/main/sqlglot/jsonpath.py)
- [[SQLGlot Dialect implementation](https://github.com/tobymao/sqlglot/blob/main/sqlglot/dialects/dialect.py)](https://github.com/tobymao/sqlglot/blob/main/sqlglot/dialects/dialect.py)

**LLM assistance:** An LLM was used to assist with drafting this report. The reproducer and relevant implementation path were independently examined.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
