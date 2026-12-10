You are working in a checkout of more-itertools/more-itertools. Fix this GitHub issue in the library's source code.

<issue number="1275" title="numeric_range reverse iteration changes float values and overflows at datetime limits">
`reversed(numeric_range(...))` can change the values and length of a floating-point range. It also raises `OverflowError` for valid ranges that start at a datetime limit.

Reproduced on Python 3.13.13 / Windows with master at `9ed3dbb0ae527230cd156d91d0af305478558fba`:

```python
from more_itertools import numeric_range

values = numeric_range(0.0, 1.0, 0.1)
forward = list(values)
backward = list(reversed(values))

print(len(forward), len(backward))
# 10 11

print(backward[-1])
# -0.09999999999999998

assert backward == forward[::-1]  # fails
```

Reverse iteration should produce exactly the original ten values in reverse order. The additional negative value lies outside the range, and several of the other values differ from those produced by forward iteration.

A related endpoint problem appears with datetimes:

```python
from datetime import datetime, timedelta
from more_itertools import numeric_range

values = numeric_range(
    datetime.min,
    datetime.min + timedelta(days=2),
    timedelta(days=1),
)
print(list(values))
# [datetime.datetime(1, 1, 1, 0, 0), datetime.datetime(1, 1, 2, 0, 0)]

print(list(reversed(values)))
# OverflowError: date value out of range
```

The expected reverse sequence contains January 2 followed by January 1. Descending ranges starting at `datetime.max` have the corresponding overflow.

`__reversed__` currently constructs a new range using the final value as its start and `self._start - self._step` as its stop. That arithmetic can change floating-point values and move the stop beyond datetime's representable limits. Reading the original range's indexes in descending order appears to address both cases while preserving lazy iteration.

This report was prepared and reproduced with OpenAI Codex at the account owner's request.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
