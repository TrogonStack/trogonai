/**
 * Release components and their display labels. The ids must match `component` in
 * `.github/release-please-config.json`, because release-please builds the GitHub release tag
 * `<component>@v<version>` from them.
 */
export const RELEASE_COMPONENT_LABELS = {
  "trogonai-agent": "TrogonAI Agent",
  "acp-nats-stdio": "ACP NATS stdio",
} as const;

export type ReleaseComponent = keyof typeof RELEASE_COMPONENT_LABELS;

export const RELEASE_COMPONENTS = Object.keys(RELEASE_COMPONENT_LABELS) as [ReleaseComponent, ...ReleaseComponent[]];
