You are working in a checkout of more-itertools/more-itertools. Fix this GitHub issue in the library's source code.

<issue number="1308" title="bucket ignores a supplied validator when the callable is falsey">
`bucket` replaces a supplied validator with its default when the callable has a false truth value. An empty callable set is one example:

```python
from more_itertools import bucket

class AllowedKeys(set):
    def __call__(self, key):
        return key in self

allowed = AllowedKeys()
source = iter([1, 2, 3])
buckets = bucket(source, key=lambda x: x, validator=allowed)
print(list(buckets[1]))  # [1]; expected []
```

The validator rejects every key, so selecting a bucket should return an empty iterator without consuming `source`. Instead, `validator or (lambda x: True)` discards it. Membership checks and iteration over bucket keys also accept keys the validator rejects. On an infinite input, a lookup for an absent, rejected key can keep scanning rather than return immediately.

I reproduced this on current main (11.1.0). Changing the default selection to `(lambda x: True) if validator is None else validator` preserves the supplied callable. My regression checks rejected selection, membership, source consumption, and key iteration; the full unittest suite passes with that change.

I can send the small fix and regression test if this behavior is unintended.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
