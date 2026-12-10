You are working in a checkout of tobymao/sqlglot. Fix this GitHub issue in the library's source code.

<issue number="8080" title="SQLite: `a REGEXP 'x'` is rewritten to `REGEXP_LIKE(a, 'x')`, which SQLite does not have — even on a sqlite→sqlite round-trip">
**Affects:** reproduces on `main` at `9e98d2ca` (2026-08-07) and on the 30.14.0 release. Engine behaviour verified on SQLite 3.53.x (CPython bundled build and sqlean 3.53.4).

**Read/write dialects:** `read="sqlite"` → `dialect="sqlite"`.

## Fully reproducible code example

```python
import sqlglot
print(sqlglot.parse_one("SELECT a REGEXP 'x' FROM t", read="sqlite").sql(dialect="sqlite"))
# SELECT REGEXP_LIKE(a, 'x') FROM t
```

```
sqlite> SELECT 'a' REGEXP 'a';        -- valid syntax; runs whenever a regexp() UDF is registered
sqlite> SELECT REGEXP_LIKE('a','a');  -- no such function: REGEXP_LIKE (SQLite core does not define or document it)
```

No `unsupported()` call is made, so `ErrorLevel.RAISE` does not catch it.

**Documentation:**
- SQLite [`REGEXP` operator](https://www.sqlite.org/lang_expr.html#regexp) — "The REGEXP operator is a special syntax for the regexp() user function"; the operator spelling is the canonical one, and works as soon as an application registers `regexp()` (as sqlean's `regexp` extension and many drivers do)

## Where it happens

`exp.RegexpLike` has no SQLite handling, so the base function fallback renders `REGEXP_LIKE(...)`. The caller's operator spelling — the only spelling SQLite documents — is destroyed on a same-dialect round-trip, replaced by a function SQLite core does not define.

Requested fix: render `exp.RegexpLike` as the `REGEXP` binary operator for SQLite. A PR accompanies this issue.

---

*Investigated with LLM assistance; every engine result above was run against live SQLite.*
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
