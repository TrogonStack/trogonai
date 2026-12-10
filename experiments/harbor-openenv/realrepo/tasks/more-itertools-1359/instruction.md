You are working in a checkout of more-itertools/more-itertools. Fix this GitHub issue in the library's source code.

<issue number="1358" title="random_product consumes ignored inputs when repeat is zero">
On master at ceafee8ce96f4bc1eb74c528bc247c91d648a0bb, random_product materializes inputs before applying repeat. A zero repeat exhausts a one-shot iterator even though the result is always (). Negative repeat silently returns ().

```python
from more_itertools import random_product
source = iter([1, 2, 3])
random_product(source, repeat=0)  # ()
list(source)  # []; expected [1, 2, 3]
random_product([1], repeat=-1)  # (); expected ValueError
```

The docstring describes selection from itertools.product(*args, repeat=repeat), which skips inputs for zero repeat and rejects negatives. Invalid repeat types also consume inputs before raising TypeError.

A minimal patch validates repeat with the integer index protocol before constructing pools and returns early for zero. Four regression subtests fail on the original implementation; the patched suite passes all 939 tests on Python 3.12/Linux. This concerns random_product, separate from #1259/#1340 for other helpers.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
