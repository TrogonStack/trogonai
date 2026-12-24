You are working in a checkout of tobymao/sqlglot. Fix this GitHub issue in the library's source code.

<issue number="8715" title="Oracle: non-reserved SAMPLE, QUALIFY, MATCH_RECOGNIZE fail to parse as implicit aliases / column names">
Oracle doesn't reserve `SAMPLE`, `TABLESAMPLE`, `QUALIFY` or `MATCH_RECOGNIZE`, so they can be used as column names and as implicit (no `AS`) aliases. sqlglot fails to parse these with `read="oracle"`. Checked on main (d335f89).

**Fully reproducible code snippet**

```python
import sqlglot

for sql in [
    "SELECT SUBSTR(MIN(SQL_ID || SQL_TEXT), 14, 120) SAMPLE FROM V$SQLAREA",
    "SELECT 1 QUALIFY FROM DUAL",
    "SELECT 1 MATCH_RECOGNIZE FROM DUAL",
    "SELECT 1 TABLESAMPLE FROM DUAL",
    "SELECT sample FROM t",
]:
    sqlglot.parse_one(sql, read="oracle").sql("oracle")
```

```
ParseError: Invalid expression / Unexpected token. Line 1, Col: 59.
ParseError: Required keyword: 'this' missing for <class 'sqlglot.expressions.query.Qualify'>. Line 1, Col: 21.
ParseError: Expecting (. Line 1, Col: 29.
ParseError: Invalid expression / Unexpected token. Line 1, Col: 25.
ParseError: Invalid expression / Unexpected token. Line 1, Col: 18.
```

Expected: `SELECT SUBSTR(MIN(SQL_ID || SQL_TEXT), 14, 120) AS SAMPLE FROM V$SQLAREA`, `SELECT 1 AS QUALIFY FROM DUAL`, etc. With `AS SAMPLE` or `"SAMPLE"` it already works.

All of these run on Oracle 12.1, 19c and 23ai, and `V$RESERVED_WORDS` reports these words as non-reserved (`RESERVED`, `RES_TYPE`, `RES_ATTR` and `RES_SEMI` are all `N`). We hit this with a monitoring query against `V$SQLAREA`.

The cause seems to be that these words get their own clause tokens (`TABLE_SAMPLE`, `QUALIFY`, `MATCH_RECOGNIZE`), which aren't in `ID_VAR_TOKENS`/`ALIAS_TOKENS`. I have a small fix that adds them to the Oracle parser's `ID_VAR_TOKENS` without touching `TABLE_ALIAS_TOKENS`, so `FROM t SAMPLE (10)` keeps working, and I'm happy to open a PR if that approach sounds right. I'd leave `FETCH` out. It's also non-reserved, but `SELECT 1 FETCH FIRST 1 ROWS ONLY` is valid in 23ai.

**Official Documentation**

- Oracle SQL Reserved Words: https://docs.oracle.com/en/database/oracle/oracle-database/19/sqlrf/Oracle-SQL-Reserved-Words.html
- `V$RESERVED_WORDS`: https://docs.oracle.com/en/database/oracle/oracle-database/19/refrn/V-RESERVED_WORDS.html

(I used an LLM to help investigate this; I reviewed and reproduced everything above.)
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
