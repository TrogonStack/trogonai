You are working in a checkout of tobymao/sqlglot. Fix this GitHub issue in the library's source code.

<issue number="9406" title="postgres: like(s, p) is parsed with its arguments swapped">
PostgreSQL has a builtin function like(string, pattern), the one behind ~~. The postgres dialect parses the function form with SQLite's argument order, like(pattern, string), so the generated SQL tests the opposite match.


```python
import sqlglot

print(sqlglot.parse_one("SELECT like(s, 'a%')", read="postgres").sql("postgres"))
# SELECT 'a%' LIKE s
```

**Expected: SELECT s LIKE 'a%'.**

This is #6172 again, for Postgres: that issue was fixed by mapping LIKE to build_like(exp.Like) in Spark, and Postgres still inherits the base [build_like](https://github.com/tobymao/sqlglot/blob/c891883e936dbeae7fb8af84ec96d43ac4dcbda0/sqlglot/parser.py#L64-L66), which uses SQLite's order.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
