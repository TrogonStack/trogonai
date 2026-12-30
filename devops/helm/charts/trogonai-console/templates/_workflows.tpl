{{- define "trogonai-console.workflowInit" -}}
{{- $w := .Values.workflows -}}
{{- $port := int $w.port -}}
{{- if or (eq $port (int .Values.console.listenPort)) (eq $port (int .Values.relay.port)) (and .Values.natsAdministration.enabled (eq $port (int .Values.natsAdministration.port))) -}}
{{- fail "workflows.port conflicts with another Console pod listener" -}}
{{- end -}}
{{- if not (regexMatch "^[A-Za-z0-9_-]{1,100}$" .Values.relay.tenant) -}}
{{- fail "workflows requires a valid relay.tenant of at most 100 characters" -}}
{{- end -}}
{{- $creds := $w.nats.credentialsSecret.name -}}
{{- if ne (empty $creds) (empty $w.nats.url) -}}
{{- fail "set workflows.nats.url and workflows.nats.credentialsSecret.name together" -}}
{{- end -}}
{{- if and $creds (or (eq $creds .Values.relay.nats.credentialsSecret.name) (eq $creds .Values.natsAdministration.nats.credentialsSecret.name)) -}}
{{- fail "workflows.nats.credentialsSecret.name must identify a dedicated Secret" -}}
{{- end -}}
{{- $oidc := .Values.relay.oidc -}}
{{- $identity := dict "tenant" .Values.relay.tenant "origin" (include "trogonai-console.publicUrl" .) "issuer" $oidc.issuer "audience" (default $oidc.clientId $oidc.proxyAudience) "listen" (printf "127.0.0.1:%d" $port) "agent_binary" "/opt/trogon/bin/trogonai-agent" -}}
- name: prepare-workflows
  image: {{ include "trogonai-console.image" . | quote }}
  imagePullPolicy: {{ .Values.imagePullPolicy }}
  command: ["node", "--input-type=module", "--eval"]
  args:
    - |
      {{- .Files.Get "files/prepare-workflows.mjs" | nindent 6 }}
    - /input/config
    - /input/agent/settings.json
    - /var/run/workflows
    - /var/lib/trogon-workflows
  env:
    - name: WORKFLOW_IDENTITY
      value: {{ $identity | toJson | replace "$" "$$" | quote }}
    - name: WORKFLOW_NATS
      value: {{ not (empty $creds) | quote }}
  securityContext:
    allowPrivilegeEscalation: false
    readOnlyRootFilesystem: true
    capabilities:
      drop: ["ALL"]
  volumeMounts:
    - name: workflow-config
      mountPath: /input/config
      readOnly: true
    - name: workflow-agent
      mountPath: /input/agent
      readOnly: true
    - name: workflow-runtime
      mountPath: /var/run/workflows
    - name: workflow-state
      mountPath: /var/lib/trogon-workflows
  resources:
    {{- toYaml $w.resources | nindent 4 }}
{{- end -}}

{{- define "trogonai-console.workflowServer" -}}
{{- $w := .Values.workflows -}}
- name: workflows
  image: {{ printf "%s:%s@%s" $w.image.repository $w.image.tag $w.image.digest | quote }}
  imagePullPolicy: {{ .Values.imagePullPolicy }}
  command: ["/opt/trogon/bin/trogon-workflow-server"]
  args: ["--config", "/var/run/workflows/workflows.json"]
  securityContext:
    allowPrivilegeEscalation: false
    readOnlyRootFilesystem: true
    capabilities:
      drop: ["ALL"]
  readinessProbe:
    exec:
      command: ["curl", "--noproxy", "*", "--fail", "--silent", "--max-time", "3", "http://127.0.0.1:{{ $w.port }}/healthz"]
    timeoutSeconds: 5
    periodSeconds: 10
  {{- if $w.nats.url }}
  env:
    - name: NATS_URL
      value: {{ $w.nats.url | quote }}
    - name: NATS_CREDS
      value: /var/run/workflow-nats/credentials.creds
  {{- end }}
  volumeMounts:
    - name: workflow-state
      mountPath: /var/lib/trogon-workflows
    - name: workflow-runtime
      mountPath: /var/run/workflows
      readOnly: true
    - name: workflow-runtime
      mountPath: {{ printf "/var/lib/trogon-workflows/%s/agent/.trogonai-agent/settings.json" .Values.relay.tenant | quote }}
      subPath: settings.json
      readOnly: true
    - name: workflow-scratch
      mountPath: /tmp
    {{- if $w.nats.url }}
    - name: workflow-nats
      mountPath: /var/run/workflow-nats
      readOnly: true
    {{- end }}
  resources:
    {{- toYaml $w.resources | nindent 4 }}
{{- end -}}

{{- define "trogonai-console.workflowVolumes" -}}
{{- $w := .Values.workflows -}}
- name: workflow-state
  persistentVolumeClaim:
    claimName: {{ required "workflows.existingClaim is required" $w.existingClaim | quote }}
- name: workflow-scratch
  emptyDir:
    sizeLimit: 256Mi
- name: workflow-runtime
  emptyDir:
    medium: Memory
    sizeLimit: 8Mi
- name: workflow-config
  secret:
    secretName: {{ required "workflows.configSecret is required" $w.configSecret | quote }}
    defaultMode: 288
- name: workflow-agent
  secret:
    secretName: {{ required "workflows.agentSettingsSecret is required" $w.agentSettingsSecret | quote }}
    defaultMode: 288
    items:
      - key: settings.json
        path: settings.json
{{- if $w.nats.url }}
- name: workflow-nats
  secret:
    secretName: {{ $w.nats.credentialsSecret.name | quote }}
    defaultMode: 288
    items:
      - key: {{ $w.nats.credentialsSecret.key | quote }}
        path: credentials.creds
{{- end }}
{{- end -}}
