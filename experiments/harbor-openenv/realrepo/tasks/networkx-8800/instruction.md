You are working in a checkout of networkx/networkx. Fix this GitHub issue in the library's source code.

<issue number="8738" title="ISMAGS shows wrong behaviour with edge and node match functions">
<!-- If you have a general question about NetworkX, please use the discussions tab to create a new discussion -->

<!--- Provide a general summary of the issue in the Title above -->
After Dan's downright heroic and deeply impressive reimplementation of my ismags implementation I was looking to migrate my existing downstream code. As part of that I figured I'd run it through my testset.

### Current Behavior
```py
import networkx as nx

graph = nx.Graph()
graph.add_edges_from([(0, 1)])
subgraph = nx.Graph()
subgraph.add_node(0)

ismags = nx.algorithms.isomorphism.ISMAGS(graph, subgraph, edge_match=(lambda e1, e2: True))
print(list(ismags.find_isomorphisms()))   # -> []

ismags = nx.algorithms.isomorphism.ISMAGS(graph, subgraph, edge_match=None)
print(list(ismags.find_isomorphisms()))   # -> [{0: 0}, {1: 0}]
```
I.e. an edge matching function that states that all edges are equal behaves different from edge_match=None, which should also mean all edges are equal. Note that if subgraph *does* have an edge, both cases behave equal.

### Environment

<!--- Please provide details about your local environment -->

Python version: 3.13.5
NetworkX version: 3.6.1
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
