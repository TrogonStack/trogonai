You are working in a checkout of more-itertools/more-itertools. Fix this GitHub issue in the library's source code.

<issue number="1396" title="running_mean(maxlen=1) loses values through cancellation and overflow">
## Bug reproduction
```python
from more_itertools import running_mean
print(list(running_mean([1e16, 1.0, 2.0], maxlen=1)))
```
Actual: [1e16, 0.0, 1.0]
Expected: [1e16, 1.0, 2.0]

## Proposed fix
After window-size validation, add:
```python
if maxlen == 1:
    return map(truediv, iterator, repeat(1))
```

## Validation
Python 3.13.5, Linux. Tested an isolated copy of version 11.1.0 matching the relevant master implementation at 5427503d0d3e9d2cfe839c90942d9d1fe3ebc0e0. Before fix: 7 failed, 9 passed. After fix: 16 passed. Full upstream suite not run.

AI disclosure: ChatGPT GPT-6.2 assisted with research, source analysis, implementation, testing and report preparation.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
