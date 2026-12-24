You are working in a checkout of tobymao/sqlglot. Fix this GitHub issue in the library's source code.

<issue number="9313" title="Snowflake: positional bind followed by cast fails to parse">
**Environment**

- SQLGlot 30.33.0 and upstream `main` at `089891f2521780e2c5b243005017af9db62f25a6`
- Python 3.11.16
- Read dialect: Snowflake

**Fully reproducible code snippet**

```python
import sqlglot

try:
    sqlglot.parse_one("SELECT ?::NUMBER(10,2)", read="snowflake")
except sqlglot.errors.ParseError as exc:
    print(f"{type(exc).__name__}: {str(exc)!r}")
```

Actual output:

```text
ParseError: 'Invalid expression / Unexpected token. Line 1, Col: 10.\n  SELECT \x1b[4m?::\x1b[0mNUMBER(10,2)'
```

The escape sequences are SQLGlot's underline formatting, shown by `repr()`.

Expected: parse the placeholder followed by a cast. The equivalent spaced query works:

```python
sqlglot.parse_one("SELECT ? :: NUMBER(10,2)", read="snowflake")
# SELECT CAST(? AS DECIMAL(10, 2))
```

The Snowflake tokenizer currently emits `?::` as a single `QDCOLON` token. With Snowflake's Python connector using `paramstyle="qmark"`, `SELECT ?::NUMBER(10,2)` with a `Decimal("12.50")` binding returns `Decimal("12.50")`.

**Official documentation**

- [Python connector qmark bindings](https://docs.snowflake.com/en/developer-guide/python-connector/python-connector-example#qmark-or-numeric-binding)
- [CAST and `::`](https://docs.snowflake.com/en/sql-reference/functions/cast)

There is also a [Snowflake JDBC example](https://stackoverflow.com/questions/61648537/snowflake-jdbc-batch-insert-fails-with-bind-variable-not-set-when-specifying) where the author reports that `?::TIMESTAMP_NTZ` works for ordinary inserts, while describing a separate batch issue.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
