{{- define "trogonai-gateway.fullname" -}}
{{- default (printf "%s-%s" .Release.Name .Chart.Name) .Values.fullnameOverride | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "trogonai-gateway.selectorLabels" -}}
app.kubernetes.io/name: {{ .Chart.Name }}
app.kubernetes.io/instance: {{ .Release.Name | quote }}
{{- end -}}

{{- define "trogonai-gateway.labels" -}}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimAll "-_." | quote }}
{{ include "trogonai-gateway.selectorLabels" . }}
app.kubernetes.io/component: gateway
app.kubernetes.io/part-of: trogonai
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end -}}

{{- define "trogonai-gateway.image" -}}
{{- $image := .Values.serviceImage -}}
{{- $repository := required "serviceImage.repository is required" $image.repository -}}
{{- $tag := required "serviceImage.tag is required" $image.tag -}}
{{- $digest := required "serviceImage.digest is required" $image.digest -}}
{{- if not (regexMatch "^(pr-[1-9][0-9]*-)?[0-9a-f]{40}$" $tag) -}}
{{- fail "serviceImage.tag must be a full lowercase commit SHA or pr-<number>-<sha>" -}}
{{- end -}}
{{- if not (regexMatch "^sha256:[0-9a-f]{64}$" $digest) -}}
{{- fail "serviceImage.digest must be sha256: followed by 64 lowercase hex digits" -}}
{{- end -}}
{{- printf "%s:%s@%s" $repository $tag $digest -}}
{{- end -}}
