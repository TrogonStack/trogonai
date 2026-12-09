You are working in a checkout of tobymao/sqlglot. Fix this GitHub issue in the library's source code.

<issue number="9329" title="Python operators drop needed parentheses when one operand is the same operator">
Expressions built with Python operators can render to SQL with a different meaning. `Expression._binop` wraps the operands in `Paren` only when neither of them is an instance of the operator class. As soon as one side is, the other side is not wrapped either.

Minimal example :

```python
from sqlglot import exp

a, b, c, d = (exp.column(name) for name in "abcd")

print(((a + b) * c).sql())  # (a + b) * c
print(((a + b) * (c * d)).sql())  # a + b * c * d, expected (a + b) * (c * d)
print((a - (b - c)).sql())  # a - b - c, expected a - (b - c)
print((a / (b / c)).sql())  # a / b / c, expected a / (b / c)
```

The tree is right, but an engine that reads the generated SQL computes something else: `a + (b * c * d)` instead of `(a + b) * (c * d)`. Nothing fails, so the wrong result goes unnoticed.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
