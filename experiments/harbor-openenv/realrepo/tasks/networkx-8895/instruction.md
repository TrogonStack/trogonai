You are working in a checkout of networkx/networkx. Fix this GitHub issue in the library's source code.

<issue number="8891" title="GraphMatcher.isomorphsism_iter() can yield isomorphisms for non-isomorphic graphs">
<!-- If you have a general question about NetworkX, please use the discussions tab to create a new discussion -->

<!--- Provide a general summary of the issue in the Title above -->

### Current Behavior

The following code (using Networkx 3.6):

```
import networkx as nx
from networkx.algorithms import isomorphism

mg1 = nx.Graph()
mg1.add_node(1)
mg1.add_node(2)

mg2 = nx.Graph()
mg2.add_node(1)

gm = isomorphism.GraphMatcher(mg1,mg2)

print(gm.is_isomorphic())

for iso in gm.isomorphisms_iter():
    print(iso)

```
Produces the following output:
False
{1: 1}
{2: 1}

So GraphMatcher.is_isomorphic correctly reports that the two graphs are not isomorphic, but the generator yields two mappings, nonetheless. Of course, neither of these mappings are isomorphisms.  


<!--- Tell us what happens instead of the expected behavior -->

### Expected Behavior

The expected behaviour would be that the code above produces just:
False
as output, ie no isomorphisms should be yielded for non-isomorphic graphs.

<!--- Tell us what should happen -->

GraphMatcher.isomorphsism_iter() should only yield isomorphisms

### Steps to Reproduce

The code above produces this bug.

<!--- Provide a minimal example that reproduces the bug -->

### Environment

Python 3.11
Network 3.6
Linux

<!--- Please provide details about your local environment -->

Python version:
NetworkX version:

### Additional context

<!--- Add any other context about the problem here, screenshots, etc. -->
</issue>

Fix the library so it behaves as the issue expects. You may add or update tests. Run the relevant existing tests (pytest is installed) to check you broke nothing.
