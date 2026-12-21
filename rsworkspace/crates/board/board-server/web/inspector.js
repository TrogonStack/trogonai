import {terminalPanel} from "/board/inspect-terminal.js";
import {renderMarkdown} from "/markdown.js";
import {reactionCatalog} from "/board/inspect-emojis.js";
import {adoptToken, mountSession, sessionFetch} from "/session.js";

const byId = id => document.getElementById(id);
const terminal = terminalPanel(
  async (threadId, signal) => request("/threads/" + encodeURIComponent(threadId), "GET", undefined, signal),
  async (threadId, signal) =>
    request("/threads/" + encodeURIComponent(threadId) + "/live-run", "GET", undefined, signal));
const credentials = byId("credentials");
const workspace = byId("workspace");
const search = byId("search");
const post = byId("post");
const reply = byId("reply");
const activityButton = byId("activity");
const tasksButton = byId("tasks");
const taskFilters = byId("task-filters");
const moreTasks = byId("more-tasks");
const enableNotifications = byId("enable-notifications");
const activityFilter = {kinds: ["message.posted", "message.edited", "message.deleted"]};
const activityLimit = 100;
const newChannelEvents = ["message.posted", "task.created", "channel.created"];
const taskEvents = [
  "task.created", "task.attached", "task.ready", "task.claimed", "task.renewed", "task.released", "task.completed",
  "task.failed", "task.blocked", "task.unblocked", "task.canceled", "task.reopened", "task.assigned",
  "task.needs_changed", "task.expired", "task.session_recorded",
  "task.permission_requested", "task.permission_answered", "task.permission_cleared",
  "task.live_run_recorded", "task.live_run_cleared",
];
const workspaceFilter = {kinds: [...new Set([...activityFilter.kinds, ...newChannelEvents, "labels.changed", ...taskEvents])], includeBookkeeping: true};
const destination = new URLSearchParams(location.search);
const pendingWrites = new WeakMap();
const pendingSchedules = new WeakMap();
const taskLeaseRecords = new Map();
const taskEditDrafts = new Map();
const taskStatusDrafts = new Map();
const permissionWriteOwners = new Map();
const permissionScopes = new Map([
  ["allow_once", "Allow once"], ["allow_always", "Allow always"],
  ["reject_once", "Reject once"], ["reject_always", "Reject always"],
]);
const permissionVerified = byId("task-permission-verified");
let verificationRequest;
const reactionChoices = new Map(reactionCatalog);
const renderedReactions = new WeakMap();
const notifiedMessages = new Set();
credentials.elements.board.value = destination.get("board") || "";

let session, channels = [], currentChannel = "", currentThread, currentMessage, searchFilters;
let operation, operationVersion = 0, reactionFeed;
let activityMode = false, activityEvents = [], activityGeneration = 0, workspaceFeed;
let taskView;
let taskLeaseTimer;
let scheduledMessages = [];
let externalRecords;
let externalRequest;
let externalGeneration = 0;
let channelActivity = new Map(), readActivity = new Map(), unreadStorageKey;

function node(tag, text) {
  const element = document.createElement(tag);
  if (text !== undefined) element.textContent = text;
  return element;
}

function notice(message = "", failed = false) {
  const output = byId("notice");
  output.textContent = message;
  output.classList.toggle("error", failed);
}

async function operate(action) {
  if (operation) return;
  operationVersion += 1;
  byId("connect").setAttribute("aria-busy", "true");
  workspace.setAttribute("aria-busy", "true");
  notice();
  operation = Promise.resolve().then(action);
  try {
    await operation;
  } catch (error) {
    notice(error.message, true);
  } finally {
    operation = undefined;
    byId("connect").removeAttribute("aria-busy");
    workspace.removeAttribute("aria-busy");
    if (currentThread?.task) renderTaskPermission();
  }
}

function submit(form, action) {
  form.addEventListener("submit", event => {
    event.preventDefault();
    operate(async () => {
      const button = form.querySelector('button:not([type="button"])');
      button.disabled = true;
      try {
        await action();
      } finally {
        button.disabled = false;
      }
    });
  });
}

async function boardResponse(path, method, data, signal) {
  const headers = {};
  if (data) headers["Content-Type"] = "application/json";
  const response = await sessionFetch(session.base + path, {
    method,
    headers,
    body: data ? JSON.stringify(data) : undefined,
    signal,
  });
  if (!response.ok) {
    const error = await response.json().catch(() => ({}));
    const failure = Error(error.message || "Board request failed (" + response.status + ").");
    failure.status = response.status;
    throw failure;
  }
  return response;
}

async function request(path, method = "GET", data, signal) {
  const response = await boardResponse(path, method, data, signal);
  return response.json();
}

function updateLocation() {
  const url = new URL(location.href);
  url.search = new URLSearchParams({board: session.board});
  if (currentChannel) url.searchParams.set("channel", currentChannel);
  if (currentThread) url.searchParams.set("thread", currentThread.threadId);
  if (currentMessage) url.searchParams.set("message", currentMessage);
  if (activityMode) url.searchParams.set("view", "activity");
  if (taskView) {
    const {state, channel, owner, assignee, labels} = taskView.filters;
    url.searchParams.set("view", "tasks");
    if (state !== "open") url.searchParams.set("taskState", state);
    if (channel) url.searchParams.set("taskChannel", channel);
    if (owner) url.searchParams.set("taskOwner", owner);
    if (assignee) url.searchParams.set("taskAssignee", assignee);
    for (const label of labels) url.searchParams.append("taskLabel", label);
  }
  if (searchFilters) {
    if (searchFilters.text) url.searchParams.set("text", searchFilters.text);
    for (const label of searchFilters.labels) url.searchParams.append("label", label);
    if (searchFilters.channel) url.searchParams.set("searchChannel", searchFilters.channel);
  }
  history.replaceState(null, "", url);
  byId("issues").href = "/board?" + new URLSearchParams({board: session.board});
}

function newerPosition(position, previous) {
  return BigInt(position || "0") > BigInt(previous || "0");
}

function storedReads() {
  if (!unreadStorageKey) return null;
  try {
    const saved = localStorage.getItem(unreadStorageKey);
    if (saved === null) return null;
    return new Map(Object.entries(JSON.parse(saved)).filter(([, position]) =>
      typeof position === "string" && /^\d{1,20}$/.test(position),
    ));
  } catch {
    return null;
  }
}

function saveReads() {
  if (!unreadStorageKey) return;
  try {
    for (const [channel, position] of storedReads() || []) {
      if (newerPosition(position, readActivity.get(channel))) readActivity.set(channel, position);
    }
    localStorage.setItem(unreadStorageKey, JSON.stringify(Object.fromEntries(readActivity)));
  } catch {}
}

function markCurrentChannelRead() {
  if (activityMode || taskView || searchFilters || !currentChannel) return;
  const position = channelActivity.get(currentChannel);
  if (!newerPosition(position, readActivity.get(currentChannel))) return;
  readActivity.set(currentChannel, position);
  saveReads();
}

function updateChannelActivity(board) {
  channels = board.channels || [];
  channelActivity = new Map(Object.entries(board.channelActivity || {}).map(([path, position]) => [path, String(position)]));
  session.viewerActor = board.viewerActor;
}

function channelRows() {
  if (activityMode) activityButton.setAttribute("aria-current", "true");
  else activityButton.removeAttribute("aria-current");
  if (taskView) tasksButton.setAttribute("aria-current", "true");
  else tasksButton.removeAttribute("aria-current");
  const list = byId("channels");
  const active = list.contains(document.activeElement) ? document.activeElement.dataset.channel : null;
  list.replaceChildren();
  byId("no-channels").hidden = channels.length !== 0;
  for (const channel of channels) {
    const row = node("li");
    const button = node("button", channel);
    button.type = "button";
    button.dataset.channel = channel;
    if (!activityMode && !taskView && channel === currentChannel) button.setAttribute("aria-current", "true");
    if (newerPosition(channelActivity.get(channel), readActivity.get(channel))) {
      const dot = node("span");
      dot.className = "channel-unread";
      dot.setAttribute("aria-hidden", "true");
      button.append(dot);
      button.setAttribute("aria-description", "Unread activity");
    }
    button.addEventListener("click", () => operate(() => selectChannel(channel)));
    row.append(button);
    list.append(row);
    if (channel === active) button.focus({preventScroll: true});
  }
}

function threadRows(threads) {
  search.hidden = Boolean(taskView);
  configurePost();
  taskFilters.hidden = !taskView;
  moreTasks.hidden = !taskView?.next;
  if (taskView) {
    renderTasks();
    return;
  }
  if (activityMode) {
    renderActivity();
    return;
  }
  const list = byId("threads");
  list.replaceChildren();
  byId("search-label").textContent = "Search threads";
  byId("thread-list-title").textContent = searchFilters ? "Search results" : currentChannel || "Threads";
  byId("clear-search").hidden = !searchFilters;
  const empty = byId("no-threads");
  if (searchFilters) {
    empty.textContent = "No matching threads.";
  } else {
    empty.textContent = currentChannel ? "No threads in this channel." : "Select a channel to browse its threads.";
  }
  empty.hidden = threads.length !== 0;
  for (const {threadId, root, messageCount, channel} of threads) {
    const row = node("li");
    const label = root?.content?.markdown?.trim().split("\n")[0] || "Thread";
    const button = node("button", label);
    button.type = "button";
    if (threadId === currentThread?.threadId) button.setAttribute("aria-current", "true");
    button.addEventListener("click", () => operate(() => openThread(threadId)));
    const summary = node("small", [root?.author, messageCount + (Number(messageCount) === 1 ? " message" : " messages")].filter(Boolean).join(" · "));
    if (searchFilters && channel) summary.prepend(node("span", channel));
    row.append(button, summary);
    list.append(row);
  }
}

function reactionControls(threadId, message, pickerOpen = false) {
  const controls = node("div");
  controls.className = "message-reactions";
  renderedReactions.set(message, controls);
  const reactions = new Map((message.reactions || []).map(reaction => [reaction.emoji, reaction]));
  const path = "/threads/" + encodeURIComponent(threadId) + "/messages/" +
    encodeURIComponent(message.id) + "/reactions";

  function reactionButton(emoji, showCount = false) {
    const name = emoji === "party"
      ? "Celebrate"
      : emoji.replaceAll("_", " ").replace(/^./, letter => letter.toUpperCase());
    const glyph = reactionChoices.get(emoji) || emoji;
    const display = /^\p{Emoji}$/u.test(glyph) && !/^\p{Emoji_Presentation}$/u.test(glyph)
      ? glyph + "\uFE0F"
      : glyph;
    const reaction = reactions.get(emoji);
    const selected = Boolean(reaction?.viewerReacted);
    const button = node("button", showCount ? display + " " + reaction.count : display);
    button.type = "button";
    button.dataset.emoji = emoji;
    button.setAttribute("aria-pressed", String(selected));
    if (showCount) {
      const count = reaction.count;
      button.className = "reaction-count";
      button.setAttribute("aria-label", name + ", " + count + (count === 1 ? " reaction" : " reactions"));
    } else {
      button.setAttribute("aria-label", name);
      button.title = name;
    }
    button.addEventListener("click", () => operate(async () => {
      const hadFocus = document.activeElement === button;
      button.disabled = true;
      try {
        const updated = await write(button, path, {emoji, remove: selected});
        const restoreFocus = hadFocus &&
          (document.activeElement === document.body || controls.contains(document.activeElement));
        updateReactions(threadId, message, updated.reactions, {
          keepPicker: false,
          focusEmoji: restoreFocus ? emoji : undefined,
        });
      } finally {
        button.disabled = false;
        if (button.isConnected && hadFocus && document.activeElement === document.body) button.focus();
      }
    }));
    return button;
  }

  for (const emoji of reactions.keys()) controls.append(reactionButton(emoji, true));

  const picker = node("details");
  picker.className = "reaction-picker";
  const choices = node("div");
  choices.className = "reaction-options";
  function populatePicker() {
    if (!picker.open || choices.childElementCount) return;
    for (const emoji of reactionChoices.keys()) choices.append(reactionButton(emoji));
  }
  picker.addEventListener("toggle", populatePicker);
  picker.append(node("summary", "Add reaction"), choices);
  picker.open = pickerOpen;
  populatePicker();
  controls.append(picker);
  return controls;
}

function updateReactions(threadId, message, reactions, {keepPicker = true, focusEmoji} = {}) {
  message.reactions = reactions;
  const previous = renderedReactions.get(message);
  if (!previous) return;

  const active = document.activeElement;
  const hadFocus = previous.contains(active);
  const pickerOpen = keepPicker && previous.querySelector(".reaction-picker").open;
  const next = reactionControls(threadId, message, pickerOpen);
  previous.replaceWith(next);
  if (hadFocus || focusEmoji !== undefined) {
    const matchingGroup = pickerOpen && active.closest(".reaction-options")
      ? ".reaction-options button" : ".reaction-count";
    const emoji = focusEmoji ?? active.dataset.emoji;
    const equivalent = Array.from(next.querySelectorAll(matchingGroup))
      .find(button => button.dataset.emoji === emoji);
    (equivalent || next.querySelector(".reaction-picker summary")).focus();
  }
}

async function refreshThreadReactions(thread, signal) {
  const path = "/threads/" + encodeURIComponent(thread.threadId);
  while (!signal.aborted) {
    if (operation) {
      await operation.catch(() => {});
      continue;
    }
    const version = operationVersion;
    const updated = await request(path, "GET", undefined, signal);
    if (signal.aborted) return;
    if (version !== operationVersion) continue;

    const reactions = new Map((updated.messages || []).map(message => [message.id, message.reactions || []]));
    for (const message of thread.messages || []) {
      const next = reactions.get(message.id);
      if (next && JSON.stringify(next) !== JSON.stringify(message.reactions || [])) {
        updateReactions(thread.threadId, message, next);
      }
    }
    return;
  }
}

async function watchEvents(filter, refresh, signal) {
  while (!signal.aborted) {
    try {
      const response = await boardResponse("/events:tail", "POST", {filter}, signal);
      const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
      try {
        // The server opens the tail before responding. Catch up on changes since the last view.
        await refresh(signal);
        let pending = "";
        while (!signal.aborted) {
          const {done, value} = await reader.read();
          if (done) break;
          const lines = (pending + value).split("\n");
          pending = lines.pop();
          const events = lines.map(line => JSON.parse(line));
          if (events.some(event => event.error)) break;
          if (events.length) await refresh(signal, events);
        }
      } finally {
        await reader.cancel().catch(() => {});
      }
    } catch {
      // Reopening the tail also refreshes changes missed while disconnected.
    }
    if (!signal.aborted) await new Promise(resolve => setTimeout(resolve, 1000));
  }
}

function startReactionFeed() {
  reactionFeed?.abort();
  if (!currentThread) return;
  const thread = currentThread;
  reactionFeed = new AbortController();
  void watchEvents(
    {threadId: thread.threadId, kinds: ["reaction.added", "reaction.removed"]},
    signal => refreshThreadReactions(thread, signal),
    reactionFeed.signal,
  );
}

function renderActivity() {
  const list = byId("threads");
  const active = list.contains(document.activeElement) ? document.activeElement.dataset.message : null;
  list.replaceChildren();
  byId("search-label").textContent = "Search activity";
  byId("thread-list-title").textContent = "Recent activity";
  byId("clear-search").hidden = !searchFilters;
  const seen = new Set();
  for (const {message, threadId, channel} of activityEvents.slice().reverse()) {
    if (!message || !threadId || seen.has(message.id)) continue;
    seen.add(message.id);
    if (!message.content) continue;

    const row = node("li");
    const excerpt = message.content.markdown?.trim().split("\n")[0] || "Message";
    const button = node("button", excerpt);
    button.type = "button";
    button.dataset.message = message.id;
    if (threadId === currentThread?.threadId) button.setAttribute("aria-current", "true");
    button.addEventListener("click", () => operate(() => openThread(threadId)));
    const context = node("small", [channel, message.author].filter(Boolean).join(" · "));
    row.append(button, context);
    list.append(row);
    if (message.id === active) button.focus({preventScroll: true});
  }
  const empty = byId("no-threads");
  empty.textContent = searchFilters ? "No matching activity." : "No recent activity.";
  empty.hidden = list.childElementCount !== 0;
}

async function loadActivity(filters, signal) {
  const filter = {...activityFilter};
  const messageFilter = {};
  if (filters?.channel) filter.channel = filters.channel;
  if (filters?.text) messageFilter.text = filters.text;
  if (filters?.labels.length) messageFilter.label = filters.labels;
  const {events = []} = await request("/events:read", "POST", {
    recent: true, limit: activityLimit, filter, messageFilter,
  }, signal);
  return events;
}

async function refreshActivity(signal) {
  const generation = activityGeneration;
  const next = await loadActivity(searchFilters, signal);
  if (!signal.aborted && activityMode && generation === activityGeneration &&
      JSON.stringify(next) !== JSON.stringify(activityEvents)) {
    activityEvents = next;
    renderActivity();
  }
}

function updateNotificationButton() {
  const notifications = window.Notification;
  enableNotifications.hidden = !session?.viewerActor ||
    typeof notifications?.requestPermission !== "function" || notifications.permission !== "default";
}

function notifyMentions(events) {
  const notifications = window.Notification;
  const viewer = session.viewerActor;
  if (!viewer || notifications?.permission !== "granted") return;

  for (const event of events) {
    const {kind, message, threadId, channel} = event;
    const permission = event.permission || event.task?.permission || message?.permission;
    const permissionKey = permission?.requestId
      ? JSON.stringify(["permission", threadId, permission.epoch, permission.requestId])
      : null;
    if (kind === "task.permission_requested" && threadId && permissionKey && !notifiedMessages.has(permissionKey)) {
      try {
        const notification = new notifications("Agent permission requested", {
          body: "A supervised task is waiting for a reviewer decision.",
          tag: `board:${encodeURIComponent(session.board)}:permission:${encodeURIComponent(threadId)}`,
        });
        notifiedMessages.add(permissionKey);
        if (notifiedMessages.size > 256) notifiedMessages.delete(notifiedMessages.values().next().value);
        const receivingSession = session;
        notification.onclick = async () => {
          notification.close();
          window.focus();
          while (operation) await operation.catch(() => {});
          if (session === receivingSession) await operate(() => openThread(threadId));
        };
      } catch {
        // Browser notification support does not affect live Board updates.
      }
      continue;
    }
    if (kind !== "message.posted" || !threadId || !channel || !message?.id || !message.content ||
        message.author === viewer || !message.mentions?.includes(viewer) || notifiedMessages.has(message.id)) continue;
    try {
      const notification = new notifications(`${message.author} in #${channel}`, {
        body: message.content.markdown?.split("\n", 1)[0] || "",
        tag: `board:${encodeURIComponent(session.board)}:${encodeURIComponent(message.id)}`,
      });
      notifiedMessages.add(message.id);
      if (notifiedMessages.size > 256) notifiedMessages.delete(notifiedMessages.values().next().value);
      const receivingSession = session;
      notification.onclick = async () => {
        notification.close();
        window.focus();
        while (operation) await operation.catch(() => {});
        if (session === receivingSession) await operate(() => openThread(threadId, message.id));
      };
    } catch {
      // Browser notification support does not affect live Board updates.
    }
  }
}

async function refreshWorkspace(signal, events) {
  if (events && !signal.aborted) notifyMentions(events);
  if (!events || events.some(event => newChannelEvents.includes(event.kind))) {
    const board = await request("?includeActivity=true", "GET", undefined, signal);
    if (signal.aborted) return;
    updateChannelActivity(board);
    markCurrentChannelRead();
    channelRows();
  }
  if (operation) await operation.catch(() => {});
  if (!signal.aborted && activityMode) await refreshActivity(signal);
  if (signal.aborted) return;
  if (taskView && (!events || events.some(event => taskEvents.includes(event.kind) ||
      (event.message?.id === event.threadId && ["message.edited", "message.deleted", "labels.changed"].includes(event.kind))))) {
    await refreshTasks(signal);
  }
  if (!events || events.some(event => event.threadId === currentThread?.threadId && taskEvents.includes(event.kind))) {
    await refreshTaskDetails(signal);
  }
}

function startWorkspaceFeed() {
  workspaceFeed?.abort();
  workspaceFeed = new AbortController();
  void watchEvents(workspaceFilter, refreshWorkspace, workspaceFeed.signal);
}

function leaveActivity() {
  activityMode = false;
}

async function selectActivity(filters = null) {
  activityEvents = await loadActivity(filters);
  activityGeneration += 1;
  activityMode = true;
  taskView = undefined;
  setSearch(filters);
  channelRows();
  threadRows([]);
  updateLocation();
}

function taskFiltersFrom(query = new URLSearchParams()) {
  const state = query.get("taskState");
  const options = Array.from(taskFilters.elements.state.options);
  return {
    state: options.some(option => option.value === state) ? state : "open",
    channel: query.get("taskChannel") || "",
    owner: query.get("taskOwner") || "",
    assignee: query.get("taskAssignee") || "",
    labels: query.getAll("taskLabel"),
  };
}

function stateName(state) {
  if (state === "created") return "Waiting";
  return state ? state[0].toUpperCase() + state.slice(1) : "Unknown";
}

async function listTasks(filters, after, signal) {
  const query = new URLSearchParams({state: filters.state, limit: "50"});
  for (const name of ["channel", "owner", "assignee"]) {
    if (filters[name]) query.set(name, filters[name]);
  }
  for (const label of filters.labels) query.append("label", label);
  if (after) query.set("after", after);
  return request("/tasks?" + query, "GET", undefined, signal);
}

function renderTasks() {
  byId("thread-list-title").textContent = "Tasks";
  byId("clear-search").hidden = true;
  moreTasks.hidden = !taskView.next;
  const list = byId("threads");
  const active = list.contains(document.activeElement) ? document.activeElement.dataset.thread : null;
  list.replaceChildren();
  const empty = byId("no-threads");
  empty.textContent = "No matching tasks.";
  empty.hidden = taskView.rows.length !== 0;
  for (const {threadId, channel, root, task, owner} of taskView.rows) {
    const row = node("li");
    const name = root?.content?.markdown?.trim().split("\n")[0] || "Task";
    const button = node("button", name);
    button.type = "button";
    button.dataset.thread = threadId;
    if (threadId === currentThread?.threadId) button.setAttribute("aria-current", "true");
    button.addEventListener("click", () => operate(() => openThread(threadId)));
    const details = [channel, stateName(task.state), owner && "Owner " + owner, task.assignee && "Assigned to " + task.assignee];
    row.append(button, node("small", details.filter(Boolean).join(" · ")));
    list.append(row);
    if (threadId === active) button.focus({preventScroll: true});
  }
}

async function selectTasks(filters = taskFiltersFrom()) {
  const {tasks = [], next} = await listTasks(filters);
  const startingTasks = !taskView;
  leaveActivity();
  setSearch(null);
  taskView = {filters, rows: tasks, next, pages: 1};
  const hasDraft = ["markdown", "labels", "needs", "assignee"].some(name => post.elements[name].value.trim());
  if (startingTasks && !hasDraft && filters.channel && !filters.channel.endsWith("/")) {
    post.elements.channel.value = filters.channel;
  }
  for (const name of ["state", "channel", "owner", "assignee"]) {
    taskFilters.elements[name].value = filters[name];
  }
  taskFilters.elements.labels.value = filters.labels.join("\n");
  channelRows();
  threadRows([]);
  updateLocation();
}

async function refreshTasks(signal) {
  const previous = taskView;
  const rows = [];
  let next;
  for (let page = 0; page < previous.pages; page += 1) {
    const result = await listTasks(previous.filters, next, signal);
    rows.push(...(result.tasks || []));
    next = result.next;
    if (!next) break;
  }
  if (signal.aborted || taskView !== previous) return;
  if (next !== previous.next || JSON.stringify(rows) !== JSON.stringify(previous.rows)) {
    taskView = {...previous, rows, next};
    renderTasks();
  }
}

function renderTaskDetails(task) {
  byId("task-details").hidden = !task;
  renderTaskEditors();
  renderTaskLease();
  renderTaskPermission();
  renderTaskMetadata(task);
}

function hasLiveLease(task) {
  return task?.state === "claimed" && Number(task.lease?.expiresAtMs) > Date.now();
}

function runReference(value) {
  let url;
  try { url = new URL(value); } catch { return value; }
  if (url.protocol !== "https:" || url.username || url.password) return value;
  const link = node("a", url.href);
  link.href = url.href;
  link.target = "_blank";
  link.rel = "noopener noreferrer";
  return link;
}

function renderTaskMetadata(task) {
  terminal.update(session?.board, hasLiveLease(task) ? currentThread : undefined);
  const metadata = byId("task-metadata");
  metadata.replaceChildren();
  if (!task) return;

  const fields = [
    ["State", stateName(task.state)],
    ["Assignee", task.assignee],
    ["Dependencies", task.needs?.join(", ")],
    ["Lease holder", task.lease?.holder],
    ["Lease expires", task.lease?.expiresAtMs && new Date(Number(task.lease.expiresAtMs)).toLocaleString()],
    ["Recorded agent session", task.session],
    ["Reason", task.reason],
  ];
  if (task.permission?.responseCancelled) {
    fields.push(["Permission", "Canceled for " + task.permission.toolCall]);
  } else if (task.permission?.responseOptionId) {
    const {options, responseOptionId, toolCall} = task.permission;
    const answer = options?.find(option => option.optionId === responseOptionId);
    const decision = answer ? permissionChoice(answer) : node("span", responseOptionId);
    decision.append(" for " + toolCall);
    fields.push(["Permission", decision]);
  }
  if (task.liveRun && hasLiveLease(task)) {
    fields.push(
      ["Checkout", task.liveRun.checkout],
      ["Machine", task.liveRun.machine],
      ["Agent", task.liveRun.agent],
      ["Liveness", pendingPermission(task) ? "Waiting for permission" : task.liveRun.liveness],
      ["Terminal", runReference(task.liveRun.terminal)],
      ["Diff", runReference(task.liveRun.diff)],
      ["Result", runReference(task.liveRun.result)],
    );
  } else if (task.session) {
    fields.push(["Liveness", "Recorded session only"]);
  }
  for (const [name, value] of fields) {
    if (!value) continue;
    const detail = node("dd");
    detail.append(value);
    metadata.append(node("dt", name), detail);
  }
}

function pendingPermission(task) {
  const permission = task?.permission;
  if (!permission?.requestId || !(Number(permission.expiresAtMs) > Date.now()) ||
      permission.responseOptionId || permission.responseCancelled ||
      !hasLiveLease(task) || permission.epoch !== task.lease.epoch || permission.session !== task.session) return null;
  return permission;
}

function permissionChoice(option) {
  const scope = permissionScopes.get(option.kind) || "Unknown scope";
  const choice = node("span");
  choice.append(node("strong", scope));
  const label = option.label || option.optionId;
  if (label !== scope) choice.append(" · ", node("bdi", label));
  return choice;
}

function canChoosePermission(option) {
  return option.kind === "reject_once" || option.kind === "reject_always" || permissionVerified.checked;
}

permissionVerified.addEventListener("change", renderTaskPermission);

function renderTaskPermission() {
  const section = byId("task-permission-controls");
  const options = byId("task-permission-options");
  const permission = pendingPermission(currentThread?.task);
  const access = currentThread?.taskAccess || {};
  const request = permission && JSON.stringify([session.board, currentThread.threadId, permission.epoch,
    permission.session, permission.toolCall, permission.requestId]);
  if (!access.canAnswerPermission || request !== verificationRequest) permissionVerified.checked = false;
  verificationRequest = request;
  permissionVerified.disabled = !access.canAnswerPermission;
  options.replaceChildren();
  section.hidden = !permission;
  if (!permission) return;
  byId("task-permission-summary").textContent =
    `Session ${permission.session} is waiting on tool call ${permission.toolCall} until ${new Date(Number(permission.expiresAtMs)).toLocaleTimeString()}.`;
  byId("task-permission-operation").textContent = permission.operation?.trim()
    ? "Partial summary from the agent:\n" + permission.operation
    : "Operation details unavailable.";
  for (const option of permission.options || []) {
    const button = node("button");
    button.append(permissionChoice(option));
    button.type = "button";
    button.disabled = !access.canAnswerPermission || !canChoosePermission(option);
    button.addEventListener("click", () => operate(() => answerTaskPermission(permission, option)));
    options.append(button);
  }
  const cancel = byId("task-permission-cancel");
  cancel.disabled = !access.canAnswerPermission;
  cancel.onclick = () => operate(() => answerTaskPermission(permission, null));
}

async function answerTaskPermission(permission, option) {
  const thread = currentThread;
  if (permission !== pendingPermission(thread?.task) || !thread?.taskAccess?.canAnswerPermission) return;
  if (option && !canChoosePermission(option)) return;
  const cancelled = option === null;
  const action = {
    answerPermission: {
      requestId: permission.requestId,
      epoch: permission.epoch,
      session: permission.session,
      toolCall: permission.toolCall,
      optionId: option?.optionId || "",
      cancelled,
    },
  };
  const ownerKey = JSON.stringify([session.board, thread.threadId, action.answerPermission]);
  let owner = permissionWriteOwners.get(ownerKey);
  if (!owner) {
    owner = {};
    permissionWriteOwners.set(ownerKey, owner);
    if (permissionWriteOwners.size > 256) permissionWriteOwners.delete(permissionWriteOwners.keys().next().value);
  }
  await write(owner, "/threads/" + encodeURIComponent(thread.threadId) + "/task:change", action);
  permissionWriteOwners.delete(ownerKey);
  await refreshTaskDetails(workspaceFeed.signal);
  notice(cancelled ? "Cancellation recorded by Board." : "Decision recorded by Board. Delivery to the agent is unconfirmed.");
}

function taskEditDraft(kind) {
  const key = currentThread.threadId + ":" + kind;
  let draft = taskEditDrafts.get(key);
  if (!draft) {
    draft = {};
    taskEditDrafts.set(key, draft);
  }
  return draft;
}

function renderTaskEditors() {
  const task = currentThread?.task;
  const access = currentThread?.taskAccess || {};
  byId("task-edit-controls").hidden = !task || !(access.canAssign || access.canEditNeeds);
  for (const kind of ["assignment", "needs"]) {
    const allowed = task && (kind === "assignment" ? access.canAssign : access.canEditNeeds);
    const draft = taskEditDrafts.get(currentThread?.threadId + ":" + kind);
    const form = byId("task-" + kind + "-form");
    byId("task-edit-" + kind).hidden = !allowed || Boolean(draft?.open);
    form.hidden = !allowed || !draft?.open;
    if (draft?.open && form.elements.value.value !== draft.value) form.elements.value.value = draft.value;
    for (const control of form.querySelectorAll("input, button")) control.disabled = Boolean(draft?.busy);
  }
  byId("task-unassign").hidden = !task?.assignee || !access.canAssign || Boolean(taskEditDrafts.get(currentThread?.threadId + ":assignment")?.open);
}

async function saveTaskEdit(kind, value) {
  const thread = currentThread;
  if (!thread?.task) return;
  const draft = taskEditDraft(kind);
  draft.value = value;
  draft.open = true;
  const assignee = value.trim();
  const action = kind === "assignment"
    ? {assign: {assignee: assignee || undefined}}
    : {needs: {needs: taskIds(value)}};
  const desired = kind === "assignment" ? assignee : [...action.needs.needs].sort().join(" ");
  const current = kind === "assignment" ? thread.task.assignee || "" : [...(thread.task.needs || [])].sort().join(" ");
  if ((desired === draft.original || desired === current) && !pendingWrites.has(draft)) {
    draft.open = false;
    draft.value = "";
    renderTaskEditors();
    return;
  }
  draft.busy = true;
  renderTaskEditors();
  try {
    try {
      await write(draft, "/threads/" + encodeURIComponent(thread.threadId) + "/task:change", action);
    } catch (error) {
      if (error.status >= 400 && error.status < 500) pendingWrites.delete(draft);
      await refreshTaskDetails(workspaceFeed.signal).catch(() => {});
      throw error;
    }
    draft.open = false;
    draft.value = "";
    renderTaskEditors();
    const saved = kind === "needs" ? "Dependencies saved." : assignee ? "Assignment saved." : "Task unassigned.";
    try {
      await refreshTaskDetails(workspaceFeed.signal);
      if (taskView) await refreshTasks(workspaceFeed.signal);
      notice(saved);
    } catch (error) {
      notice(saved + " Could not refresh the task. " + error.message, true);
    }
  } finally {
    draft.busy = false;
    renderTaskEditors();
  }
}

for (const kind of ["assignment", "needs"]) {
  const form = byId("task-" + kind + "-form");
  byId("task-edit-" + kind).addEventListener("click", () => {
    if (operation || !currentThread?.task) return;
    const draft = taskEditDraft(kind);
    draft.value = kind === "assignment" ? currentThread.task.assignee || "" : (currentThread.task.needs || []).join(" ");
    draft.original = kind === "assignment" ? draft.value : taskIds(draft.value).sort().join(" ");
    draft.open = true;
    renderTaskEditors();
    form.elements.value.focus();
  });
  form.elements.value.addEventListener("input", () => { taskEditDraft(kind).value = form.elements.value.value; });
  form.querySelector(".cancel").addEventListener("click", () => {
    if (operation) return;
    const draft = taskEditDraft(kind);
    draft.open = false;
    pendingWrites.delete(draft);
    renderTaskEditors();
    byId("task-edit-" + kind).focus();
  });
  submit(form, () => saveTaskEdit(kind, form.elements.value.value));
}
byId("task-unassign").addEventListener("click", () => operate(() => {
  taskEditDraft("assignment").original = currentThread.task.assignee || "";
  return saveTaskEdit("assignment", "");
}));

const taskStatusActions = {
  complete: {retry: "Retry completion", saved: "Task completed."},
  fail: {reason: "Failure reason", confirm: "Fail task", retry: "Retry failure", saved: "Task failed."},
  block: {reason: "Blocking reason", confirm: "Block task", retry: "Retry block", saved: "Task blocked."},
  unblock: {retry: "Retry unblock", saved: "Task unblocked."},
  reopen: {retry: "Retry reopen", saved: "Task reopened."},
  cancel: {confirm: "Confirm cancellation", retry: "Retry cancellation", saved: "Task canceled."},
};

function taskLeaseMatches(lease, record) {
  return lease && record?.lease && lease.holder === record.lease.holder &&
    String(lease.epoch) === String(record.lease.epoch);
}

function taskLeaseHeldHere(lease, record) {
  return taskLeaseMatches(lease, record) && Number(lease.expiresAtMs) > Date.now() &&
    lease.holder === session.viewerActor && !record.validationRequired;
}

function taskStatusAllowed(kind, thread, record) {
  const task = thread?.task;
  if (!task || record?.pending) return false;
  const access = thread.taskAccess || {};
  const heldHere = taskLeaseHeldHere(task.lease, record);
  switch (kind) {
    case "complete": return access.canComplete && heldHere;
    case "fail": return access.canManageLease && heldHere;
    case "block": return access.canBlock && (task.state !== "claimed" || heldHere);
    case "unblock": return access.canUnblock;
    case "reopen": return access.canReopen;
    case "cancel": return access.canCancel;
  }
}

function taskStatusEpoch(kind, task) {
  const usesLease = kind === "complete" || kind === "fail" || (kind === "block" && task.state === "claimed");
  return usesLease ? task.lease?.epoch : undefined;
}

const taskStatusForm = byId("task-status-form");
const taskStatusReason = byId("task-status-reason");
const taskStatusConfirm = byId("task-status-confirm");
const taskStatusDismiss = byId("task-status-dismiss");

function renderTaskStatus() {
  const thread = currentThread;
  const record = taskLeaseRecords.get(thread?.threadId);
  let draft = taskStatusDrafts.get(thread?.threadId);
  if (draft && !draft.action && (!taskStatusAllowed(draft.kind, thread, record) ||
      draft.epoch !== taskStatusEpoch(draft.kind, thread.task))) {
    taskStatusDrafts.delete(thread.threadId);
    draft = undefined;
  }
  let visible = Boolean(draft);
  for (const kind of Object.keys(taskStatusActions)) {
    const button = byId("task-" + kind);
    button.hidden = Boolean(draft) || !taskStatusAllowed(kind, thread, record);
    visible ||= !button.hidden;
  }
  byId("task-status-controls").hidden = !visible;
  taskStatusForm.hidden = !draft;
  if (!draft) return;

  const action = taskStatusActions[draft.kind];
  const reason = taskStatusForm.elements.reason;
  taskStatusReason.hidden = !action.reason;
  taskStatusReason.querySelector("span").textContent = action.reason || "";
  reason.required = Boolean(action.reason);
  reason.disabled = Boolean(draft.action);
  if (reason.value !== draft.reason) reason.value = draft.reason;
  taskStatusConfirm.textContent = draft.action ? action.retry : action.confirm;
  taskStatusConfirm.disabled = Boolean(draft.busy);
  taskStatusDismiss.disabled = Boolean(draft.busy);
  taskStatusDismiss.textContent = draft.action ? "Dismiss" : "Back";
}

async function changeTaskStatus() {
  const thread = currentThread;
  const draft = taskStatusDrafts.get(thread?.threadId);
  if (!draft) return;
  if (!draft.action) {
    const record = taskLeaseRecords.get(thread.threadId);
    if (!taskStatusAllowed(draft.kind, thread, record) ||
        draft.epoch !== taskStatusEpoch(draft.kind, thread.task)) {
      taskStatusDrafts.delete(thread.threadId);
      renderTaskStatus();
      throw Error("The task changed. Choose an available action.");
    }
    if (taskStatusActions[draft.kind].reason && !draft.reason.trim()) throw Error("Enter a reason.");
    const input = {};
    if (taskStatusActions[draft.kind].reason) input.reason = draft.reason;
    if (draft.epoch !== undefined) input.epoch = draft.epoch;
    draft.action = {[draft.kind]: input};
  }

  draft.busy = true;
  renderTaskLease();
  try {
    try {
      await write(draft, "/threads/" + encodeURIComponent(thread.threadId) + "/task:change", draft.action);
    } catch (error) {
      if (error.status >= 400 && error.status < 500) {
        delete draft.action;
        pendingWrites.delete(draft);
        if (!taskStatusActions[draft.kind].confirm) taskStatusDrafts.delete(thread.threadId);
      }
      await refreshTaskDetails(workspaceFeed.signal).catch(() => {});
      throw error;
    }
    taskStatusDrafts.delete(thread.threadId);
    const saved = taskStatusActions[draft.kind].saved;
    try {
      await refreshTaskDetails(workspaceFeed.signal);
      if (taskView) await refreshTasks(workspaceFeed.signal);
      notice(saved);
    } catch (error) {
      notice(saved + " Could not refresh the task. " + error.message, true);
    }
  } finally {
    draft.busy = false;
    renderTaskLease();
  }
}

for (const [kind, action] of Object.entries(taskStatusActions)) {
  byId("task-" + kind).addEventListener("click", () => {
    const thread = currentThread;
    const record = taskLeaseRecords.get(thread?.threadId);
    if (operation || !taskStatusAllowed(kind, thread, record)) return;
    const epoch = taskStatusEpoch(kind, thread.task);
    taskStatusDrafts.set(thread.threadId, {kind, epoch, reason: ""});
    if (action.confirm) {
      renderTaskStatus();
      (action.reason ? taskStatusForm.elements.reason : taskStatusConfirm).focus();
    } else {
      void operate(changeTaskStatus);
    }
  });
}
taskStatusForm.elements.reason.addEventListener("input", () => {
  const draft = taskStatusDrafts.get(currentThread?.threadId);
  if (draft) draft.reason = taskStatusForm.elements.reason.value;
});
taskStatusDismiss.addEventListener("click", () => {
  const draft = taskStatusDrafts.get(currentThread?.threadId);
  if (operation || !draft) return;
  taskStatusDrafts.delete(currentThread.threadId);
  pendingWrites.delete(draft);
  renderTaskLease();
  const previous = byId("task-" + draft.kind);
  if (!previous.hidden) previous.focus();
});
submit(taskStatusForm, changeTaskStatus);

function renderTaskLease() {
  clearTimeout(taskLeaseTimer);
  const controls = byId("task-lease-controls");
  const task = currentThread?.task;
  const access = currentThread?.taskAccess || {};
  const record = taskLeaseRecords.get(currentThread?.threadId);
  const lease = task?.lease;
  const matches = taskLeaseMatches(lease, record);
  if (record?.lease) {
    if (matches) record.observed = true;
    else if (record.observed || (lease && BigInt(lease.epoch) > BigInt(record.lease.epoch))) {
      delete record.lease;
      delete record.observed;
    }
  }
  const active = lease && Number(lease.expiresAtMs) > Date.now();
  const heldHere = taskLeaseHeldHere(lease, record);
  const pending = record?.pending;
  const claim = byId("task-claim");
  const renew = byId("task-renew");
  const release = byId("task-release");
  claim.hidden = pending ? pending.kind !== "claim" : !access.canClaim || Boolean(record?.validationRequired);
  renew.hidden = pending ? pending.kind !== "renew" : !(heldHere && access.canManageLease);
  release.hidden = pending ? pending.kind !== "release" : !(heldHere && access.canManageLease);
  claim.textContent = pending?.kind === "claim" ? "Retry claim" : "Claim task";
  renew.textContent = pending?.kind === "renew" ? "Retry renew" : "Renew lease";
  release.textContent = pending?.kind === "release" ? "Retry release" : "Release task";
  const statusPending = taskStatusDrafts.get(currentThread?.threadId)?.action;
  for (const button of [claim, renew, release]) button.disabled = Boolean(record?.busy || statusPending);
  byId("task-lease-duration").hidden = claim.hidden && renew.hidden;
  controls.hidden = !task || (!lease && claim.hidden && renew.hidden && release.hidden);
  let status = "";
  if (pending?.kind === "claim") status = "Claim acknowledgement pending.";
  else if (lease && !active) status = "Lease expired.";
  else if (heldHere) status = "Claimed in this tab.";
  else if (active) status = lease.holder === session.viewerActor ? "Claimed in another tab." : "Claimed by " + lease.holder + ".";
  byId("task-lease-status").textContent = status;
  renderTaskStatus();
  if (active) {
    const thread = currentThread;
    const deadline = Math.min(Number(lease.expiresAtMs), Number(pendingPermission(task)?.expiresAtMs ?? Infinity));
    taskLeaseTimer = setTimeout(() => {
      if (currentThread !== thread) return;
      renderTaskLease();
      renderTaskMetadata(thread.task);
      renderTaskPermission();
      void refreshTaskDetails(workspaceFeed?.signal).catch(error => notice(error.message, true));
    }, Math.min(deadline - Date.now() + 25, 2147483647));
  }
}

async function changeTaskLease(kind) {
  const thread = currentThread;
  if (!thread?.task) return;
  let record = taskLeaseRecords.get(thread.threadId);
  if (!record) {
    record = {};
    taskLeaseRecords.set(thread.threadId, record);
  }
  if (!record.pending || record.pending.kind !== kind) {
    const duration = byId("task-lease-duration").querySelector("input");
    const leaseMs = duration.valueAsNumber * 1000;
    if (kind !== "release" && (!duration.reportValidity() || !Number.isSafeInteger(leaseMs) || leaseMs <= 0)) {
      throw Error("Enter a positive lease duration in whole seconds.");
    }
    if (kind !== "claim" && !record.lease) throw Error("This tab holds no task lease.");
    const value = kind === "claim" ? {leaseMs} : {epoch: record.lease.epoch};
    if (kind === "renew") value.leaseMs = leaseMs;
    record.pending = {kind, action: {[kind]: value}};
  }
  record.busy = true;
  renderTaskLease();
  try {
    let receipt;
    try {
      receipt = await write(record, "/threads/" + encodeURIComponent(thread.threadId) + "/task:change", record.pending.action);
    } catch (error) {
      if (error.status >= 400 && error.status < 500) {
        delete record.pending;
        pendingWrites.delete(record);
        record.validationRequired = true;
      }
      await refreshTaskDetails(workspaceFeed.signal).catch(() => {});
      throw error;
    }
    delete record.pending;
    if (kind === "release") {
      delete record.lease;
      delete record.observed;
    } else {
      record.lease = receipt.lease;
      record.observed = false;
    }
    const saved = {claim: "Task claimed.", renew: "Lease renewed.", release: "Task released."}[kind];
    try {
      await refreshTaskDetails(workspaceFeed.signal);
      if (taskView) await refreshTasks(workspaceFeed.signal);
      notice(saved);
    } catch (error) {
      notice(saved + " Could not refresh the task. " + error.message, true);
    }
  } finally {
    record.busy = false;
    renderTaskLease();
  }
}

for (const kind of ["claim", "renew", "release"]) {
  byId("task-" + kind).addEventListener("click", () => operate(() => changeTaskLease(kind)));
}

async function refreshTaskDetails(signal = new AbortController().signal) {
  const thread = currentThread;
  if (!thread) return;
  const version = operationVersion;
  const updated = await request("/threads/" + encodeURIComponent(thread.threadId) + "?includeTaskAccess=true", "GET", undefined, signal);
  if (signal.aborted || currentThread !== thread || version !== operationVersion) return;
  thread.task = updated.task;
  thread.taskAccess = updated.taskAccess;
  const record = taskLeaseRecords.get(thread.threadId);
  if (record) delete record.validationRequired;
  renderTaskDetails(thread.task);
}

const composerFiles = new WeakMap();
const mediaTypes = new Set([
  "image/png", "image/jpeg", "image/gif", "image/webp", "image/avif", "video/mp4", "video/webm",
]);
let mediaPreviews;

function hasComposerFiles(form) {
  return composerFiles.get(form)?.length > 0;
}

function clearComposerFiles(form) {
  composerFiles.delete(form);
  form.elements.files.value = "";
  renderComposerFiles(form);
}

function renderComposerFiles(form) {
  const list = form.querySelector(".composer-files");
  const files = composerFiles.get(form) || [];
  list.replaceChildren();
  list.hidden = files.length === 0;
  for (const entry of files) {
    const item = node("li");
    const name = node("span", entry.file.name);
    const remove = node("button", "Remove");
    remove.type = "button";
    remove.setAttribute("aria-label", "Remove " + entry.file.name);
    remove.addEventListener("click", () => {
      if (operation) return;
      composerFiles.set(form, files.filter(file => file !== entry));
      renderComposerFiles(form);
      form.elements.files.focus();
    });
    item.append(name, remove);
    list.append(item);
  }
}

function addComposerFiles(form, incoming) {
  if (operation) return;
  const files = composerFiles.get(form) || [];
  for (const file of incoming) {
    if (!file.size || file.size > 4 * 1024 * 1024) {
      notice(file.name + " must be between 1 byte and 4 MB.", true);
      continue;
    }
    if (files.length === 10) {
      notice("A message can include up to 10 attachments.", true);
      break;
    }
    files.push({file});
  }
  composerFiles.set(form, files);
  renderComposerFiles(form);
}

for (const form of [post, reply]) {
  const picker = form.elements.files;
  picker.addEventListener("change", () => {
    addComposerFiles(form, picker.files);
    picker.value = "";
  });
  form.addEventListener("paste", event => {
    const files = event.clipboardData?.files;
    if (!files?.length) return;
    event.preventDefault();
    addComposerFiles(form, files);
  });
  form.addEventListener("reset", () => clearComposerFiles(form));
}

async function attachmentResponse(suffix, {method = "GET", file, signal} = {}) {
  const headers = {};
  if (file) {
    headers["Content-Type"] = file.type || "application/octet-stream";
    headers["X-Board-Filename"] = encodeURIComponent(file.name);
  }
  const response = await sessionFetch(session.base + "/attachments" + suffix, {method, headers, signal, body: file});
  if (!response.ok) {
    const error = await response.json().catch(() => ({}));
    throw Error(error.error?.message || error.message || "Attachment request failed (" + response.status + ").");
  }
  return response;
}

async function uploadComposerFiles(form) {
  const files = composerFiles.get(form) || [];
  for (const entry of files) {
    if (entry.id) continue;
    const response = await attachmentResponse("", {method: "POST", file: entry.file});
    const {attachment} = await response.json();
    entry.id = attachment.id;
  }
  return files.map(entry => entry.id);
}

async function writeComposer(form, path, action) {
  const attachmentIds = await uploadComposerFiles(form);
  if (attachmentIds.length) {
    const message = action.post || action.reply || action.create.post;
    message.content.attachmentIds = attachmentIds;
  }
  return write(form, path, action);
}

function clearMediaPreviews() {
  if (!mediaPreviews) return;
  mediaPreviews.controller.abort();
  for (const url of mediaPreviews.urls) URL.revokeObjectURL(url);
  mediaPreviews = undefined;
}

async function previewFile(container, file, previews) {
  try {
    const response = await attachmentResponse("/" + encodeURIComponent(file.id), {signal: previews.controller.signal});
    const blob = await response.blob();
    if (previews.controller.signal.aborted || blob.type !== file.mediaType) return;
    const media = node(blob.type.startsWith("image/") ? "img" : "video");
    if (media.tagName === "IMG") media.alt = file.name;
    else {
      media.controls = true;
      media.preload = "metadata";
      media.setAttribute("aria-label", file.name);
    }
    media.src = URL.createObjectURL(blob);
    previews.urls.push(media.src);
    container.prepend(media);
  } catch {}
}

function renderAttachments(files) {
  const list = node("ul");
  list.className = "message-files";
  list.setAttribute("aria-label", "Attachments");
  for (const file of files) {
    const item = node("li");
    const download = node("button", file.name);
    download.type = "button";
    download.setAttribute("aria-label", "Download " + file.name);
    download.addEventListener("click", () => operate(async () => {
      const response = await attachmentResponse("/" + encodeURIComponent(file.id));
      const url = URL.createObjectURL(await response.blob());
      const link = node("a");
      link.href = url;
      link.download = file.name;
      link.click();
      setTimeout(() => URL.revokeObjectURL(url), 10000);
    }));
    item.append(download);
    list.append(item);
    if (mediaTypes.has(file.mediaType)) {
      mediaPreviews ||= {controller: new AbortController(), urls: []};
      void previewFile(item, file, mediaPreviews);
    }
  }
  return list;
}

function renderMessageContent(body, content) {
  body.replaceChildren();
  if (content.markdown) body.append(renderMarkdown(content.markdown));
  for (const block of content.blocks || []) {
    const details = node("details");
    details.append(node("summary", block.schema), node("pre", JSON.stringify(block.data, null, 2)));
    body.append(details);
  }
}

function messageEditor(threadId, message, body) {
  const controls = node("div");
  controls.className = "message-editor";
  const edit = node("button", "Edit message");
  edit.type = "button";
  const form = node("form");
  form.hidden = true;
  const label = node("label", "Edit message");
  const input = node("textarea");
  input.rows = 4;
  label.append(input);
  const actions = node("div");
  actions.className = "message-editor-actions";
  const save = node("button", "Save changes");
  save.className = "primary";
  const cancel = node("button", "Cancel");
  cancel.type = "button";
  actions.append(save, cancel);
  form.append(label, actions);
  controls.append(edit, form);

  let editingRevision;
  function close() {
    form.hidden = true;
    edit.hidden = false;
    edit.focus();
  }

  edit.addEventListener("click", () => {
    if (operation) return;
    editingRevision = message.revision;
    input.value = message.content.markdown || "";
    edit.hidden = true;
    form.hidden = false;
    input.focus();
  });
  cancel.addEventListener("click", () => {
    if (!operation) close();
  });
  submit(form, async () => {
    const markdown = input.value;
    if (markdown === (message.content.markdown || "")) {
      close();
      return;
    }
    const content = {markdown, blocks: message.content.blocks};
    const path = "/threads/" + encodeURIComponent(threadId) + "/messages:write";
    const receipt = await write(form, path, {
      edit: {messageId: message.id, ifRevision: editingRevision, content},
    });
    message.content = {...message.content, markdown};
    message.revision = receipt.revision;
    renderMessageContent(body, message.content);
    close();
    try {
      if (!activityMode && !taskView) threadRows(await loadThreads(currentChannel));
      notice("Message updated.");
    } catch (error) {
      notice("Message updated. Could not refresh the thread list. " + error.message, true);
    }
  });
  return controls;
}

function messageDeletion(threadId, message) {
  const controls = node("div");
  controls.className = "message-editor";
  const open = node("button", "Delete message");
  open.type = "button";
  const form = node("form");
  form.hidden = true;
  const actions = node("div");
  actions.className = "message-editor-actions";
  const confirm = node("button", "Confirm delete");
  const cancel = node("button", "Cancel");
  cancel.type = "button";
  actions.append(confirm, cancel);
  form.append(node("p", "Delete this message from the thread?"), actions);
  controls.append(open, form);

  let revision;
  open.addEventListener("click", () => {
    if (operation) return;
    revision = message.revision;
    open.hidden = true;
    form.hidden = false;
    cancel.focus();
  });
  cancel.addEventListener("click", () => {
    if (operation) return;
    form.hidden = true;
    open.hidden = false;
    open.focus();
  });
  submit(form, async () => {
    const path = "/threads/" + encodeURIComponent(threadId) + "/messages:write";
    const receipt = await write(form, path, {delete: {messageId: message.id, ifRevision: revision}});
    delete message.content;
    message.revision = receipt.revision;
    renderThread();
    try {
      const signal = new AbortController().signal;
      if (activityMode) await refreshActivity(signal);
      else if (taskView) await refreshTasks(signal);
      else threadRows(await loadThreads(currentChannel));
      notice("Message deleted.");
    } catch (error) {
      notice("Message deleted. Could not refresh the list. " + error.message, true);
    }
  });
  return controls;
}

function renderLabelChips(list, labels, editLabel) {
  list.replaceChildren();
  list.hidden = !labels.size;
  for (const [key, value] of labels) {
    const item = node("li");
    const text = key + "=" + value;
    if (editLabel && !key.startsWith("board.")) {
      const button = node("button", text);
      button.type = "button";
      button.className = "label-chip";
      button.addEventListener("click", () => editLabel(key, button));
      item.append(button);
    } else {
      const chip = node("span", text);
      chip.className = "label-chip";
      item.append(chip);
    }
    list.append(item);
  }
}

function labelEditor(threadId, message) {
  const controls = node("div");
  controls.className = "message-editor";
  const list = node("ul");
  list.className = "label-chips";
  list.setAttribute("aria-label", "Labels");
  controls.append(list);
  const labels = new Map(Object.entries(message.labels || {}));
  if (!message.canLabel) {
    renderLabelChips(list, labels);
    controls.hidden = !labels.size;
    return controls;
  }

  const edit = node("button", "Edit labels");
  edit.type = "button";
  const form = node("form");
  form.hidden = true;
  form.setAttribute("aria-label", "Message labels");
  const keyLabel = node("label", "Label key");
  const key = node("input");
  key.required = true;
  keyLabel.append(key);
  const valueLabel = node("label", "Label value");
  const value = node("input");
  valueLabel.append(value);

  const actions = node("div");
  actions.className = "message-editor-actions";
  const save = node("button", "Save label");
  save.className = "primary";
  const remove = node("button", "Remove label");
  remove.type = "button";
  const cancel = node("button", "Cancel");
  cancel.type = "button";
  actions.append(save, remove, cancel);
  form.append(keyLabel, valueLabel, actions);
  controls.append(edit, form);

  let opener;
  function updateRemove() {
    remove.hidden = !labels.has(key.value.trim());
  }

  function open(name, button) {
    if (operation) return;
    opener = button;
    key.value = name;
    value.value = labels.get(name) ?? "";
    updateRemove();
    edit.hidden = true;
    form.hidden = false;
    (name ? value : key).focus();
  }

  function close() {
    form.hidden = true;
    edit.hidden = false;
    (opener?.isConnected ? opener : edit).focus();
  }

  async function changeLabel(unset) {
    const name = key.value.trim();
    if (!name) throw Error("Enter a label key.");
    const condition = labels.has(name) ? {equals: labels.get(name)} : {absent: {}};
    const change = unset ? {key: name, ...condition} : {key: name, ...condition, value: value.value};
    const path = "/threads/" + encodeURIComponent(threadId) + "/messages:write";
    const receipt = await write(form, path, {
      labels: {messageId: message.id, changes: [change]},
    });
    if (unset) labels.delete(name);
    else labels.set(name, change.value);
    message.labels = Object.fromEntries(labels);
    // A label-only receipt cannot verify the content at a skipped revision.
    if (BigInt(receipt.revision) === BigInt(message.revision) + 1n) {
      message.revision = receipt.revision;
    }
    renderLabelChips(list, labels, open);
    close();
    const saved = unset ? "Label removed." : "Label saved.";
    try {
      if (!activityMode && searchFilters?.labels.length) threadRows(await loadThreads(currentChannel));
      notice(saved);
    } catch (error) {
      notice(saved + " Could not refresh the thread list. " + error.message, true);
    }
  }

  renderLabelChips(list, labels, open);
  edit.addEventListener("click", () => open("", edit));
  key.addEventListener("input", updateRemove);
  cancel.addEventListener("click", () => {
    if (!operation) close();
  });
  remove.addEventListener("click", () => operate(() => changeLabel(true)));
  submit(form, () => changeLabel(false));
  return controls;
}

function externalLink(label, raw) {
  let url;
  try { url = new URL(raw); } catch { return; }
  if (url.protocol !== "https:" || url.hostname !== "app.slack.com" || url.port || url.username || url.password || url.search || url.hash ||
      !/^\/archives\/[CG][A-Z0-9]{1,31}\/p\d{7,22}$/.test(url.pathname)) return;
  const link = node("a", label);
  link.href = url.href;
  link.target = "_blank";
  link.rel = "noopener noreferrer";
  return link;
}

function renderExternalDelivery() {
  const panel = byId("external-delivery");
  panel.replaceChildren();
  panel.hidden = !currentThread;
  const statuses = document.querySelectorAll("[data-external-message]");
  for (const status of statuses) status.replaceChildren();
  if (!currentThread) return;
  const refresh = node("button", "Refresh external delivery");
  refresh.type = "button";
  refresh.addEventListener("click", () => operate(async () => {
    refresh.disabled = true;
    try {
      await refreshExternalThread(currentThread.threadId);
    } finally {
      refresh.disabled = false;
    }
  }));
  panel.append(refresh);
  if (!externalRecords || externalRecords.threadId !== currentThread.threadId) {
    panel.append(node("p", "Loading external delivery..."));
    return;
  }
  if (externalRecords.unavailable) {
    panel.append(node("p", "External delivery unavailable."));
    return;
  }
  const threadLink = externalLink("Open Slack thread", externalRecords.origin?.url);
  if (!threadLink) {
    panel.append(node("p", "No external thread linked."));
    return;
  }
  panel.append(threadLink);
  const records = new Map((externalRecords.messages || []).map(message => [message.id, message]));
  for (const status of statuses) {
    const record = records.get(status.dataset.externalMessage);
    const origin = externalLink("View in Slack", record?.originUrl);
    const copy = externalLink("View in Slack", record?.copyUrl);
    if (origin) status.append(node("p", "Imported from Slack"), origin);
    else if (copy) status.append(node("p", "Delivered"), copy);
    else status.append(node("p", "No delivery recorded"));
  }
}

function invalidateExternalRequest() {
  externalGeneration += 1;
  externalRequest?.abort();
  externalRequest = undefined;
}

async function refreshExternalThread(threadId) {
  invalidateExternalRequest();
  const generation = externalGeneration;
  const connected = session;
  const controller = new AbortController();
  externalRequest = controller;
  let records;
  try {
    records = await request("/threads/" + encodeURIComponent(threadId) + "/external", "GET", undefined, controller.signal);
  } catch {
    if (controller.signal.aborted) return;
    records = {threadId, unavailable: true};
  }
  if (controller.signal.aborted || connected !== session || generation !== externalGeneration || currentThread?.threadId !== threadId) return;
  externalRequest = undefined;
  externalRecords = records.threadId === threadId ? records : {threadId, unavailable: true};
  renderExternalDelivery();
}

function renderThread() {
  configureSchedule(reply);
  clearMediaPreviews();
  const messages = byId("messages");
  messages.replaceChildren();
  byId("no-thread").hidden = Boolean(currentThread);
  byId("thread-title").textContent = currentThread ? currentThread.channel : "Thread";
  reply.hidden = !currentThread;
  renderTaskDetails(currentThread?.task);
  if (!currentThread) {
    renderExternalDelivery();
    return;
  }

  let target;
  for (const message of currentThread.messages || []) {
    const article = node("article");
    article.className = "message";
    if (message.id === currentMessage) {
      article.tabIndex = -1;
      target = article;
    }
    article.append(node("h3", message.author));
    const content = message.content;
    if (!content) {
      article.append(node("p", "Message deleted."));
    } else {
      const body = node("div");
      renderMessageContent(body, content);
      article.append(body);
      if (content.attachments?.length) article.append(renderAttachments(content.attachments));
      article.append(labelEditor(currentThread.threadId, message));
      if (message.canEdit) {
        article.append(messageEditor(currentThread.threadId, message, body), messageDeletion(currentThread.threadId, message));
      }
      article.append(reactionControls(currentThread.threadId, message));
    }
    if (content) {
      const delivery = node("div");
      delivery.className = "external-message-status";
      delivery.dataset.externalMessage = message.id;
      article.append(delivery);
    }
    messages.append(article);
  }
  renderExternalDelivery();
  return target;
}

function labelLines(value) {
  return value.split("\n").map(line => line.trim()).filter(Boolean);
}

function composeLabels(value) {
  const labels = new Map();
  for (const line of labelLines(value)) {
    const separator = line.indexOf("=");
    const key = (separator < 0 ? line : line.slice(0, separator)).trim();
    const label = separator < 0 ? "" : line.slice(separator + 1).trim();
    if (!key) throw Error("Enter a key for every label.");
    if (labels.has(key)) throw Error("A label key can only appear once.");
    labels.set(key, label);
  }
  return Object.fromEntries(labels);
}

function taskIds(value) {
  return [...new Set(value.split(/[\s,]+/).map(id => id.replace(/^#/, "")).filter(Boolean))];
}

async function loadThreads(channel, filters = searchFilters) {
  if (!channel && !filters) return [];
  const query = new URLSearchParams();
  const scope = filters ? filters.channel : channel;
  if (scope) query.set("channel", scope);
  if (filters?.text) query.set("text", filters.text);
  for (const label of filters?.labels || []) query.append("label", label);
  const {threads = []} = await request("/threads?" + query);
  return threads;
}

function setSearch(filters) {
  searchFilters = filters;
  search.elements.text.value = filters?.text || "";
  search.elements.labels.value = filters?.labels.join("\n") || "";
  search.elements.channelOnly.checked = Boolean(filters?.channel);
}

async function selectChannel(channel, markRead = true) {
  invalidateExternalRequest();
  const threads = await loadThreads(channel, null);
  leaveActivity();
  taskView = undefined;
  setSearch(null);
  currentChannel = channel;
  currentThread = undefined;
  currentMessage = undefined;
  if (markRead) markCurrentChannelRead();
  startReactionFeed();
  reply.reset();
  post.elements.channel.value = channel;
  channelRows();
  threadRows(threads);
  renderThread();
  updateLocation();
}

async function openThread(threadId, messageId) {
  invalidateExternalRequest();
  const next = await request("/threads/" + encodeURIComponent(threadId) + "?includeTaskAccess=true");
  const threads = activityMode || taskView ? [] : await loadThreads(next.channel);
  if (currentThread?.threadId !== next.threadId) reply.reset();
  currentChannel = next.channel;
  currentThread = next;
  externalRecords = undefined;
  currentMessage = next.messages?.some(message => message.id === messageId) ? messageId : undefined;
  if (!taskView) post.elements.channel.value = next.channel;
  markCurrentChannelRead();
  channelRows();
  threadRows(threads);
  renderThread()?.focus();
  updateLocation();
  startReactionFeed();
  void refreshExternalThread(threadId);
}

async function write(owner, path, action) {
  const signature = JSON.stringify([path, action]);
  let pending = pendingWrites.get(owner);
  if (pending?.signature !== signature) {
    const key = Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, "0")).join("");
    pending = {signature, key};
    pendingWrites.set(owner, pending);
  }
  const receipt = await request(path, "POST", {...action, idempotencyKey: pending.key});
  pendingWrites.delete(owner);
  return receipt;
}

submit(credentials, async () => {
  invalidateExternalRequest();
  const board = credentials.elements.board.value.trim();
  if (!board) throw Error("Enter a board ID.");
  if (!adoptToken()) return;
  session = {
    board,
    base: "/v1/boards/" + encodeURIComponent(board),
  };
  let result;
  try {
    result = await request("?includeActivity=true");
  } catch (error) {
    session = undefined;
    throw error;
  }
  updateChannelActivity(result);
  updateNotificationButton();
  unreadStorageKey = result.viewerActor && "board.inspector.seen:" + JSON.stringify([board, result.viewerActor]);
  readActivity = storedReads() || new Map(channelActivity);
  saveReads();
  credentials.reset();
  byId("board-name").textContent = result.name;
  document.title = result.name + " · Board channels";
  byId("connect").hidden = true;
  post.hidden = true;
  workspace.hidden = false;
  byId("disconnect").hidden = false;
  try {
    await restoreDestination();
  } finally {
    post.hidden = false;
  }
  startWorkspaceFeed();
  await refreshSchedules();
});

async function restoreDestination() {
  const preferred = destination.get("channel");
  const text = destination.get("text") || "";
  const labels = destination.getAll("label");
  const activityView = destination.get("view") === "activity";
  const tasksView = destination.get("view") === "tasks";
  await selectChannel(channels.includes(preferred) ? preferred : channels[0] || "", !activityView && !tasksView && !text && !labels.length);
  const initialFilters = text || labels.length
    ? {text, labels, channel: destination.get("searchChannel") || ""}
    : null;
  if (activityView) await selectActivity(initialFilters);
  else if (tasksView) await selectTasks(taskFiltersFrom(destination));
  else setSearch(initialFilters);
  const thread = destination.get("thread");
  if (thread) await openThread(thread, destination.get("message"));
  else if (searchFilters && !activityMode) {
    threadRows(await loadThreads(currentChannel));
    updateLocation();
  }
}

submit(search, async () => {
  const text = search.elements.text.value.trim();
  const labels = labelLines(search.elements.labels.value);
  const channel = search.elements.channelOnly.checked ? currentChannel : "";
  const filters = text || labels.length ? {text, labels, channel} : null;
  if (activityMode) {
    await selectActivity(filters);
    return;
  }
  const threads = await loadThreads(currentChannel, filters);
  leaveActivity();
  setSearch(filters);
  markCurrentChannelRead();
  channelRows();
  threadRows(threads);
  updateLocation();
});

byId("clear-search").addEventListener("click", () => operate(async () => {
  if (activityMode) {
    await selectActivity();
    search.elements.text.focus();
    return;
  }
  const threads = await loadThreads(currentChannel, null);
  setSearch(null);
  markCurrentChannelRead();
  channelRows();
  threadRows(threads);
  updateLocation();
  search.elements.text.focus();
}));

function configurePost() {
  const asTask = Boolean(taskView) || post.elements.asTask.checked;
  post.querySelector("h3").textContent = asTask ? "New task" : "New message";
  byId("post-description").textContent = asTask ? "Task description" : "Message";
  byId("post-kind").hidden = Boolean(taskView);
  byId("post-task-options").hidden = !asTask;
  byId("post-delivery").hidden = asTask;
  post.elements.delivery.disabled = asTask;
  if (asTask) post.elements.delivery.value = "now";
  configureSchedule(post);
  if (asTask) post.querySelector('button:not([type="button"])').textContent = "Create task";
}

function configureSchedule(form) {
  const scheduled = form.elements.delivery.value !== "now";
  const recurring = form.elements.delivery.value === "repeat";
  form.querySelector(".schedule-timing").hidden = !scheduled;
  form.querySelector(".schedule-repeat").hidden = !recurring;
  form.elements.sendAt.disabled = !scheduled;
  form.elements.sendAt.required = scheduled;
  form.elements.repeatMinutes.disabled = !recurring;
  form.elements.repeatMinutes.required = recurring;
  form.elements.repeatTimes.disabled = !recurring;
  const label = form === post
    ? scheduled ? "Schedule message" : "Post message"
    : scheduled ? "Schedule reply" : "Send reply";
  form.querySelector('button:not([type="button"])').textContent = label;
}

function scheduleId() {
  const alphabet = "0123456789abcdefghjkmnpqrstvwxyz";
  let entropy = 0n;
  for (const byte of crypto.getRandomValues(new Uint8Array(10))) {
    entropy = (entropy << 8n) | BigInt(byte);
  }
  let value = (BigInt(Date.now()) << 80n) | entropy;
  let encoded = "";
  for (let index = 0; index < 26; index += 1) {
    encoded = alphabet[Number(value & 31n)] + encoded;
    value >>= 5n;
  }
  return "sch-" + encoded;
}

function renderSchedules() {
  const list = byId("schedule-list");
  list.replaceChildren();
  byId("schedule-empty").hidden = scheduledMessages.length !== 0;
  for (const schedule of scheduledMessages) {
    const card = node("article");
    card.className = "schedule-card";
    card.append(node("h3", schedule.spec?.content?.markdown || "Scheduled message"));
    const target = node("p", (schedule.spec?.threadId ? "Reply in " : "New thread in ") + schedule.channel);
    target.className = "schedule-target";
    card.append(target);
    const states = {STATE_PENDING: "Pending", STATE_DELIVERING: "Delivering", STATE_FINISHED: "Finished", STATE_CANCELED: "Canceled", STATE_ACCESS_REVOKED: "Access revoked"};
    card.append(node("p", states[schedule.state] || "Status unavailable"));
    const spec = schedule.spec || {};
    const attachments = spec.content?.attachments || [];
    if (attachments.length) {
      const files = node("ul");
      files.className = "message-files";
      files.setAttribute("aria-label", "Attachments");
      for (const file of attachments) files.append(node("li", file.name));
      card.append(files);
    }
    const due = Number(schedule.dueAtMs || spec.firstAtMs);
    if (Number.isFinite(due)) card.append(node("p", new Date(due).toLocaleString()));
    if (spec.everyMs) card.append(node("p", "Every " + Number(spec.everyMs) / 60_000 + " minutes" + (spec.times ? ", " + spec.times + " deliveries total" : ", until canceled")));
    if (schedule.state === "STATE_PENDING") {
      const cancel = node("button", "Cancel schedule");
      cancel.type = "button";
      cancel.addEventListener("click", () => operate(async () => {
        cancel.disabled = true;
        try {
          const updated = await request("/schedules/" + encodeURIComponent(schedule.id) + ":cancel", "POST", {});
          scheduledMessages = scheduledMessages.map(row => row.id === updated.id ? updated : row);
          renderSchedules();
          notice("Schedule canceled.");
        } finally {
          cancel.disabled = false;
        }
      }));
      card.append(cancel);
    }
    list.append(card);
  }
}

async function refreshSchedules() {
  try {
    const result = await request("/schedules?limit=500");
    scheduledMessages = result.schedules || [];
    byId("schedule-empty").textContent = "No scheduled messages.";
    renderSchedules();
  } catch {
    scheduledMessages = [];
    renderSchedules();
    byId("schedule-empty").textContent = "Scheduled messages unavailable.";
  }
}

async function scheduleComposer(form, target, content, labels) {
  const firstAtMs = new Date(form.elements.sendAt.value).getTime();
  if (!Number.isSafeInteger(firstAtMs)) throw Error("Choose a future send time.");
  const past = firstAtMs <= Date.now();
  const spec = {...target, content, labels, firstAtMs: String(firstAtMs)};
  if (form.elements.delivery.value === "repeat") {
    const minutes = Number(form.elements.repeatMinutes.value);
    if (!Number.isSafeInteger(minutes) || minutes < 1 || !Number.isSafeInteger(minutes * 60_000)) throw Error("Enter a positive whole number of minutes.");
    spec.everyMs = String(minutes * 60_000);
    if (form.elements.repeatTimes.value) {
      const times = Number(form.elements.repeatTimes.value);
      if (!Number.isInteger(times) || times < 1 || times > 4_294_967_295) throw Error("Enter a valid total number of deliveries.");
      spec.times = times;
    }
  }
  const attachmentIds = past
    ? (composerFiles.get(form) || []).map(entry => entry.id)
    : await uploadComposerFiles(form);
  if (attachmentIds.length) spec.content.attachmentIds = attachmentIds;
  const signature = JSON.stringify(spec);
  let pending = pendingSchedules.get(form);
  if (pending?.signature !== signature) {
    if (past) throw Error("Choose a future send time.");
    pending = {signature, id: scheduleId()};
    pendingSchedules.set(form, pending);
  }
  await request("/schedules/" + pending.id, "POST", {spec});
  pendingSchedules.delete(form);
  form.elements.markdown.value = "";
  form.elements.labels.value = "";
  form.elements.delivery.value = "now";
  form.elements.sendAt.value = "";
  clearComposerFiles(form);
  if (form === post) configurePost();
  else configureSchedule(form);
  await refreshSchedules();
  notice(form === post ? "Message scheduled." : "Reply scheduled.");
}

post.elements.asTask.addEventListener("change", configurePost);
post.elements.delivery.addEventListener("change", configurePost);
reply.elements.delivery.addEventListener("change", () => configureSchedule(reply));
byId("refresh-schedules").addEventListener("click", () => operate(refreshSchedules));

submit(post, async () => {
  const channel = post.elements.channel.value.trim();
  const markdown = post.elements.markdown.value;
  const asTask = Boolean(taskView) || post.elements.asTask.checked;
  if (!channel || (!markdown.trim() && !hasComposerFiles(post))) throw Error(asTask ? "Enter a channel and task description." : "Enter a channel and message.");
  const labels = composeLabels(post.elements.labels.value);
  if (!asTask && post.elements.delivery.value !== "now") {
    await scheduleComposer(post, {channel}, {markdown}, labels);
    return;
  }
  const message = {channel, content: {markdown}, labels};
  const needs = taskIds(post.elements.needs.value);
  const action = asTask
    ? {create: {post: message, needs, assignee: post.elements.assignee.value.trim() || undefined}}
    : {post: message};
  const receipt = await writeComposer(post, asTask ? "/tasks:change" : "/messages:write", action);
  clearComposerFiles(post);
  post.elements.markdown.value = "";
  post.elements.labels.value = "";
  post.elements.needs.value = "";
  post.elements.assignee.value = "";
  post.elements.asTask.checked = false;
  byId("post-task-options").open = false;
  configurePost();
  const saved = asTask ? "Task created." : "Message posted.";
  try {
    const board = await request("?includeActivity=true");
    updateChannelActivity(board);
    if (taskView) await selectTasks(taskView.filters);
    await openThread(receipt.threadId);
    notice(saved);
  } catch (error) {
    notice(saved + " Could not refresh the conversation. " + error.message, true);
  }
});

submit(reply, async () => {
  const markdown = reply.elements.markdown.value;
  if (!markdown.trim() && !hasComposerFiles(reply)) throw Error("Enter a reply.");
  const threadId = currentThread.threadId;
  const path = "/threads/" + encodeURIComponent(threadId) + "/messages:write";
  const labels = composeLabels(reply.elements.labels.value);
  if (reply.elements.delivery.value !== "now") {
    await scheduleComposer(reply, {threadId}, {markdown}, labels);
    return;
  }
  await writeComposer(reply, path, {reply: {content: {markdown}, labels}});
  clearComposerFiles(reply);
  reply.elements.markdown.value = "";
  reply.elements.labels.value = "";
  try {
    await openThread(threadId);
    notice("Reply sent.");
  } catch (error) {
    notice("Reply sent. Could not refresh the conversation. " + error.message, true);
  }
});

activityButton.addEventListener("click", () => operate(selectActivity));
tasksButton.addEventListener("click", () => operate(() => selectTasks()));
submit(taskFilters, () => selectTasks({
  state: taskFilters.elements.state.value,
  channel: taskFilters.elements.channel.value.trim(),
  owner: taskFilters.elements.owner.value.trim(),
  assignee: taskFilters.elements.assignee.value.trim(),
  labels: labelLines(taskFilters.elements.labels.value),
}));
moreTasks.addEventListener("click", () => operate(async () => {
  const {tasks = [], next} = await listTasks(taskView.filters, taskView.next);
  taskView = {...taskView, rows: [...taskView.rows, ...tasks], next, pages: taskView.pages + 1};
  renderTasks();
}));
enableNotifications.addEventListener("click", async () => {
  enableNotifications.disabled = true;
  try {
    await window.Notification.requestPermission();
  } catch {
    // Some browsers expose the API without allowing a permission prompt.
  } finally {
    enableNotifications.disabled = false;
    updateNotificationButton();
  }
});
byId("disconnect").addEventListener("click", () => location.reload());
window.addEventListener("pagehide", () => {
  terminal.update();
  invalidateExternalRequest();
  clearMediaPreviews();
  clearTimeout(taskLeaseTimer);
  reactionFeed?.abort();
  workspaceFeed?.abort();
});
window.addEventListener("pageshow", event => {
  if (!event.persisted) return;
  renderThread();
  startReactionFeed();
  if (session) startWorkspaceFeed();
});
window.addEventListener("storage", event => {
  if (event.key !== unreadStorageKey) return;
  for (const [channel, position] of storedReads() || []) {
    if (newerPosition(position, readActivity.get(channel))) readActivity.set(channel, position);
  }
  channelRows();
});
mountSession();
