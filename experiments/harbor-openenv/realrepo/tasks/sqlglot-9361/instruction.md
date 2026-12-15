You are working in a checkout of tobymao/sqlglot. Fix this GitHub issue in the library's source code.

<issue number="9351" title="Doris: NULLS FIRST / NULLS LAST rewritten as a CASE emulation though Doris supports them">
Doris supports `NULLS FIRST` / `NULLS LAST` in `ORDER BY`, but the Doris generator inherits MySQL's `NULL_ORDERING_SUPPORTED = None`, so it rewrites them as an emulation:

```python
import sqlglot

sqlglot.transpile("SELECT x FROM t ORDER BY x ASC NULLS LAST", read="doris", write="doris")
# ['SELECT x FROM t ORDER BY CASE WHEN x IS NULL THEN 1 ELSE 0 END, x ASC']

sqlglot.transpile("SELECT x FROM t ORDER BY x DESC NULLS FIRST", read="doris", write="doris")
# ['SELECT x FROM t ORDER BY CASE WHEN x IS NULL THEN 1 ELSE 0 END DESC, x DESC']
```

**Expected:** the input is kept as written. Doris runs it natively:
`SELECT x FROM (SELECT 1 AS x UNION ALL SELECT NULL) t ORDER BY x ASC NULLS LAST` returns `1, NULL`.

The default placement already matches Doris: without a modifier, `ORDER BY x ASC` returns `NULL, 1`.

Docs: https://doris.apache.org/docs/4.x/sql-manual/sql-functions/scalar-functions/other-functions/field/ has a `SELECT … ORDER BY … NULLS FIRST` example ("You can also use NULLS FIRST / NULLS LAST to control NULL placement independently of the sort direction").

Checked on `main` (240a0f1). I used an LLM (Claude) to help narrow this down and write it up; I checked the reproductions against SQLGlot and Doris myself.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
