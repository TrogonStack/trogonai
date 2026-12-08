You are working in a checkout of networkx/networkx. Fix this GitHub issue in the library's source code.

<issue number="8970" title="double_edge_swap and connected_double_edge_swap can change degrees when two self-loops are selected">
### Current Behavior

On an ordinary undirected `Graph` containing self-loops, both `double_edge_swap` and `connected_double_edge_swap` can accept a proposal that changes the degree sequence.

A minimal connected example is:

```python
import networkx as nx

G = nx.Graph()
G.add_nodes_from(range(4))
G.add_edges_from([(0, 1), (1, 2), (2, 3), (0, 0), (3, 3)])

print(dict(G.degree()), G.number_of_edges())
nx.double_edge_swap(G, nswap=1, seed=7)
print(dict(G.degree()), G.number_of_edges())
```

With NetworkX 3.6.1 this prints:

```text
{0: 3, 1: 2, 2: 2, 3: 3} 5
{0: 2, 1: 2, 2: 2, 3: 2} 4
```

`connected_double_edge_swap` has the same local failure. With the original graph above:

```python
G = nx.Graph()
G.add_nodes_from(range(4))
G.add_edges_from([(0, 1), (1, 2), (2, 3), (0, 0), (3, 3)])

swaps = nx.connected_double_edge_swap(G, nswap=1, seed=23)
print(swaps)
print(dict(G.degree()), G.number_of_edges())
```

it reports one successful swap while changing the degrees to `{0: 2, 1: 2, 2: 2, 3: 2}` and the edge count to 4. The same reproduction occurs with `_window_threshold=0`, so both connected-swap branches are affected.

### Expected Behavior

An accepted double-edge swap should preserve node degrees. On an ordinary `Graph`, a proposal that would collapse two intended replacement edges into one should be rejected.

### Steps to Reproduce

The examples above are complete reproductions.

### Environment

Python version: 3.13.5  
NetworkX version: 3.6.1

The relevant acceptance/update pattern is also still present on `main` at commit `0db8227000872d7a9f6ce84c54ba1e5e99429122` (2026-09-03).

### Additional context

The failure occurs when the selected edges are two distinct self-loops `(u, u)` and `(x, x)`.

The algorithm proposes `(u, x)` and `(u, x)`. An ordinary `Graph` permits self-loops but not parallel edges, so the two `add_edge` calls store only one replacement edge. The implementation then removes both loops. Each loop vertex loses one degree and the graph loses one edge.

Under the current selection and existing-edge guards, this is the only accepted ordinary-`Graph` case in which the two proposed undirected edges coincide. The other endpoint matching corresponds to selecting the same old undirected edge in reverse orientation, which is rejected by the existing-edge check.

`MultiGraph` does not have this failure: the two proposed `(u, x)` edges are stored as parallel edges, so the degree sequence and edge count are preserved.

A minimal fix is therefore to reject the double-self-loop collision only for non-multigraphs at each of the three undirected swap acceptance sites, e.g. by adding:

```python
(G.is_multigraph() or u != v or x != y)
```

to the existing acceptance condition.

Independent checks performed before drafting this issue:

- stock 3.6.1 reproduces the degree loss in `double_edge_swap`;
- stock 3.6.1 reproduces it in both branches of `connected_double_edge_swap`;
- the proposed guard makes the existing 27 `test_swap.py` tests pass;
- adding six targeted Graph/MultiGraph regression/control cases gives 33/33 passing under the proposed guard;
- exhaustive local-proposal enumeration over every 4-vertex and 5-vertex ordinary `Graph` with self-loops found no non-double-loop degree-changing accepted proposal;
- after applying the proposed guard, no degree-changing accepted proposal remained in those exhaustive searches.

I found prior work showing that two-self-loop rewires are invalid in the graph class that allows loops but not multiedges, but I did not find an existing NetworkX issue or PR describing this specific accepted-update failure. This is not a novelty claim.
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
