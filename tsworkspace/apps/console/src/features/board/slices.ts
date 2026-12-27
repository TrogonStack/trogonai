export const boardSlices = [
  { key: 'issues', label: 'Issues', to: '/boards/$boardId/issues' },
  { key: 'agents', label: 'Agents', to: '/boards/$boardId/agents' },
  { key: 'inbox', label: 'Inbox', to: '/boards/$boardId/inbox' },
  { key: 'triage', label: 'Triage', to: '/boards/$boardId/triage' },
  { key: 'projects', label: 'Projects', to: '/boards/$boardId/projects' },
  { key: 'insights', label: 'Insights', to: '/boards/$boardId/insights' },
  { key: 'workflow', label: 'Workflow', to: '/boards/$boardId/workflow' },
  { key: 'automation', label: 'Automation', to: '/boards/$boardId/automation' },
  { key: 'artifacts', label: 'Artifacts', to: '/boards/$boardId/artifacts' },
  { key: 'channels', label: 'Channels', to: '/boards/$boardId/channels' },
] as const;
