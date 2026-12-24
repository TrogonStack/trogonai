You are working in a checkout of more-itertools/more-itertools. Fix this GitHub issue in the library's source code.

<issue number="1257" title="combination_with_replacement_index mistakes None values for exhaustion">
`combination_with_replacement_index` can return the wrong index when the requested element contains `None`. It also accepts some combinations containing `None` that are absent from the iterable.

Reproduction on current master:

```python
from itertools import combinations_with_replacement
from more_itertools import combination_with_replacement_index

pool = [1, None, 2]
print(list(combinations_with_replacement(pool, 1)).index((None,)))  # 1
print(combination_with_replacement_index((None,), pool))          # 2

print(combination_with_replacement_index((None,), [1, 2]))         # 1
# Expected: ValueError, because (None,) is not a combination of [1, 2].
```

The outer scan treats `y is None` as exhaustion even when `None` is an actual, not-yet-matched element. Checking whether all element positions have been matched avoids confusing data with the exhaustion marker. A focused fix and regression tests are ready in a follow-up PR.

Reproduced on Windows with Python 3.12.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
