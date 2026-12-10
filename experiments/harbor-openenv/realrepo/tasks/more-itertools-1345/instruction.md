You are working in a checkout of more-itertools/more-itertools. Fix this GitHub issue in the library's source code.

<issue number="1344" title="numeric_range equality and hashing overflow for lengths above sys.maxsize">
### Problem

`numeric_range` equality and hashing raise `OverflowError` when the number of values exceeds `sys.maxsize`, although constructing the range and testing its truth value work. The built-in `range` supports both operations on the same arguments.

```python
from more_itertools import numeric_range

numeric_range(10**30) == numeric_range(10**30)
# OverflowError: cannot fit 'int' into an index-sized integer
hash(numeric_range(10**30))
# OverflowError: cannot fit 'int' into an index-sized integer

range(10**30) == range(10**30)  # True
hash(range(10**30))             # succeeds
```

Reproduced on current master (08dca28), CPython 3.13.9 on Windows. Both methods call `len()`, which imposes the platform index-size limit; `numeric_range._len` already holds the arbitrary-precision length. A small fix can use `_len` internally while preserving the expected `OverflowError` from an explicit `len(r)`.

I have a patch with regression tests for ascending/descending ranges, equivalent stops, unequal starts/steps/lengths, and dictionary-key lookup. I will link the PR here.

**AI assistance:** This was discovered through source review and reproduced/tested by OpenAI Codex, at my request to find and fix bugs in active open-source projects. It is not a claimed production incident or an independently human-reviewed finding.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
