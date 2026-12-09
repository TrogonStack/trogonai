You are working in a checkout of tobymao/sqlglot. Fix this GitHub issue in the library's source code.

<issue number="9490" title="`Literal.number` silently truncates negative Decimals to 28 digits of precision">
Source Dialect: None (Directly constructing expression using Python)
Target Dialect: Likely all (Tested unspecified and "duckdb")
Issue still exists on latest main.

Constructing a `Literal` with `Literal.number` will truncate negative numbers to a maximum of 28 digits of precision.

Reproducer:
```python
from decimal import Decimal

from sqlglot.expressions import Literal


pos_decimal = Decimal("1.123456789012345678901234567890")
neg_decimal = Decimal("-1.123456789012345678901234567890")

for decimal in [pos_decimal, neg_decimal]:
    literal = Literal.number(decimal)
    print(f"{decimal} => {literal.sql(dialect="duckdb")}")
```
```
1.123456789012345678901234567890 => 1.123456789012345678901234567890
-1.123456789012345678901234567890 => -1.123456789012345678901234568
```

This is caused by how [`Literal.number` ](https://github.com/tobymao/sqlglot/blob/e9c80d46f17ec7d1c08085296a7d300831fa9b70/sqlglot/expressions/core.py#L1780-L1789) handles negative numbers. It first turns whatever gets passed to it into a string and constructs a `Literal` from that. Then it calls [`Literal.to_py()`](https://github.com/tobymao/sqlglot/blob/e9c80d46f17ec7d1c08085296a7d300831fa9b70/sqlglot/expressions/core.py#L1799-L1808) to turn it back into a number (`int` for integers, `Decimal` for non-integers). This makes sure that whatever type is passed in, you always end up with an `int` or `Decimal`. 
Then, if that `int` or `Decimal` is negative, `Literal.number` calls `abs()` on it and prepends the `Literal` with a `Neg` expression. `abs()` calls `Decimal.__abs__()`, which uses the default Decimal context which has a precision of 28 digits. This is below what many SQL implementations support. [DuckDB supports up to 38](https://duckdb.org/docs/2.0/sql/data_types/numeric#specifying-the-width-and-the-scale), [PostgreSQL even up to 1000](https://www.postgresql.org/docs/current/datatype-numeric.html#DATATYPE-NUMERIC-DECIMAL).

This issue could be fixed by checking if the returned value is an `int` or a `Decimal` and calling `Decimal.copy_abs()` instead of `abs(Decimal)`. [`copy_abs` is unaffected by the contex](https://docs.python.org/3/library/decimal.html#decimal.Decimal.copy_abs). Alternatively a [`localcontext`](https://docs.python.org/3/library/decimal.html#decimal.localcontext) with higher precision could be used, but I'm not sure how to best determine the correct prescision (string length?)
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
