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
direct-oidc
{{- else -}}
{{- if or $oidc.requiredClaim $oidc.requireVerifiedEmail -}}
{{- fail "relay.oidc.requiredClaim and relay.oidc.requireVerifiedEmail require direct sign-in with relay.oidc.clientId" -}}
{{- end -}}
{{- if .Values.ingress.enabled -}}
{{- fail "route public traffic to the external proxy and disable the Console ingress" -}}
{{- end -}}
trusted-proxy
{{- end -}}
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
{{- if .Values.teamHost.enabled -}}
{{- $team := int .Values.teamHost.listenPort -}}
{{- if or (eq $team (int .Values.console.listenPort)) (eq $team (int .Values.relay.port)) -}}
{{- fail "teamHost.listenPort must differ from console.listenPort and relay.port" -}}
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

{{- define "trogonai-console.teamHostImage" -}}
{{- $image := .Values.teamHost.image -}}
{{- $repository := required "teamHost.image.repository is required when teamHost.enabled is true" $image.repository -}}
{{- $tag := required "teamHost.image.tag is required when teamHost.enabled is true: use a commit or pull request head tag" $image.tag -}}
{{- $digest := required "teamHost.image.digest is required when teamHost.enabled is true: pin the image digest" $image.digest -}}
{{- if not (regexMatch "^(pr-([1-9][0-9]*-)?)?[0-9a-f]{40}$" $tag) -}}
{{- fail "teamHost.image.tag must be a full lowercase commit SHA, pr-<number>-<sha>, or a historical pr-<sha> tag" -}}
{{- end -}}
{{- if not (regexMatch "^sha256:[0-9a-f]{64}$" $digest) -}}
{{- fail "teamHost.image.digest must be sha256: followed by 64 lowercase hex digits" -}}
{{- end -}}
{{- printf "%s:%s@%s" $repository $tag $digest -}}
{{- end -}}

{{- define "trogonai-console.teamHostNatsIdentity" -}}
{{- $credentials := .Values.teamHost.nats.credentialsSecret.name -}}
{{- $tls := .Values.teamHost.nats.tls.existingSecret -}}
{{- if and $credentials $tls -}}
{{- fail "set exactly one Team host NATS identity: teamHost.nats.credentialsSecret.name or teamHost.nats.tls.existingSecret, not both" -}}
{{- else if $credentials -}}
credentials
{{- else if $tls -}}
{{- if not (regexMatch "^/" (required "teamHost.nats.tls.mountPath is required with teamHost.nats.tls.existingSecret" .Values.teamHost.nats.tls.mountPath)) -}}
{{- fail "teamHost.nats.tls.mountPath must be an absolute path" -}}
{{- end -}}
client-certificate
{{- else -}}
{{- fail "set exactly one Team host NATS identity: teamHost.nats.credentialsSecret.name or teamHost.nats.tls.existingSecret" -}}
{{- end -}}
{{- end -}}

{{- /* Fail closed when Team host secrets reuse Console identities or each other. */ -}}
{{- define "trogonai-console.teamHostSecrets" -}}
{{- $host := .Values.teamHost -}}
{{- $consoleSecrets := compact (list
  .Values.console.tls.existingSecret
  .Values.console.tls.proxyCASecret
  .Values.relay.nats.credentialsSecret.name
  .Values.natsTLS.existingSecret
  .Values.relay.providerOAuth.existingSecret
) -}}
{{- $teamSecrets := compact (list
  $host.nats.credentialsSecret.name
  $host.nats.tls.existingSecret
  $host.nats.caSecret.name
  $host.oidcCASecret.name
  $host.managedPeers.vaultKeySecret.name
) -}}
{{- range $teamSecrets -}}
{{- if has . $consoleSecrets -}}
{{- fail (printf "Team host Secret %q must be separate from Console Secrets" .) -}}
{{- end -}}
{{- end -}}
{{- if ne (len $teamSecrets) (len (uniq $teamSecrets)) -}}
{{- fail "each Team host Secret reference must be distinct" -}}
{{- end -}}
{{- end -}}

{{- define "trogonai-console.teamHost" -}}
{{- if not .Values.teamHost.enabled -}}
{{- fail "teamHost helpers require teamHost.enabled" -}}
{{- end -}}
{{- include "trogonai-console.teamHostSecrets" . -}}
{{- $host := .Values.teamHost -}}
{{- $_ := required "teamHost.tenant is required when teamHost.enabled is true" $host.tenant -}}
{{- $_ := required "teamHost.project is required when teamHost.enabled is true" $host.project -}}
{{- $_ := required "teamHost.issuer is required when teamHost.enabled is true" $host.issuer -}}
{{- $_ := required "teamHost.audience is required when teamHost.enabled is true" $host.audience -}}
{{- $_ := required "teamHost.agentStream is required when teamHost.enabled is true" $host.agentStream -}}
{{- $_ := required "teamHost.agentPrefix is required when teamHost.enabled is true" $host.agentPrefix -}}
{{- $_ := required "teamHost.nats.url is required when teamHost.enabled is true" $host.nats.url -}}
{{- if not (regexMatch "^tls://([A-Za-z0-9.-]+|\\[[0-9A-Fa-f:]+\\])(:[0-9]{1,5})?(,tls://([A-Za-z0-9.-]+|\\[[0-9A-Fa-f:]+\\])(:[0-9]{1,5})?)*$" $host.nats.url) -}}
{{- fail "teamHost.nats.url must be one or more tls:// endpoints" -}}
{{- end -}}
{{- if not (regexMatch "^https://[^/@?#\\s]+(/[^?#\\s]*)?$" $host.issuer) -}}
{{- fail "teamHost.issuer must be an HTTPS issuer URL" -}}
{{- end -}}
{{- $natsIdentity := include "trogonai-console.teamHostNatsIdentity" . -}}
{{- if and $host.nats.caSecret.name (ne $natsIdentity "credentials") -}}
{{- fail "teamHost.nats.caSecret requires teamHost.nats.credentialsSecret.name" -}}
{{- end -}}
{{- if and $host.nats.caSecret.name (not (regexMatch "^/" $host.nats.caSecret.mountPath)) -}}
{{- fail "teamHost.nats.caSecret.mountPath must be an absolute path" -}}
{{- end -}}
{{- if and $host.managedWork.enabled (not $host.managedPeers.enabled) -}}
{{- fail "teamHost.managedWork.enabled requires teamHost.managedPeers.enabled" -}}
{{- end -}}
{{- if $host.managedPeers.enabled -}}
{{- $_ := required "teamHost.managedPeers.vaultKeySecret.name is required when managed peers are enabled" $host.managedPeers.vaultKeySecret.name -}}
{{- $_ := required "teamHost.managedPeers.vaultKeySecret.key is required when managed peers are enabled" $host.managedPeers.vaultKeySecret.key -}}
{{- end -}}
{{- if $host.managedWork.enabled -}}
{{- $_ := required "teamHost.managedWork.agentConfigurationStream is required when managed work is enabled" $host.managedWork.agentConfigurationStream -}}
{{- $_ := required "teamHost.managedWork.agentConfigurationPrefix is required when managed work is enabled" $host.managedWork.agentConfigurationPrefix -}}
{{- end -}}
{{- if and (or $host.managedWork.requireRolePolicy $host.managedWork.teamWorkLimits $host.managedWork.teamDirectLimits $host.managedWork.teamHandoffLimits $host.managedWork.manageRoleGrants $host.managedWork.automaticPrivateOffers) (not $host.managedWork.enabled) -}}
{{- fail "Team work policy flags require teamHost.managedWork.enabled" -}}
{{- end -}}
{{- if and $host.managedWork.teamDirectLimits (not $host.managedWork.teamWorkLimits) -}}
{{- fail "teamHost.managedWork.teamDirectLimits requires teamHost.managedWork.teamWorkLimits" -}}
{{- end -}}
{{- if and $host.managedWork.teamHandoffLimits (not $host.managedWork.teamWorkLimits) -}}
{{- fail "teamHost.managedWork.teamHandoffLimits requires teamHost.managedWork.teamWorkLimits" -}}
{{- end -}}
{{- if and (or $host.managedPeers.traceHandoffs $host.managedPeers.requireTurnRetryApproval $host.managedPeers.sessionInput $host.managedPeers.requireRuntimeInventory $host.managedPeers.sessionToolPermissions) (not $host.managedPeers.enabled) -}}
{{- fail "managed peer option flags require teamHost.managedPeers.enabled" -}}
{{- end -}}
{{- if and $host.managedPeers.sessionToolPermissions (not $host.managedPeers.requireRuntimeInventory) -}}
{{- fail "teamHost.managedPeers.sessionToolPermissions requires teamHost.managedPeers.requireRuntimeInventory" -}}
{{- end -}}
{{- end -}}

{{- define "trogonai-console.teamsUpstreamUrl" -}}
{{- printf "http://127.0.0.1:%d" (int .Values.teamHost.listenPort) -}}
{{- end -}}
