{{- define "trogonai-console.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "trogonai-console.fullname" -}}
{{- if .Values.fullnameOverride -}}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- printf "%s-%s" .Release.Name (include "trogonai-console.name" .) | trunc 63 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}

{{- define "trogonai-console.selectorLabels" -}}
app.kubernetes.io/name: {{ include "trogonai-console.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{- define "trogonai-console.labels" -}}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimAll "-_." | quote }}
{{ include "trogonai-console.selectorLabels" . }}
app.kubernetes.io/component: console
app.kubernetes.io/part-of: trogonai
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end -}}

{{- define "trogonai-console.serviceAccountName" -}}
{{- if .Values.serviceAccount.create -}}
{{- default (include "trogonai-console.fullname" .) .Values.serviceAccount.name -}}
{{- else -}}
{{- required "serviceAccount.name is required when serviceAccount.create is false" .Values.serviceAccount.name -}}
{{- end -}}
{{- end -}}

{{- define "trogonai-console.image" -}}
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

{{- define "trogonai-console.authProxyImage" -}}
{{- $image := .Values.authProxy.image -}}
{{- $repository := required "authProxy.image.repository is required: the Console trusts only an authenticating proxy in its pod" $image.repository -}}
{{- $tag := required "authProxy.image.tag is required" $image.tag -}}
{{- $digest := required "authProxy.image.digest is required: pin the proxy image digest" $image.digest -}}
{{- if not (regexMatch "^sha256:[0-9a-f]{64}$" $digest) -}}
{{- fail "authProxy.image.digest must be sha256: followed by 64 lowercase hex digits" -}}
{{- end -}}
{{- printf "%s:%s@%s" $repository $tag $digest -}}
{{- end -}}

{{- /* The public origin both processes and the ingress agree on. */ -}}
{{- define "trogonai-console.publicUrl" -}}
{{- $url := required "console.publicUrl is required" .Values.console.publicUrl -}}
{{- if not (regexMatch "^https://[a-z0-9]([-a-z0-9.]*[a-z0-9])?(:[0-9]{1,5})?$" $url) -}}
{{- fail "console.publicUrl must be an https origin such as https://console.example.com, with no path or trailing slash" -}}
{{- end -}}
{{- $port := regexFind ":[0-9]+$" $url | trimPrefix ":" -}}
{{- if and $port (or (eq $port "443") (ne (printf "%d" (int $port)) $port) (lt (int $port) 1) (gt (int $port) 65535)) -}}
{{- fail "console.publicUrl must use a canonical non-default HTTPS port" -}}
{{- end -}}
{{- if .Values.ingress.enabled -}}
{{- $host := regexReplaceAll "^https://([^:]+)(:[0-9]+)?$" $url "${1}" -}}
{{- if ne $host .Values.ingress.host -}}
{{- fail "ingress.host must be the host of console.publicUrl" -}}
{{- end -}}
{{- end -}}
{{- $url -}}
{{- end -}}

{{- define "trogonai-console.host" -}}
{{- $host := (urlParse (include "trogonai-console.publicUrl" .)).hostname -}}
{{- if and .Values.ingress.enabled .Values.ingress.host (ne $host .Values.ingress.host) -}}
{{- fail "ingress.host must be the host of console.publicUrl" -}}
{{- end -}}
{{- $host -}}
{{- end -}}

{{- define "trogonai-console.ports" -}}
{{- $console := int .Values.console.listenPort -}}
{{- $relay := int .Values.relay.port -}}
{{- $proxy := int .Values.authProxy.containerPort -}}
{{- $nats := int .Values.natsAdministration.port -}}
{{- if or (eq $console $relay) (eq $console $proxy) (eq $relay $proxy) -}}
{{- fail "console.listenPort, relay.port and authProxy.containerPort must differ" -}}
{{- end -}}
{{- if .Values.natsAdministration.enabled -}}
{{- if or (eq $nats $console) (eq $nats $relay) (eq $nats $proxy) -}}
{{- fail "natsAdministration.port must differ from console.listenPort, relay.port and authProxy.containerPort" -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{- define "trogonai-console.natsIdentity" -}}
{{- $credentials := .Values.relay.nats.credentialsSecret.name -}}
{{- $tls := .Values.natsTLS.existingSecret -}}
{{- if and $credentials $tls -}}
{{- fail "set exactly one NATS identity: relay.nats.credentialsSecret.name or natsTLS.existingSecret, not both" -}}
{{- else if $credentials -}}
credentials
{{- else if $tls -}}
{{- if not (regexMatch "^/" (required "natsTLS.mountPath is required with natsTLS.existingSecret" .Values.natsTLS.mountPath)) -}}
{{- fail "natsTLS.mountPath must be an absolute path" -}}
{{- end -}}
client-certificate
{{- else -}}
{{- fail "set exactly one NATS identity: relay.nats.credentialsSecret.name or natsTLS.existingSecret" -}}
{{- end -}}
{{- end -}}

{{- define "trogonai-console.natsAdministrationIdentity" -}}
{{- $credentials := .Values.natsAdministration.nats.credentialsSecret.name -}}
{{- $tls := .Values.natsAdministration.tls.existingSecret -}}
{{- if and $credentials $tls -}}
{{- fail "set exactly one NATS Administration identity: natsAdministration.nats.credentialsSecret.name or natsAdministration.tls.existingSecret, not both" -}}
{{- else if $credentials -}}
credentials
{{- else if $tls -}}
{{- if not (regexMatch "^/" (required "natsAdministration.tls.mountPath is required with natsAdministration.tls.existingSecret" .Values.natsAdministration.tls.mountPath)) -}}
{{- fail "natsAdministration.tls.mountPath must be an absolute path" -}}
{{- end -}}
tls
{{- else -}}
{{- fail "set a dedicated NATS Administration identity: natsAdministration.nats.credentialsSecret.name or natsAdministration.tls.existingSecret" -}}
{{- end -}}
{{- end -}}
