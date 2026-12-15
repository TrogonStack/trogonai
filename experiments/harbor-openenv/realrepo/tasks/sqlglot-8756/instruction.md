You are working in a checkout of tobymao/sqlglot. Fix this GitHub issue in the library's source code.

<issue number="8754" title="Optimizer removes CROSS JOIN inputs that are filtered empty or grouped into multiple rows">
**Before you file an issue**
- Read and write dialect: `duckdb`.
- Reproduced on current `main`, `b994fa759bb85182ae4a589c1d01973829236047`, with DuckDB 2.0.0. This uses the source checkout, not a released SQLGlot version.

An unused CROSS JOIN is removed even when its right side is empty or produces multiple groups. None of the failing examples below uses `LIMIT 1`, so these are separate cases from #8750.

**Fully reproducible code snippet**

```python
import duckdb
import sqlglot
from sqlglot.optimizer import optimize

con = duckdb.connect(':memory:')
con.execute('CREATE TABLE x(a INT); INSERT INTO x VALUES (1)')
con.execute('CREATE TABLE y(a INT); INSERT INTO y VALUES (1), (2)')
schema = {'x': {'a': 'INT'}, 'y': {'a': 'INT'}}

for rhs in [
    'SELECT 1 AS b WHERE FALSE',
    'SELECT COUNT(*) AS b FROM y HAVING FALSE',
    'SELECT 1 AS b LIMIT 0',
    'SELECT 1 AS b OFFSET 1',
    'SELECT COUNT(*) AS b FROM y GROUP BY y.a',
    'SELECT COUNT(*) AS b FROM y WHERE FALSE',  # one-row control
    'SELECT 1 AS b',                          # one-row control
]:
    sql = 'SELECT x.a FROM x CROSS JOIN (' + rhs + ') AS z'
    optimized = optimize(
        sqlglot.parse_one(sql, read='duckdb'), schema=schema, dialect='duckdb'
    ).sql(dialect='duckdb')
    print(rhs)
    print('original:', con.execute(sql).fetchall())
    print('optimized:', con.execute(optimized).fetchall())
con.close()
```

Actual output:

```text
SELECT 1 AS b WHERE FALSE
original: []
optimized: [(1,)]
SELECT COUNT(*) AS b FROM y HAVING FALSE
original: []
optimized: [(1,)]
SELECT 1 AS b LIMIT 0
original: []
optimized: [(1,)]
SELECT 1 AS b OFFSET 1
original: []
optimized: [(1,)]
SELECT COUNT(*) AS b FROM y GROUP BY y.a
original: [(1,), (1,)]
optimized: [(1,)]
SELECT COUNT(*) AS b FROM y WHERE FALSE
original: [(1,)]
optimized: [(1,)]
SELECT 1 AS b
original: [(1,)]
optimized: [(1,)]
```

Expected: the optimized and original rows should agree, including duplicates. The four empty right sides should keep the result empty. The grouped aggregate should retain both copies of `(1,)`. The last two examples are one-row controls and already agree.

The same five mismatches occur with `eliminate_joins` alone. `_has_single_output_row` accepts any FROM-less SELECT and any projection consisting entirely of aggregates, without accounting for filters, grouping, LIMIT 0, or OFFSET. A scalar aggregate without GROUP BY still produces one row on empty input, so a fix should preserve that control.

I checked this separately from the pending LIMIT-1 and DISTINCT-ON fixes. Reporting the reproducer first, as requested in CONTRIBUTING; I have not opened another PR for these cases.

**Official Documentation**
- [DuckDB GROUP BY](https://duckdb.org/docs/2.0/sql/query_syntax/groupby)
- [DuckDB LIMIT and OFFSET](https://duckdb.org/docs/2.0/sql/query_syntax/limit)

AI assistance: Codex and DeepSeek helped investigate this report. The code and output above were executed against the specified source revision and a real DuckDB connection.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
