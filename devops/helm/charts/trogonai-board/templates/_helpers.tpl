{{- define "trogonai-board.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "trogonai-board.fullname" -}}
{{- if .Values.fullnameOverride -}}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- printf "%s-%s" .Release.Name (include "trogonai-board.name" .) | trunc 63 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}

{{- define "trogonai-board.selectorLabels" -}}
app.kubernetes.io/name: {{ include "trogonai-board.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{- define "trogonai-board.audience" -}}
{{- default (ternary "public" "private" .Values.ingress.enabled) .Values.service.audience -}}
{{- end -}}

{{- define "trogonai-board.labels" -}}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimAll "-_." | quote }}
{{ include "trogonai-board.selectorLabels" . }}
app.kubernetes.io/component: board
app.kubernetes.io/part-of: trogonai
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end -}}

{{- define "trogonai-board.serviceAccountName" -}}
{{- if .Values.serviceAccount.create -}}
{{- default (include "trogonai-board.fullname" .) .Values.serviceAccount.name -}}
{{- else -}}
{{- required "serviceAccount.name is required when serviceAccount.create is false" .Values.serviceAccount.name -}}
{{- end -}}
{{- end -}}

{{- define "trogonai-board.image" -}}
{{- $image := .Values.serviceImage -}}
{{- $repository := required "serviceImage.repository is required" $image.repository -}}
{{- $tag := required "serviceImage.tag is required: use a commit or pull request head tag" $image.tag -}}
{{- $digest := required "serviceImage.digest is required: pin the image digest" $image.digest -}}
{{- if not (regexMatch "^(pr-([1-9][0-9]*-)?)?[0-9a-f]{40}$" $tag) -}}
{{- fail "serviceImage.tag must be a full lowercase commit SHA, pr-<number>-<sha>, or a historical pr-<sha> tag" -}}
{{- end -}}
{{- if not (regexMatch "^sha256:[0-9a-f]{64}$" $digest) -}}
{{- fail "serviceImage.digest must be sha256: followed by 64 lowercase hex digits" -}}
{{- end -}}
{{- printf "%s:%s@%s" $repository $tag $digest -}}
{{- end -}}

{{- define "trogonai-board.natsIdentity" -}}
{{- $credentials := .Values.board.nats.credentialsSecret.name -}}
{{- $tls := .Values.natsTLS.existingSecret -}}
{{- if and $credentials $tls -}}
{{- fail "set exactly one NATS identity: board.nats.credentialsSecret.name or natsTLS.existingSecret, not both" -}}
{{- else if $credentials -}}
credentials
{{- else if $tls -}}
{{- if not (regexMatch "^/" (required "natsTLS.mountPath is required with natsTLS.existingSecret" .Values.natsTLS.mountPath)) -}}
{{- fail "natsTLS.mountPath must be an absolute path" -}}
{{- end -}}
client-certificate
{{- else -}}
{{- fail "set exactly one NATS identity: board.nats.credentialsSecret.name or natsTLS.existingSecret" -}}
{{- end -}}
{{- end -}}

{{- define "trogonai-board.signIn" -}}
{{- $signIn := .Values.board.signIn | default dict -}}
{{- $secret := $signIn.clientSecret | default dict -}}
{{- if eq $signIn.mode "trusted-proxy" -}}
{{- $_ := required "trusted-proxy requires board.signIn.publicUrl" $signIn.publicUrl -}}
{{- if hasSuffix "/" $signIn.publicUrl -}}
{{- fail "trusted-proxy requires a public origin without a trailing slash" -}}
{{- end -}}
{{- if or $signIn.clientId $secret.existingSecret $signIn.tokenAuthMethod (ne (int $signIn.sessionLifetimeSeconds) 28800) -}}
{{- fail "trusted-proxy cannot use direct OIDC client settings" -}}
{{- end -}}
trusted-proxy
{{- else -}}
{{- $set := list -}}
{{- $missing := list -}}
{{- range $name, $value := dict "board.signIn.publicUrl" $signIn.publicUrl "board.signIn.clientId" $signIn.clientId "board.signIn.clientSecret.existingSecret" $secret.existingSecret -}}
{{- if $value -}}
{{- $set = append $set $name -}}
{{- else -}}
{{- $missing = append $missing $name -}}
{{- end -}}
{{- end -}}
{{- if and (not $set) (not $signIn.mode) -}}
disabled
{{- else if $missing -}}
{{- fail (printf "browser sign-in needs board.signIn.publicUrl, clientId and clientSecret.existingSecret together; missing %s" (join ", " $missing)) -}}
{{- else -}}
{{- $_ := required "board.signIn.clientSecret.key is required" $secret.key -}}
enabled
{{- end -}}
{{- end -}}
{{- end -}}
