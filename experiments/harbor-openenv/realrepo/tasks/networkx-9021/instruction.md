You are working in a checkout of networkx/networkx. Fix this GitHub issue in the library's source code.

<issue number="9003" title="kosaraju_strongly_connected_components with source yields sets that are not SCCs">
### Current Behavior

With `source`, `nx.kosaraju_strongly_connected_components(G, source=s)` merges nodes that are reachable from `s` into the set of `s`. For `DiGraph([(1, 0), (0, 2)])`, whose components are `{0}`, `{1}` and `{2}`, it yields only `{0, 2}`. For `DiGraph([(0, 1), (1, 0), (0, 2), (3, 0)])` it yields only `{0, 1, 2}`; the components are `{0, 1}`, `{2}` and `{3}`.

### Expected Behavior

Every yielded set should be a strongly connected component of `G`, as it is without `source`. `{0, 2}` is not one: there is no path from 2 to 0.

### Steps to Reproduce

```python
import networkx as nx

G = nx.DiGraph([(1, 0), (0, 2)])
print(list(nx.strongly_connected_components(G)))
print(list(nx.kosaraju_strongly_connected_components(G)))
print(list(nx.kosaraju_strongly_connected_components(G, source=0)))
```

Output:

```
[{2}, {0}, {1}]
[{2}, {0}, {1}]
[{0, 2}]
```

### Environment

Python version: 3.12.16 NetworkX version: 3.7 (also 3.6.1 and `main` at e59d71890e)

### Additional context

With `source`, the first pass (a DFS of `G.reverse()` from `source`) collects only the nodes that can reach `source`. The second pass then follows every out-edge in `G` from each of them, and adds any node not yet seen, including nodes that were never in the first pass ([strongly_connected.py#L200-L217](https://github.com/networkx/networkx/blob/e59d71890e745effb3724dc4b5620b23f92e0ee3/networkx/algorithms/components/strongly_connected.py#L200-L217)). Here node 2 is downstream of 0, so it lands in 0's set. The early stop `len(seen) < n` then counts such nodes against `n` and can end the loop before the remaining first-pass nodes are used, which is why `{3}` is never yielded in the second example.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
