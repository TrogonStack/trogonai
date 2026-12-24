You are working in a checkout of more-itertools/more-itertools. Fix this GitHub issue in the library's source code.

<issue number="1293" title="Repeated zero-cache seekable.peek() retains nested chain iterators">
On current master (`b5e3886`), the fix for #1268 preserves values but each `seekable(..., maxlen=0).peek()` prepends a new `chain` around the previous source. Repeated peeking without advancing retains an iterator chain proportional to the number of calls, despite having no history cache.

```python
import tracemalloc
from more_itertools import seekable

s = seekable(range(3), maxlen=0)
tracemalloc.start()
s.peek()
baseline = tracemalloc.get_traced_memory()[0]
for _ in range(10000):
    assert s.peek() == 0
print(tracemalloc.get_traced_memory()[0] - baseline)
print(list(s.elements()), list(s))
```

On CPython 3.12.13/macOS this retains 2,427,672 additional bytes; output remains `[] [0, 1, 2]`. A single lookahead slot should be sufficient regardless of the number of repeated `peek()`/`bool()` calls. I am checking a fix that reuses the existing `peekable` helper only in the zero-history case, with unchanged bounded/unbounded history behavior.

Investigation performed with AI assistance.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
