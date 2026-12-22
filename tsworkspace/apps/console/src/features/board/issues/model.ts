import { create } from '@bufbuild/protobuf';
import { board } from '@trogonai/proto';

type Issue = board.Issue;
type Step = board.BoardWorkflowStep;

export const PAGE_SIZE = 60;

export const statusNames: Record<number, string> = {
  [board.IssueStatus.BACKLOG]: 'Backlog',
  [board.IssueStatus.TODO]: 'Todo',
  [board.IssueStatus.IN_PROGRESS]: 'In progress',
  [board.IssueStatus.IN_REVIEW]: 'In review',
  [board.IssueStatus.DONE]: 'Done',
  [board.IssueStatus.NOT_PLANNED]: 'Not planned',
  [board.IssueStatus.DUPLICATE]: 'Duplicate',
};

export const openBaseStatuses: readonly number[] = [
  board.IssueStatus.BACKLOG,
  board.IssueStatus.TODO,
  board.IssueStatus.IN_PROGRESS,
  board.IssueStatus.IN_REVIEW,
];

export function statusName(status: number): string {
  return statusNames[status] ?? 'Unknown';
}

export interface Column {
  readonly key: string;
  readonly name: string;
  readonly baseStatus: number;
  readonly stepId?: string;
  readonly issues: readonly Issue[];
  readonly total: number;
}

/** Workflow steps drive the columns; the base-status columns are the fallback for servers without steps. */
export function columnsOf(response: board.RepositoryBoard): Column[] {
  if (response.workflowColumns.length > 0) {
    return response.workflowColumns.map((column) => ({
      key: column.step?.id ?? '',
      name: column.step?.name ?? '',
      baseStatus: column.step?.baseStatus ?? 0,
      stepId: column.step?.id,
      issues: column.issues,
      total: Number(column.total),
    }));
  }
  return response.columns.map((column) => ({
    key: String(column.status),
    name: statusName(column.status),
    baseStatus: column.status,
    issues: column.issues,
    total: Number(column.total),
  }));
}

export function activeSteps(workflow: board.BoardWorkflow | undefined): Step[] {
  return (workflow?.steps ?? []).filter((step) => !step.retired).sort((a, b) => a.position - b.position);
}

export function isDuplicateStep(step: Pick<Step, 'baseStatus'>): boolean {
  return step.baseStatus === board.IssueStatus.DUPLICATE;
}

export function stepOf(issue: Issue, steps: readonly Step[]): Step | undefined {
  return (
    steps.find((step) => step.id === issue.workflowStepId) ??
    steps.find((step) => step.baseStatus === issue.status && step.defaultForBase)
  );
}

export interface StatusOption {
  readonly value: string;
  readonly label: string;
}

export function stepOptions(steps: readonly Step[], include: (step: Step) => boolean): StatusOption[] {
  return steps.filter(include).map((step) => ({ value: step.id, label: step.name }));
}

export const creatableStep = (step: Step) => openBaseStatuses.includes(step.baseStatus);
export const bulkStep = (step: Step) => !isDuplicateStep(step);

export function splitList(text: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const part of text.split(',')) {
    const value = part.trim();
    if (value && !seen.has(value)) {
      seen.add(value);
      out.push(value);
    }
  }
  return out;
}

export function names(values: readonly string[]): board.IssueNames {
  return create(board.IssueNamesSchema, { values: [...values] });
}

export function textField(value: string): board.IssueField {
  return create(board.IssueFieldSchema, { value: { case: 'text', value } });
}
export function numberField(value: number): board.IssueField {
  return create(board.IssueFieldSchema, { value: { case: 'number', value } });
}
// A field date is a real calendar day written YYYY-MM-DD, the same rule the Board service applies.
export function validDate(text: string): boolean {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(text);
  if (!match) return false;
  const [year, month, day] = [Number(match[1]), Number(match[2]) - 1, Number(match[3])];
  const date = new Date(0);
  date.setUTCFullYear(year, month, day);
  return date.getUTCFullYear() === year && date.getUTCMonth() === month && date.getUTCDate() === day;
}
export function dateField(value: string): board.IssueField {
  return create(board.IssueFieldSchema, { value: { case: 'date', value } });
}
export function singleField(value: string): board.IssueField {
  return create(board.IssueFieldSchema, { value: { case: 'singleSelect', value } });
}
export function multiField(values: readonly string[]): board.IssueField {
  return create(board.IssueFieldSchema, { value: { case: 'multiSelect', value: names(values) } });
}

/** Plain value of an issue field for display and form state. */
export function fieldValue(field: board.IssueField | undefined): string | number | string[] | undefined {
  const value = field?.value;
  if (!value || value.case === undefined) return undefined;
  if (value.case === 'multiSelect') return [...value.value.values];
  return value.value;
}

export function fieldText(field: board.IssueField | undefined): string {
  const value = fieldValue(field);
  if (value === undefined) return '';
  return Array.isArray(value) ? value.join(', ') : String(value);
}

// Sorting rides in the query text as a token, so a saved view keeps it with its search.
export const sortTokens = ['created-desc', 'created-asc', 'updated-desc', 'updated-asc'] as const;
export type SortToken = (typeof sortTokens)[number];
const SORT_PATTERN = /(^|\s)sort:(created-desc|created-asc|updated-desc|updated-asc)(?=\s|$)/;

export function sortOf(query: string): SortToken | '' {
  return (SORT_PATTERN.exec(query)?.[2] as SortToken | undefined) ?? '';
}

export function withSort(query: string, sort: SortToken | ''): string {
  const bare = query.replace(new RegExp(SORT_PATTERN, 'g'), ' ').replace(/\s+/g, ' ').trim();
  return sort ? `${bare} sort:${sort}`.trim() : bare;
}

export function searchText(query: string): string {
  return withSort(query, '');
}

export type Swimlane =
  | { readonly kind: 'none' }
  | { readonly kind: 'milestone' | 'issueType' | 'channel' }
  | { readonly kind: 'boardField' | 'tenantField'; readonly id: string };

export interface Lane {
  readonly key: string;
  readonly title: string;
  readonly issues: readonly Issue[];
}

export interface LaneContext {
  // Issues hold board field values under the field name, while the swimlane names the field by its id.
  readonly boardFieldName?: string;
  readonly boardFieldOrder?: readonly string[];
  readonly tenantFieldOrder?: readonly string[];
  readonly tenantOptionNames?: ReadonlyMap<string, string>;
}

const EMPTY = '\u0000';

function laneKeys(issue: Issue, swimlane: Swimlane, context: LaneContext): string[] {
  switch (swimlane.kind) {
    case 'none':
      return [''];
    case 'milestone':
      return [issue.milestone ?? EMPTY];
    case 'issueType':
      return [issue.issueType ?? EMPTY];
    case 'channel':
      return [issue.channel || EMPTY];
    case 'boardField':
    case 'tenantField': {
      const key = swimlane.kind === 'boardField' ? context.boardFieldName : swimlane.id;
      const source = swimlane.kind === 'boardField' ? issue.fields : issue.tenantFields;
      // The server projects the shared options this reader may see; prefer them over the raw value.
      const projected = swimlane.kind === 'tenantField' ? issue.tenantSelectedOptions[swimlane.id]?.options : undefined;
      const selected = projected?.length
        ? projected.map((option) => option.id)
        : key === undefined
          ? undefined
          : fieldValue(source[key]);
      return Array.isArray(selected) && selected.length > 0 ? selected : [EMPTY];
    }
  }
}

const emptyTitles: Record<string, string> = {
  milestone: 'No milestone',
  issueType: 'No issue type',
  channel: 'No channel',
  boardField: 'No selection',
  tenantField: 'No selection',
};

/** Groups the issues on the page; a multi-select value puts one issue in several lanes. */
export function groupLanes(issues: readonly Issue[], swimlane: Swimlane, context: LaneContext = {}): Lane[] {
  if (swimlane.kind === 'none') return [{ key: '', title: '', issues }];
  const groups = new Map<string, Issue[]>();
  for (const issue of issues) {
    for (const key of laneKeys(issue, swimlane, context)) {
      const bucket = groups.get(key) ?? [];
      bucket.push(issue);
      groups.set(key, bucket);
    }
  }
  const order =
    swimlane.kind === 'tenantField'
      ? context.tenantFieldOrder
      : swimlane.kind === 'boardField'
        ? context.boardFieldOrder
        : undefined;
  const rank = (key: string) => {
    const index = order?.indexOf(key) ?? -1;
    return index < 0 ? Number.MAX_SAFE_INTEGER : index;
  };
  const keys = [...groups.keys()]
    .filter((key) => key !== EMPTY)
    .sort((a, b) => rank(a) - rank(b) || a.localeCompare(b));
  if (groups.has(EMPTY)) keys.push(EMPTY);
  return keys.map((key) => ({
    key,
    title: key === EMPTY ? emptyTitles[swimlane.kind]! : (context.tenantOptionNames?.get(key) ?? key),
    issues: groups.get(key)!,
  }));
}

export interface ViewOptions {
  readonly hiddenStepIds: readonly string[];
  readonly hiddenStatuses: readonly number[];
  readonly swimlane: Swimlane;
  readonly showLabels: boolean;
  readonly showAssignees: boolean;
  readonly showMilestone: boolean;
  readonly showIssueType: boolean;
}

export const defaultViewOptions: ViewOptions = {
  hiddenStepIds: [],
  hiddenStatuses: [],
  swimlane: { kind: 'none' },
  showLabels: true,
  showAssignees: false,
  showMilestone: false,
  showIssueType: false,
};

export function swimlaneOf(presentation: board.RepositoryPresentation | undefined): Swimlane {
  const multi = presentation?.multiSelectSwimlane?.field;
  if (multi?.case === 'boardFieldId') return { kind: 'boardField', id: multi.value };
  if (multi?.case === 'tenantFieldId') return { kind: 'tenantField', id: multi.value };
  switch (presentation?.swimlane) {
    case board.RepositorySwimlane.MILESTONE:
      return { kind: 'milestone' };
    case board.RepositorySwimlane.ISSUE_TYPE:
      return { kind: 'issueType' };
    case board.RepositorySwimlane.CHANNEL:
      return { kind: 'channel' };
    default:
      return { kind: 'none' };
  }
}

export function optionsOf(presentation: board.RepositoryPresentation | undefined): ViewOptions {
  if (!presentation) return defaultViewOptions;
  return {
    hiddenStepIds: [...presentation.hiddenWorkflowStepIds],
    hiddenStatuses: [...presentation.hiddenColumns],
    swimlane: swimlaneOf(presentation),
    showLabels: presentation.showLabels ?? true,
    showAssignees: presentation.showAssignees,
    showMilestone: presentation.showMilestone,
    showIssueType: presentation.showIssueType,
  };
}

export function presentationOf(options: ViewOptions): board.RepositoryPresentation {
  const { swimlane } = options;
  const simple = {
    none: board.RepositorySwimlane.UNSPECIFIED,
    milestone: board.RepositorySwimlane.MILESTONE,
    issueType: board.RepositorySwimlane.ISSUE_TYPE,
    channel: board.RepositorySwimlane.CHANNEL,
  } as const;
  return create(board.RepositoryPresentationSchema, {
    hiddenColumns: [...options.hiddenStatuses],
    hiddenWorkflowStepIds: [...options.hiddenStepIds],
    swimlane: swimlane.kind === 'boardField' || swimlane.kind === 'tenantField' ? 0 : simple[swimlane.kind],
    showLabels: options.showLabels,
    showAssignees: options.showAssignees,
    showMilestone: options.showMilestone,
    showIssueType: options.showIssueType,
    multiSelectSwimlane:
      swimlane.kind === 'boardField'
        ? { field: { case: 'boardFieldId', value: swimlane.id } }
        : swimlane.kind === 'tenantField'
          ? { field: { case: 'tenantFieldId', value: swimlane.id } }
          : undefined,
  });
}

export function swimlaneValue(swimlane: Swimlane): string {
  return swimlane.kind === 'boardField' || swimlane.kind === 'tenantField'
    ? `${swimlane.kind}:${swimlane.id}`
    : swimlane.kind;
}

export function parseSwimlane(value: string): Swimlane {
  const [kind, ...rest] = value.split(':');
  if (kind === 'boardField' || kind === 'tenantField') return { kind, id: rest.join(':') };
  if (kind === 'milestone' || kind === 'issueType' || kind === 'channel') return { kind };
  return { kind: 'none' };
}

export function newId(prefix: string): string {
  return `${prefix}-${crypto.randomUUID()}`;
}

export function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : 'Unexpected failure.';
}

export function isOpen(issue: Issue): boolean {
  return issue.state === board.IssueState.OPEN;
}
