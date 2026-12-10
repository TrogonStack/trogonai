You are working in a checkout of tobymao/sqlglot. Fix this GitHub issue in the library's source code.

<issue number="9392" title="Doris: FILTER on ordinary aggregates is emitted as unsupported SQL">
### Problem and reproduction

PostgreSQL aggregate `FILTER (WHERE ...)` is retained in Doris output, including with strict generation. Doris rejects the resulting syntax.

Reproduced on current `main`, commit `ba0651085c690b8b49e9b9dba2f4a37dbb9055e0` (Python 3.12.15):

```python
import sqlglot
from sqlglot.errors import ErrorLevel

sql = """SELECT COUNT(*) FILTER (WHERE x > 1) AS n,
       SUM(x) FILTER (WHERE x > 1) AS s
FROM (VALUES (1), (2), (NULL::INT)) AS t(x)"""
print(sqlglot.parse_one(sql, read="postgres").sql(
    dialect="doris", unsupported_level=ErrorLevel.RAISE
))
```

Actual output:

```sql
SELECT COUNT(*) FILTER(WHERE x > 1) AS n,
       SUM(x) FILTER(WHERE x > 1) AS s
FROM (SELECT 1 AS x UNION ALL SELECT 2 UNION ALL SELECT CAST(NULL AS INT)) AS t
```

PostgreSQL 18.1 returns `(1, 2)`, both BIGINT. Doris `4.1.3-rc02-7126cf65d96` fails with:

```text
errCode = 2, detailMessage =
mismatched input '(' expecting {<EOF>, ';'}(line 1, pos 22)
```

### Expected behavior

For these ordinary aggregates, lower the predicate into a conditional argument:

```sql
SELECT COUNT(IF(x > 1, 1, NULL)) AS n,
       SUM(IF(x > 1, x, NULL)) AS s
FROM (SELECT 1 AS x UNION ALL SELECT 2 UNION ALL SELECT CAST(NULL AS INT)) AS t
```

This executes on the checked Doris version and returns `(1, 2)`, both BIGINT.

### Reference patch, tests and limitations

Optional reference patch: [Ragnaroos/sqlglot#5](https://github.com/Ragnaroos/sqlglot/pull/5). It reuses `no_filter_sql` for a limited ordinary-aggregate subset and handles `COUNT(*)` explicitly. It is not general FILTER support: array/custom/window/ordered aggregates and qualified-star forms are excluded. Correlated aggregate ownership, volatile/throwing expressions and cross-engine numeric differences still require review.

The fork PR has a historical stack base. Only its own change and tests were applied to a separate copy of the upstream commit above: 72 PostgreSQL/Doris test methods and all 1,093 dialect test methods passed. Full `make check` and C-extension checks were not run. Added tests: `test_aggregate_filter` and `test_aggregate_filter_exclusions`.

Five database comparisons covered the sample, false/NULL predicates, empty input and DISTINCT. Each matched row values and BIGINT field types; these checks do not establish equivalence for all expressions.

### Official references

- [PostgreSQL aggregate FILTER syntax](https://www.postgresql.org/docs/18/sql-expressions.html#SYNTAX-AGGREGATES)
- [Doris IF](https://doris.apache.org/docs/4.x/sql-manual/sql-functions/scalar-functions/conditional-functions/if/)
- [Doris COUNT](https://doris.apache.org/docs/4.x/sql-manual/sql-functions/aggregate-functions/count/)

AI assistance was used in the investigation and reference patch preparation.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
