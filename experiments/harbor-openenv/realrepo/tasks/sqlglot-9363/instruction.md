You are working in a checkout of tobymao/sqlglot. Fix this GitHub issue in the library's source code.

<issue number="9349" title="simplify drops comparison strictness when merging equal bounds">
**Read / Write dialect**
Default dialect (verified on `main`, `240a0f1`).

**Fully reproducible code snippet**

```python
from sqlglot import parse_one
from sqlglot.optimizer.simplify import simplify

for sql in (
    "5 >= x AND x < 5",
    "5 >= x OR x < 5",
    "5 <= x AND x > 5",
    "5 <= x OR x > 5",
    "NOT x > 5 AND x < 5",
    "NOT x < 5 OR x > 5",
):
    print(f"{sql:22} -> {simplify(parse_one(sql)).sql()}")
```

**Actual output**

```text
5 >= x AND x < 5       -> x <= 5
5 >= x OR x < 5        -> x < 5
5 <= x AND x > 5       -> x >= 5
5 <= x OR x > 5        -> x > 5
NOT x > 5 AND x < 5    -> x <= 5
NOT x < 5 OR x > 5     -> x > 5
```

**Expected output**

```text
5 >= x AND x < 5       -> x < 5
5 >= x OR x < 5        -> x <= 5
5 <= x AND x > 5       -> x > 5
5 <= x OR x > 5        -> x >= 5
NOT x > 5 AND x < 5    -> x < 5
NOT x < 5 OR x > 5     -> x >= 5
```

**Cause**

In `sqlglot/optimizer/simplify.py` (`Simplifier._simplify_comparison`), merging two same-direction comparisons (`LT_LTE` or `GT_GTE`) compares only `av` and `bv` (`av > bv if or_ else av <= bv`) without checking strictness when `l == r`. Canonical order (`x <= 5 AND x < 5`) only worked because `uniq_sort` sorted `<` before `<=`; flipped (`5 >= x`) or negated (`NOT x > 5`) comparisons leave the inclusive operand in `left`, so `AND` keeps the inclusive bound and `OR` keeps the strict one. Also affects floats and `DATE` literals, and reproduces through `optimize()`.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
