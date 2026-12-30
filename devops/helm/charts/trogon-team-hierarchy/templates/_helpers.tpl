{{- define "trogon-team-hierarchy.selectorLabels" -}}
app.kubernetes.io/name: {{ .Chart.Name }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{- define "trogon-team-hierarchy.labels" -}}
{{- include "trogon-team-hierarchy.selectorLabels" . }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
app.kubernetes.io/part-of: trogonai
{{- end -}}

{{- define "trogon-team-hierarchy.image" -}}
{{ printf "%s:%s@%s" .Values.serviceImage.repository .Values.serviceImage.tag .Values.serviceImage.digest }}
{{- end -}}

{{- define "trogon-team-hierarchy.containerSecurityContext" -}}
allowPrivilegeEscalation: false
readOnlyRootFilesystem: true
capabilities:
  drop: ["ALL"]
{{- end -}}

{{- define "trogon-team-hierarchy.podSecurityContext" -}}
runAsNonRoot: true
runAsUser: 65532
runAsGroup: 65532
fsGroup: 65532
seccompProfile:
  type: RuntimeDefault
{{- end -}}

{{- define "trogon-team-hierarchy.validate" -}}
{{- $project := .Values.projectLifecycleFeed -}}
{{- $placement := .Values.agentPlacement -}}
{{- if eq $project.operatorNatsSecret $placement.operatorNatsSecret -}}
{{- fail "projectLifecycleFeed.operatorNatsSecret and agentPlacement.operatorNatsSecret must name distinct existing Secrets" -}}
{{- end -}}
{{- $buckets := list "RESOURCE_HIERARCHY" $project.snapshotsBucket $project.checkpointsBucket $placement.snapshotsBucket $placement.checkpointsBucket -}}
{{- if ne (len (uniq $buckets)) (len $buckets) -}}
{{- fail "snapshot, checkpoint and hierarchy KV buckets must all be distinct" -}}
{{- end -}}
{{- if eq $project.eventsStream $placement.eventsStream -}}
{{- fail "Project and placement feeds require distinct events streams" -}}
{{- end -}}
{{- $projectScope := printf "%s." $project.subjectPrefix -}}
{{- $placementScope := printf "%s." $placement.subjectPrefix -}}
{{- if or (hasPrefix $projectScope $placementScope) (hasPrefix $placementScope $projectScope) -}}
{{- fail "Project and placement subject prefixes must not overlap" -}}
{{- end -}}
{{- end -}}
