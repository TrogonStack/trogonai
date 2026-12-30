{{- define "trogon-team-peer.selectorLabels" -}}
app.kubernetes.io/name: {{ .Chart.Name }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{- define "trogon-team-peer.labels" -}}
{{- include "trogon-team-peer.selectorLabels" . }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
app.kubernetes.io/part-of: trogonai
app.kubernetes.io/component: team-peer
{{- end -}}

{{- define "trogon-team-peer.image" -}}
{{ printf "%s:%s@%s" .Values.serviceImage.repository .Values.serviceImage.tag .Values.serviceImage.digest }}
{{- end -}}

{{- define "trogon-team-peer.containerSecurityContext" -}}
allowPrivilegeEscalation: false
readOnlyRootFilesystem: true
capabilities:
  drop: ["ALL"]
{{- end -}}

{{- define "trogon-team-peer.podSecurityContext" -}}
runAsNonRoot: true
runAsUser: 65532
runAsGroup: 65532
fsGroup: 65532
seccompProfile:
  type: RuntimeDefault
{{- end -}}

{{- define "trogon-team-peer.validate" -}}
{{- if gt (len (printf "_INBOX.%s.%s.%s" .Values.tenant .Values.caller .Values.connection)) 128 -}}
{{- fail "the worker inbox prefix exceeds 128 bytes" -}}
{{- end -}}
{{- if gt (len (printf "_INBOX.%s.acp:responder.%s" .Values.tenant .Values.mode.acpPrefix)) 128 -}}
{{- fail "the responder inbox prefix exceeds 128 bytes" -}}
{{- end -}}
{{- range $server := splitList "," .Values.natsUrl -}}
{{- if gt (int (last (splitList ":" $server))) 65535 -}}
{{- fail "NATS port exceeds 65535" -}}
{{- end -}}
{{- end -}}
{{- /* JSON Schema maxLength counts characters. The CLI bounds UTF-8 bytes. */ -}}
{{- range $key, $value := merge (pick .Values "installation" "collaboration") .Values.mode -}}
{{- if and (kindIs "string" $value) (gt (len $value) 128) -}}
{{- fail (printf "%s exceeds 128 bytes" $key) -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{- define "trogon-team-peer.natsEnv" -}}
- name: NATS_URL
  value: {{ .Values.natsUrl | quote }}
- name: NATS_CREDS
  value: /etc/nats/credentials.creds
{{- if .Values.ca }}
- name: NATS_CA
  value: /etc/nats/ca.crt
{{- end }}
{{- end -}}

{{- define "trogon-team-peer.identityArgs" -}}
- --tenant
- {{ .Values.tenant | quote }}
- --caller
- {{ .Values.caller | quote }}
- --connection
- {{ .Values.connection | quote }}
- --installation
- {{ .Values.installation | quote }}
- --session
- {{ .Values.session | quote }}
- --collaboration
- {{ .Values.collaboration | quote }}
{{- end -}}

{{- define "trogon-team-peer.modeArgs" -}}
{{- $mode := .Values.mode -}}
{{- if eq $mode.kind "run" }}
- run
- --acp-prefix
- {{ $mode.acpPrefix | quote }}
- --max-turns
- {{ $mode.maxTurns | int64 | quote }}
{{- if and (hasKey $mode "reviewProject") (hasKey $mode "reviewTeam") }}
- --review-project
- {{ $mode.reviewProject | quote }}
- --review-team
- {{ $mode.reviewTeam | quote }}
{{- if $mode.reviewOnDemand }}
- --review-on-demand
{{- end }}
{{- end }}
{{- else if eq $mode.kind "run-role" }}
- run-role
- --acp-prefix
- {{ $mode.acpPrefix | quote }}
- --project
- {{ $mode.project | quote }}
- --team
- {{ $mode.team | quote }}
- --role
- {{ $mode.role | quote }}
- --max-budget
- {{ $mode.maxBudget | int64 | quote }}
- --wait-seconds
- {{ $mode.waitSeconds | quote }}
{{- end }}
{{- end -}}
