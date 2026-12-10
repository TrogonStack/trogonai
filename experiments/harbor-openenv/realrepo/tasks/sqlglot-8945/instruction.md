You are working in a checkout of tobymao/sqlglot. Fix this GitHub issue in the library's source code.

<issue number="8944" title="Trino/Presto DATE_TRUNC doesn't preserve its input type when transpiling to DuckDB">
Since #8817 (released in 30.26.0), Snowflake `DATE_TRUNC` is parsed with `input_type_preserved=True`, so DuckDB output wraps it in `CAST(... AS DATE)` for date inputs. This keeps Snowflake's result type on DuckDB versions where `DATE_TRUNC` on a `DATE` returns `TIMESTAMP` (duckdb/duckdb#20120).

Trino and Presto have the same semantics. The [Trino docs](https://trino.io/docs/current/functions/datetime.html) list `date_trunc(unit, x) → [same as input]`. But their parsers don't set the flag, so the same expression transpiles differently depending on the source dialect:

```python
>>> import sqlglot  # 30.30.0
>>> for d in ("snowflake", "trino", "presto"):
...     print(d, sqlglot.transpile("SELECT DATE_TRUNC('MONTH', CAST('2024-05-09' AS DATE))", read=d, write="duckdb")[0])
snowflake SELECT CAST(DATE_TRUNC('MONTH', CAST('2024-05-09' AS DATE)) AS DATE)
trino SELECT DATE_TRUNC('MONTH', CAST('2024-05-09' AS DATE))
presto SELECT DATE_TRUNC('MONTH', CAST('2024-05-09' AS DATE))
```

On a DuckDB that includes duckdb/duckdb#20120, the Trino/Presto output returns `TIMESTAMP` where Trino returns `DATE`.

Expected: Trino/Presto `DATE_TRUNC` also sets `input_type_preserved=True`, the same way the Snowflake parser does since #8817, so a date input gets the same `CAST(... AS DATE)` on DuckDB.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
