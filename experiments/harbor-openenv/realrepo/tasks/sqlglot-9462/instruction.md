You are working in a checkout of tobymao/sqlglot. Fix this GitHub issue in the library's source code.

<issue number="9450" title="qualify and traverse_scope skip a subquery passed to UNNEST outside FROM, e.g. x IN UNNEST((SELECT ...))">
Read dialect: bigquery
Write dialect: bigquery
Still happens on main: yes, at 9637bba54

**Fully reproducible code snippet**
```python
import sqlglot
from sqlglot.optimizer.qualify import qualify
from sqlglot.optimizer.scope import traverse_scope

schema = {"t": {"a": "INT64"}, "u": {"b": "INT64"}}

for sql in (
    "SELECT a FROM t WHERE a IN UNNEST((SELECT ARRAY_AGG(b) FROM u))",
    "SELECT a FROM t WHERE ARRAY_LENGTH((SELECT ARRAY_AGG(b) FROM u)) > a",
):
    expression = sqlglot.parse_one(sql, read="bigquery")
    print([table.name for scope in traverse_scope(expression) for table in scope.tables])
    print(qualify(expression, schema=schema, dialect="bigquery").sql(dialect="bigquery"))
```

Actual (30.32.0 and main at 9637bba54):
```
['t']
SELECT `t`.`a` AS `a` FROM `t` AS `t` WHERE `t`.`a` IN UNNEST((SELECT ARRAY_AGG(`b`) FROM `u`))
['u', 't']
SELECT `t`.`a` AS `a` FROM `t` AS `t` WHERE ARRAY_LENGTH((SELECT ARRAY_AGG(`u`.`b`) AS `_col_0` FROM `u` AS `u`)) > `t`.`a`
```

Expected: the subquery under `IN UNNEST` gets a scope and is qualified, as the same subquery is in the second query:
```
['u', 't']
SELECT `t`.`a` AS `a` FROM `t` AS `t` WHERE `t`.`a` IN UNNEST((SELECT ARRAY_AGG(`u`.`b`) AS `_col_0` FROM `u` AS `u`))
```

The same happens when the `UNNEST` is a projection: `SELECT UNNEST((SELECT ARRAY_AGG(b) FROM u)) FROM t (postgres, duckdb) and SELECT EXPLODE((SELECT COLLECT_LIST(b) FROM u)) FROM t (spark)` also leave `b` unqualified and `u` out of `traverse_scope`.

**Official Documentation**
BigQuery IN UNNEST: https://cloud.google.com/bigquery/docs/reference/standard-sql/operators#in_operators
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
