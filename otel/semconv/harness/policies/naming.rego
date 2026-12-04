package before_resolution

import rego.v1

# The harness defines names under `trogonai.` only. A name from the upstream
# conventions may appear solely in a group whose id starts `upstream.`, which
# mirrors the upstream definition rather than inventing one.

own_root := "trogonai."

upstream_group(group) if startswith(group.id, "upstream.")

deny contains finding("attribute_outside_own_namespace", message) if {
	group := input.groups[_]
	not upstream_group(group)
	attribute := group.attributes[_]
	attribute.id
	not startswith(attribute.id, own_root)
	message := sprintf("attribute '%s' in group '%s' must start with '%s' or live in an upstream group", [attribute.id, group.id, own_root])
}

deny contains finding("metric_outside_own_namespace", message) if {
	group := input.groups[_]
	group.type == "metric"
	not upstream_group(group)
	not startswith(group.metric_name, own_root)
	message := sprintf("metric '%s' must start with '%s' or live in an upstream group", [group.metric_name, own_root])
}

deny contains finding("upstream_group_defines_own_name", message) if {
	group := input.groups[_]
	upstream_group(group)
	attribute := group.attributes[_]
	attribute.id
	startswith(attribute.id, own_root)
	message := sprintf("attribute '%s' is the harness's own and belongs outside upstream group '%s'", [attribute.id, group.id])
}

finding(id, message) := {
	"id": id,
	"context": {},
	"message": message,
	"level": "violation",
}
