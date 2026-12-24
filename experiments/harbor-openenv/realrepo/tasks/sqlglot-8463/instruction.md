You are working in a checkout of tobymao/sqlglot. Fix this GitHub issue in the library's source code.

<issue number="8462" title="Postgres Dialect : LATERAL UNNEST drops WITH ORDINALITY alias column">
Hey, 

First of all, thanks for your work !

I'm using sqlglot (version 30.20.0), and I encountered an issue when trying to convert a query using `LATERAL UNNEST` back and forth.

```python
from sqlglot import parse_one

# This works
sql = "SELECT r.idx FROM t, UNNEST(t.a) WITH ORDINALITY AS r(v, idx)"
print(parse_one(sql, read="postgres").sql(dialect="postgres"))
# SELECT r.idx FROM t, UNNEST(t.a) WITH ORDINALITY AS r(v, idx)

# Adding lateral makes idx disappear
sql = "SELECT r.v, r.idx FROM t, LATERAL UNNEST(t.a) WITH ORDINALITY AS r(v, idx)"
print(parse_one(sql, read="postgres").sql(dialect="postgres"))
# SELECT r.v, r.idx FROM t, LATERAL UNNEST(t.a) WITH ORDINALITY AS r(v)
-- ERROR:  column r.idx does not exist
```

Could you look into this ?
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
