{{- define "trogon-sandbox-docker-sandboxes-worker.fullname" -}}
{{- printf "%s-sandbox-docker-sandboxes-worker" (.Release.Name | trunc 31 | trimSuffix "-") }}
{{- end }}

{{- define "trogon-sandbox-docker-sandboxes-worker.selectorLabels" -}}
app.kubernetes.io/name: sandbox-docker-sandboxes-worker
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{- define "trogon-sandbox-docker-sandboxes-worker.labels" -}}
helm.sh/chart: {{ .Chart.Name }}-{{ .Chart.Version }}
{{ .Values.global.stackLabel }}: {{ .Values.global.stackLabelValue | quote }}
{{ .Values.global.componentLabel }}: worker-docker-sandboxes
app.kubernetes.io/part-of: sandbox-stack
{{ include "trogon-sandbox-docker-sandboxes-worker.selectorLabels" . }}
{{- end }}
