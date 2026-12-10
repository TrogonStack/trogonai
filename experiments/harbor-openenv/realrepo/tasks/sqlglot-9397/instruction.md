You are working in a checkout of tobymao/sqlglot. Fix this GitHub issue in the library's source code.

<issue number="9387" title="ClickHouse: ARRAY JOIN operand with tuple element access or subscript fails to parse (`ARRAY JOIN (f(s)).2 AS x`)">
**Before you file an issue**
- read dialect: `clickhouse`, write dialect: `clickhouse`
- reproduced on main (fb46cd7) and on 30.35.0

**Fully reproducible code snippet**

```python
import sqlglot

for sql in [
    "SELECT x FROM t ARRAY JOIN (JSONExtractKeysAndValuesRaw(s)).2 AS x",
    "SELECT x FROM t ARRAY JOIN JSONExtractKeysAndValuesRaw(s).2 AS x",
    "SELECT x FROM t ARRAY JOIN tup.2 AS x",
    "SELECT x FROM t ARRAY JOIN (f(s))[1] AS x",
    "SELECT x FROM t ARRAY JOIN f(s).a AS x",
    "SELECT x FROM t ARRAY JOIN arr[1] AS x",
    "SELECT (JSONExtractKeysAndValuesRaw(s)).2 AS x FROM t",
    "SELECT x FROM t ARRAY JOIN tupleElement(JSONExtractKeysAndValuesRaw(s), 2) AS x",
]:
    try:
        print("OK  ", sqlglot.parse_one(sql, read="clickhouse").sql(dialect="clickhouse"))
    except Exception as e:
        print("FAIL", type(e).__name__, str(e).splitlines()[0])
```

Output:

```
FAIL ParseError Invalid expression / Unexpected token. Line 1, Col: 60.
FAIL ParseError Expected table name but got <Token token_type: TokenType.NUMBER, text: 2, line: 1, col: 59, start: 58, end: 58, comments: []>. Line 1, Col: 59.
FAIL ParseError Expected table name but got <Token token_type: TokenType.NUMBER, text: 2, line: 1, col: 32, start: 31, end: 31, comments: []>. Line 1, Col: 32.
FAIL ParseError Invalid expression / Unexpected token. Line 1, Col: 34.
FAIL ValueError Name needs to be a string or an Identifier, got: <class 'sqlglot.expressions.core.Anonymous'>
OK   SELECT x FROM t ARRAY JOIN arr[1]
OK   SELECT (JSONExtractKeysAndValuesRaw(s)).2 AS x FROM t
OK   SELECT x FROM t ARRAY JOIN tupleElement(JSONExtractKeysAndValuesRaw(s), 2) AS x
```

Expected: statements 1–6 parse and round-trip unchanged. ClickHouse accepts all of them (`formatQuery` on 26.3 parses each one).

Three different symptoms:
- 1–4: `ParseError`. The same expressions parse in the `SELECT` list (statement 7) and in `WHERE`.
- 5: an uncaught `ValueError` instead of a `ParseError`.
- 6: parses, but the alias is lost in the generated SQL (`ARRAY JOIN arr[1]`), so the query changes meaning.

What I think happens: `ClickHouseParser._parse_join` parses the right-hand side with the table parser and turns the `Table` nodes into `Column` afterwards (#4254 / #4258). An operand that is not shaped like a table reference (tuple element access, subscript on a parenthesized expression) does not fit that path.

How we hit it: ClickHouse itself rewrites `ARRAY JOIN f(s).2 AS x` to `ARRAY JOIN (f(s)).2 AS x` in `SHOW CREATE` / `system.tables.create_table_query`. A `CREATE MATERIALIZED VIEW ... AS SELECT ... ARRAY JOIN (f(s)).2 AS x` therefore falls back to `Command` ("contains unsupported syntax"), and tools that parse view definitions read back from ClickHouse (DataHub's ingestion in our case) get no lineage from it.

**Official Documentation**

https://clickhouse.com/docs/sql-reference/statements/select/array-join: `[LEFT] ARRAY JOIN <array>` takes a list of expressions with optional aliases.
https://clickhouse.com/docs/sql-reference/operators#access-operators: `a.N` is `tupleElement(a, N)`.

**LLM disclosure**

This report was prepared with the help of an LLM (Claude). The snippets above were run on main (`fb46cd7`) and on 30.35.0 before filing, and the outputs shown come from those runs. Added after filing, as `CONTRIBUTING.md` asks to disclose LLM use.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
