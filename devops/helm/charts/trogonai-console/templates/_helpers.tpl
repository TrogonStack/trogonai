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

{{- define "trogonai-console.keycloakArgs" -}}
{{- $proxy := .Values.authProxy -}}
{{- $oidc := .Values.relay.oidc -}}
{{- if or $proxy.command $proxy.args $proxy.env $proxy.envFrom -}}
{{- fail "authProxy.keycloak manages the oauth2-proxy command, args, env and envFrom" -}}
{{- end -}}
{{- if ne $proxy.healthPath "/ping" -}}
{{- fail "authProxy.keycloak requires authProxy.healthPath=/ping" -}}
{{- end -}}
{{- if not (regexMatch "^https://[a-z0-9]([-a-z0-9.]*[a-z0-9])?(:[0-9]{1,5})?(/[A-Za-z0-9_-][A-Za-z0-9_.-]*)*/realms/[A-Za-z0-9_-][A-Za-z0-9_.-]*$" $oidc.issuer) -}}
{{- fail "relay.oidc.issuer must name an HTTPS Keycloak realm, such as https://identity.example.com/realms/trogonai" -}}
{{- end -}}
{{- if not (regexMatch "^[A-Za-z0-9_][A-Za-z0-9_.-]*$" $oidc.proxyAudience) -}}
{{- fail "relay.oidc.proxyAudience must be a Keycloak client ID usable in a client role" -}}
{{- end -}}
- --http-address=127.0.0.1:{{ $proxy.keycloak.loopbackPort }}
- --provider=keycloak-oidc
- --oidc-issuer-url={{ $oidc.issuer }}
- --client-id={{ $oidc.proxyAudience }}
- --allowed-role={{ $oidc.proxyAudience }}:{{ $proxy.keycloak.clientRole }}
- --redirect-url={{ include "trogonai-console.publicUrl" . }}/oauth2/callback
- --code-challenge-method=S256
- --insecure-oidc-skip-nonce=false
- --insecure-oidc-allow-unverified-email=false
- --email-domain=*
- --cookie-name=__Host-trogon_console_proxy
- --cookie-secure=true
- --cookie-httponly=true
- --cookie-samesite=lax
- --cookie-expire=1h
- --cookie-refresh=3m
- --skip-provider-button=false
- --request-logging=false
- --upstream=https://127.0.0.1:{{ .Values.console.listenPort }}/
- --ssl-upstream-insecure-skip-verify=true
- --proxy-websockets=true
- --pass-host-header=true
- --pass-basic-auth=false
- --pass-user-headers=false
- --skip-auth-strip-headers=true
- --pass-authorization-header=true
- --skip-auth-route=GET=^/[.]well-known/trogonai-authentication$
- --api-route=^/(auth|api|board|assets|v1|trogonai[.][^/]+)(/|$)
{{- end -}}

{{- /* The public origin both processes and the ingress agree on. */ -}}
{{- define "trogonai-console.publicUrl" -}}
{{- $url := required "console.publicUrl is required" .Values.console.publicUrl -}}
{{- if not (regexMatch "^https://[a-z0-9]([-a-z0-9.]*[a-z0-9])?(:[0-9]{1,5})?$" $url) -}}
{{- fail "console.publicUrl must be an https origin such as https://console.example.com, with no path or trailing slash" -}}
{{- end -}}
{{- if .Values.ingress.enabled -}}
{{- $host := regexReplaceAll "^https://([^:]+)(:[0-9]+)?$" $url "${1}" -}}
{{- if ne $host .Values.ingress.host -}}
{{- fail "ingress.host must be the host of console.publicUrl" -}}
{{- end -}}
{{- end -}}
{{- $url -}}
{{- end -}}

{{- define "trogonai-console.ports" -}}
{{- $console := int .Values.console.listenPort -}}
{{- $relay := int .Values.relay.port -}}
{{- $proxy := int .Values.authProxy.containerPort -}}
{{- if and .Values.authProxy.keycloak.enabled (has (int .Values.authProxy.keycloak.loopbackPort) (list $console $relay $proxy)) -}}
{{- fail "authProxy.keycloak.loopbackPort must differ from the Console, relay and proxy service ports" -}}
{{- end -}}
{{- if or (eq $console $relay) (eq $console $proxy) (eq $relay $proxy) -}}
{{- fail "console.listenPort, relay.port and authProxy.containerPort must differ" -}}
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
