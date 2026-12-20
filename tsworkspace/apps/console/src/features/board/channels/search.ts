import { taskStateOptions, type TaskStateFilter } from './model';

// The inspector keeps its place in the URL, so a link opens the same channel, thread and filters.
export interface ChannelsSearch {
  channel?: string;
  thread?: string;
  message?: string;
  view?: 'activity' | 'tasks';
  text?: string;
  label?: string[];
  channelOnly?: boolean;
  taskState?: TaskStateFilter;
  taskChannel?: string;
  taskOwner?: string;
  taskAssignee?: string;
  taskLabel?: string[];
}

const text = (value: unknown) => (typeof value === 'string' && value !== '' ? value : undefined);
const list = (value: unknown) => {
  const items = (Array.isArray(value) ? value : [value]).filter(
    (item): item is string => typeof item === 'string' && item !== '',
  );
  return items.length > 0 ? items : undefined;
};

export function parseChannelsSearch(raw: Record<string, unknown>): ChannelsSearch {
  const parsed: ChannelsSearch = {
    channel: text(raw.channel),
    thread: text(raw.thread),
    message: text(raw.message),
    view: raw.view === 'activity' || raw.view === 'tasks' ? raw.view : undefined,
    text: text(raw.text),
    label: list(raw.label),
    channelOnly: raw.channelOnly === true || raw.channelOnly === 'true' ? true : undefined,
    taskState: taskStateOptions.find((option) => option.value === raw.taskState)?.value,
    taskChannel: text(raw.taskChannel),
    taskOwner: text(raw.taskOwner),
    taskAssignee: text(raw.taskAssignee),
    taskLabel: list(raw.taskLabel),
  };
  return Object.fromEntries(Object.entries(parsed).filter(([, value]) => value !== undefined)) as ChannelsSearch;
}
