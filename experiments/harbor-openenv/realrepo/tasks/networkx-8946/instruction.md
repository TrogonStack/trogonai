You are working in a checkout of networkx/networkx. Fix this GitHub issue in the library's source code.

<issue number="8945" title="BUG: weisfeiler_lehman_graph_hash drops directed edge-label prefixes causing hash collisions">
When hashing a directed graph using `weisfeiler_lehman_graph_hash` with an `edge_attr` supplied, the function silently drops the `s_` (successor) and `p_` (predecessor) prefixes on the edge labels

as a result, mathematically distinct directed graphs (such as an inward-pointing star and an outward-pointing star) incorrectly generate the exact same hash.

### Reproducer
```python
import networkx as nx

a = nx.DiGraph([(0, 1), (0, 2)]) # Outward star
b = nx.DiGraph([(1, 0), (2, 0)]) # Inward star

for graph in [a, b]:
    nx.set_edge_attributes(graph, "e", "label")

hash_a = nx.weisfeiler_lehman_graph_hash(a, edge_attr="label")
hash_b = nx.weisfeiler_lehman_graph_hash(b, edge_attr="label")

print("Hashes equal:", hash_a == hash_b)
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
