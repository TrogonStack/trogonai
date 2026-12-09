You are working in a checkout of more-itertools/more-itertools. Fix this GitHub issue in the library's source code.

<issue number="1304" title="ichunked(..., 0) raises islice's ValueError on a nonempty iterable">
`ichunked` is documented as being like `chunked`, but with lazy chunks. `chunked` treats `n=0` as "yield nothing". `ichunked` only does that when the source is already empty; with any remaining items it calls `islice(iterator, n - 1)` and blows up.

I hit this switching a streaming pipeline from `chunked` to `ichunked` so batches would not be materialized as lists. Chunk size comes from the same config in both paths; `0` means "this stage is disabled, emit nothing."

```python
from more_itertools import chunked, ichunked

rows = ["a", "b", "c"]  # e.g. leftover rows from a DB cursor
chunk_size = 0          # config: skip this sink

print(list(chunked(rows, chunk_size)))
# []

print([list(c) for c in ichunked(rows, chunk_size)])
# ValueError: Stop argument for islice() must be None or an integer: 0 <= x <= sys.maxsize.
```

`IchunkedTests.test_zero` only uses `iterable = []`, which never enters the `for first in iterator` loop, so the `islice(..., n - 1)` path is untested.

Negative `n` has the same leak: `chunked` raises `ValueError: n must be at least 0`, `ichunked` raises islice's "Indices for islice() must be None or an integer...".

Happy to send a PR.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
