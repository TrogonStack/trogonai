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

{{- define "trogonai-console.authMode" -}}
{{- $oidc := .Values.relay.oidc -}}
{{- if eq (empty $oidc.clientId) (empty $oidc.proxyAudience) -}}
{{- fail "set exactly one of relay.oidc.clientId for direct login or relay.oidc.proxyAudience for a proxy" -}}
{{- end -}}
{{- if $oidc.clientId -}}
{{- if or .Values.console.tls.proxyCASecret .Values.console.board.terminalUpstreamUrl -}}
{{- fail "console.tls.proxyCASecret and console.board.terminalUpstreamUrl require a trusted proxy" -}}
{{- end -}}
{{- if and $oidc.apiAudience (eq $oidc.apiAudience $oidc.clientId) -}}
{{- fail "relay.oidc.apiAudience must differ from relay.oidc.clientId, or browser ID tokens would pass as API tokens" -}}
{{- end -}}
{{- if and $oidc.apiAudience (or $oidc.requiredClaims $oidc.requiredClaim $oidc.requireVerifiedEmail) -}}
{{- fail "relay.oidc.apiAudience cannot be combined with claim and verified email checks, which API tokens would bypass" -}}
{{- end -}}
direct-oidc
{{- else -}}
{{- if $oidc.apiAudience -}}
{{- fail "relay.oidc.apiAudience requires direct sign-in with relay.oidc.clientId" -}}
{{- end -}}
{{- if or $oidc.requiredClaims $oidc.requiredClaim $oidc.requireVerifiedEmail -}}
{{- fail "claim and verified email checks require direct sign-in with relay.oidc.clientId" -}}
{{- end -}}
{{- if .Values.ingress.enabled -}}
{{- fail "route public traffic to the external proxy and disable the Console ingress" -}}
{{- end -}}
trusted-proxy
{{- end -}}
{{- end -}}

{{- define "trogonai-console.claimArg" -}}
{{- range $part := splitn "=" 2 . -}}
{{- if ne $part (trim $part) -}}
{{- fail "claim rules must use NAME=VALUE without surrounding whitespace" -}}
{{- end -}}
{{- end -}}
{{- printf "--require-claim=%s" . | replace "$" "$$" | quote -}}
{{- end -}}

{{- /* The public origin both processes and the ingress agree on. */ -}}
{{- define "trogonai-console.publicUrl" -}}
{{- $url := required "console.publicUrl is required" .Values.console.publicUrl -}}
{{- if or (hasSuffix ".localhost" (urlParse $url).hostname) (not (regexMatch "^https://([a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?[.])+[a-z]([-a-z0-9]{0,61}[a-z0-9])?(:[0-9]{1,5})?$" $url)) -}}
{{- fail "console.publicUrl must be a public HTTPS origin such as https://console.example.com, with no path or trailing slash" -}}
{{- end -}}
{{- with regexFind ":[0-9]+$" $url | trimPrefix ":" -}}
{{- if or (hasPrefix "0" .) (eq . "443") (gt (int .) 65535) -}}
{{- fail "console.publicUrl must omit the default HTTPS port or use a valid non-default port" -}}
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
{{- if eq (int .Values.console.listenPort) (int .Values.relay.port) -}}
{{- fail "console.listenPort and relay.port must differ" -}}
{{- end -}}
{{- if .Values.natsAdministration.enabled -}}
{{- if or (eq (int .Values.natsAdministration.port) (int .Values.console.listenPort)) (eq (int .Values.natsAdministration.port) (int .Values.relay.port)) -}}
{{- fail "natsAdministration.port must differ from console.listenPort and relay.port" -}}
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
