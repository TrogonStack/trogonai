You are working in a checkout of tobymao/sqlglot. Fix this GitHub issue in the library's source code.

<issue number="9403" title="simplify re-associates date + interval arithmetic, which changes month-end results">
`simplify` re-associates `+` when a date and intervals are involved. Month arithmetic isn't associative because of month-end clamping, so the result changes. Checked on main (c891883), read and write dialect `duckdb`, results from DuckDB 1.5.6.

```python
import duckdb
from sqlglot import parse_one
from sqlglot.optimizer.simplify import simplify

con = duckdb.connect()
con.execute("CREATE TABLE t AS SELECT DATE '2024-01-31' AS d")

for sql in (
    "SELECT d + (INTERVAL '1' MONTH + INTERVAL '1' MONTH) AS x FROM t",
    "SELECT CAST('2024-01-31' AS DATE) + (INTERVAL '1' MONTH + INTERVAL '1' MONTH) AS x",
    "SELECT INTERVAL '1' MONTH + INTERVAL '1' MONTH + CAST('2024-01-31' AS DATE) AS x",
):
    out = simplify(parse_one(sql, read="duckdb")).sql("duckdb")
    print(out)
    print(con.sql(sql).fetchone()[0], "->", con.sql(out).fetchone()[0])
```

```
SELECT d + INTERVAL '1' MONTH + INTERVAL '1' MONTH AS x FROM t
2024-03-31 00:00:00 -> 2024-03-29 00:00:00
SELECT CAST('2024-03-29' AS DATE) AS x
2024-03-31 00:00:00 -> 2024-03-29
SELECT CAST('2024-03-29' AS DATE) AS x
2024-03-31 00:00:00 -> 2024-03-29
```

Expected 2024-03-31 in all three: the engine adds the two intervals first (2 months), while the simplified query adds one month twice (2024-02-29, then 2024-03-29).

Two things cause this. `simplify_parens` unwraps `x + (a + b)` into `x + a + b`. And `_flat_simplify` flattens the `Add` chain, so `_simplify_binary` can fold the date with an interval that isn't next to it, which is what happens in the third query (no parentheses there).

The same applies to interval columns. `test_date_interval_timestamp` in `tests/dialects/test_postgres.py` expects `t.i + DATE '2024-01-01' + INTERVAL '1 day'` to become `t.i + CAST('2024-01-02' AS TIMESTAMP)`. With `DATE '2024-01-30'` and `t.i = INTERVAL '1' MONTH`, the simplified form gives 2024-02-29 and the original gives 2024-03-01.

Possible fix: in `simplify_parens`, keep the parentheses when the inner `Add` has an `exp.Interval` operand, and in `_simplify_binary`, only fold date + interval for `exp.Add` when both operands have the same parent (like the existing `Sub`/`Div` check). I tried this locally: the queries above match DuckDB, plain `DATE + INTERVAL + INTERVAL` chains still fold, and the only new test failure is the `test_date_interval_timestamp` case above, which then stays `t.i + CAST('2024-01-01' AS DATE) + INTERVAL '1 DAY'`.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
