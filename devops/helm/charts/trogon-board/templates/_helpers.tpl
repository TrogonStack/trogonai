{{- define "trogon-board.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "trogon-board.fullname" -}}
{{- if .Values.fullnameOverride -}}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- printf "%s-%s" .Release.Name (include "trogon-board.name" .) | trunc 63 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}

{{- define "trogon-board.selectorLabels" -}}
app.kubernetes.io/name: {{ include "trogon-board.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{- define "trogon-board.labels" -}}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimAll "-_." | quote }}
{{ include "trogon-board.selectorLabels" . }}
app.kubernetes.io/component: board
app.kubernetes.io/part-of: trogonai
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end -}}

{{- define "trogon-board.serviceAccountName" -}}
{{- if .Values.serviceAccount.create -}}
{{- default (include "trogon-board.fullname" .) .Values.serviceAccount.name -}}
{{- else -}}
{{- required "serviceAccount.name is required when serviceAccount.create is false" .Values.serviceAccount.name -}}
{{- end -}}
{{- end -}}

{{- define "trogon-board.image" -}}
{{- $image := .Values.serviceImage -}}
{{- $repository := required "serviceImage.repository is required" $image.repository -}}
{{- $tag := required "serviceImage.tag is required: use a commit or pull request head tag" $image.tag -}}
{{- $digest := required "serviceImage.digest is required: pin the image digest" $image.digest -}}
{{- if not (regexMatch "^(pr-[1-9][0-9]*-)?[0-9a-f]{40}$" $tag) -}}
{{- fail "serviceImage.tag must be a full lowercase commit SHA or pr-<number>-<sha>" -}}
{{- end -}}
{{- if not (regexMatch "^sha256:[0-9a-f]{64}$" $digest) -}}
{{- fail "serviceImage.digest must be sha256: followed by 64 lowercase hex digits" -}}
{{- end -}}
{{- printf "%s:%s@%s" $repository $tag $digest -}}
{{- end -}}
