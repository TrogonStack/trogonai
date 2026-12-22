{{- define "trogon-verification.selectorLabels" -}}
app.kubernetes.io/name: {{ .Chart.Name }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{- define "trogon-verification.container" -}}
image: {{ printf "%s:%s@%s" .serviceImage.repository .serviceImage.tag .serviceImage.digest | quote }}
imagePullPolicy: IfNotPresent
securityContext:
  allowPrivilegeEscalation: false
  readOnlyRootFilesystem: true
  capabilities:
    drop: ["ALL"]
{{- end -}}

{{- define "trogon-verification.nats" -}}
- name: NATS_URL
  value: {{ . | quote }}
- name: NATS_CREDS
  value: /etc/nats/credentials.creds
- name: NATS_CA
  value: /etc/nats/ca.crt
{{- end -}}

{{- define "trogon-verification.project" -}}
- --project
- {{ .project | quote }}
- --replicas
- "3"
- --incarnation
- {{ .incarnation | quote }}
{{- end -}}
