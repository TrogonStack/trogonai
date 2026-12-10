You are working in a checkout of more-itertools/more-itertools. Fix this GitHub issue in the library's source code.

<issue number="1374" title="Slicing seekable.elements() raises TypeError with a bounded cache">
`seekable.elements()` returns a `SequenceView`, which documents slice access. Adding a cache limit breaks that access even for items still in the cache.

```python
from more_itertools import seekable

it = seekable(range(4), maxlen=3)
list(it)
history = it.elements()
print(list(history))  # [1, 2, 3]
print(history[1:])    # TypeError: sequence index must be integer, not 'slice'
```

I expected the last line to return `[2, 3]`. The bounded cache uses a deque, and the view forwards the slice directly to it. Reproduced on master with Python 3.14.7.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
