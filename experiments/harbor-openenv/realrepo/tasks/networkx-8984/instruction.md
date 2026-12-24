You are working in a checkout of networkx/networkx. Fix this GitHub issue in the library's source code.

<issue number="8982" title="`bipartite_layout()` returns nondeterministic positions">
<!-- If you have a general question about NetworkX, please use the discussions tab to create a new discussion -->

<!--- Provide a general summary of the issue in the Title above -->

### Current Behavior

Every time I call `bipartite_layout()` (after kernel restarts), it orders nodes randomly because of the [conversion to `set`](https://github.com/networkx/networkx/blob/8ff5a974cd03813a676c7fa5fdf4e9b6ee710a7f/networkx/drawing/layout.py#L426), which is unordered.

### Expected Behavior

I would prefer a deterministic layout.

### Steps to Reproduce

Given a `graph` with string node names, the statement
```
pos = nx.bipartite_layout(graph, variables)
```
will set `pos` to a different `dict` every time the kernel is restarted.

### Environment

<!--- Please provide details about your local environment -->

Python version: 3.13.15
NetworkX version: 3.7
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
