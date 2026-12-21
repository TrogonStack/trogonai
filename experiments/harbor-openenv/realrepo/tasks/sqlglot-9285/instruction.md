You are working in a checkout of tobymao/sqlglot. Fix this GitHub issue in the library's source code.

<issue number="9269" title="SQLite: parenthesized SELECT operands of EXCEPT/UNION/INTERSECT produce a syntax error">
SQLite does not accept a parenthesized query as an operand of a set operation, but sqlglot writes one when the source query has it:

```python
import sqlglot
sqlglot.transpile("(SELECT DISTINCT a FROM t) EXCEPT (SELECT DISTINCT a FROM u)", read="duckdb", write="sqlite")
# ['(SELECT DISTINCT a FROM t) EXCEPT (SELECT DISTINCT a FROM u)']
```

Running that on SQLite fails with `near "(": syntax error`. TPC-DS Q87 has this shape.

The generator already rewrites a parenthesized operand as `SELECT * FROM (...)` when `SET_OP_PARENTHESIZED_OPERANDS` is off (SQLite only), but only when the operand is itself a set operation. Expected output:

```sql
SELECT * FROM (SELECT DISTINCT a FROM t) EXCEPT SELECT * FROM (SELECT DISTINCT a FROM u)
```

Suggested fix: in `Generator.setop_sql`, change `isinstance(node.unnest(), exp.SetOperation)` to `isinstance(node.unnest(), exp.Query)`, with tests in `tests/dialects/test_sqlite.py`: https://github.com/BenchBox-dev/benchbox-sqlglot/commit/1d53fac835afd11e875ccda8cf036b238894474d. I checked the outputs on SQLite and compared rows with DuckDB for EXCEPT, INTERSECT, UNION and ORDER BY/LIMIT operands; the full test suite passes.

I can't open a pull request here because the repository now accepts them only from collaborators, so the fix is linked above in case it helps. I found this while running BenchBox benchmarks. The issue and fix were drafted with Claude.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
