import { mountHierarchy } from "./hierarchy.js";
import { mountTransfer, replaceIssueLocation } from "./transfer.js";
import { mountClone } from "./clone.js";
import { dashboard } from "./dashboard.js";
import { inbox } from "./inbox.js";
import { mountIssueForms } from "./forms.js";
import { mountTriage } from "./triage.js";
import { mountSuggestions } from "./suggestions.js";
import { mountArtifacts } from "./artifacts.js";
import { mountMetadata } from "./issue-metadata.js";
import { renderTenantFields, tenantFieldControls } from "./tenant-fields.js";
import { configureSwimlanes, selectedSwimlane, groupSwimlanes } from "./swimlanes.js";
import { mountProjects } from "./projects.js";
import { mountGitHubAutomation } from "./github-automation.js";
import { mountInsights } from "./insights.js";
import {
  activeSteps, colorFor, currentStepValue, fillStepSelect, hasCustomSteps, loadWorkflow,
  mountWorkflow, selectedStepId, stepById, stepForIssue, visibleSteps,
} from "./workflow.js";
const $ = selector => document.querySelector(selector);
const statuses = [
  ["BACKLOG", "Backlog", "#808987"], ["TODO", "Todo", "#4b7c88"],
  ["IN_PROGRESS", "In progress", "#b88424"], ["IN_REVIEW", "In review", "#9064ae"],
  ["DONE", "Done", "#248363"], ["NOT_PLANNED", "Not planned", "#727780"],
  ["DUPLICATE", "Duplicate", "#9a7262"],
].map(([key, label, color]) => ({ key: "ISSUE_STATUS_" + key, label, color }));
const githubAutomation = mountGitHubAutomation({
  api: (...args) => api(...args),
  element,
  report,
  statuses,
  selectedIssue: () => selectedIssue,
});
const insights = mountInsights({api: (...args) => api(...args), report, openIssue});
const destination = new URLSearchParams(location.search);
$("#credentials").elements.board.value = destination.get("board") || "";
let session, activeView, nextPage, dragged, duplicate, generation = 0;
let columns = [], workflowColumns = [], listIssues = [], presentation = {}, selectedIssue;
let fieldDefinitions = {board:[],tenant:[]};
const selected = new Map();
function element(tag, value, cls) {
  const node = document.createElement(tag);
  if (value !== undefined) node.textContent = value;
  if (cls) node.className = cls;
  return node;
}
function report(message = "", error = false) {
  const dialog = document.querySelector("dialog[open]");
  document.querySelectorAll(".dialog-status").forEach(n => n.remove());
  if (dialog && error) {
    const feedback = element("p",message,"dialog-status");
    feedback.setAttribute("role","alert");
    dialog.append(feedback);
  }
  $("#status").textContent = message;
  $("#status").classList.toggle("error", error);
}
async function boardRequest(path, method = "GET", data) {
  if (!session) throw Error("Connect to a board first.");
  return fetchResponse(session.base + path, session.token, method, data);
}
async function fetchResponse(path, token, method = "GET", data) {
  const response = await fetch(path, {method, cache:"no-store", redirect:"error",
    headers: {Authorization:"Bearer " + token, ...(data ? {"Content-Type":"application/json"} : {})},
    body: data ? JSON.stringify(data) : undefined});
  if (!response.ok) {
    const error = Error((await response.json()).message || "Board request failed (" + response.status + ")");
    error.status = response.status;
    throw error;
  }
  return response;
}
async function api(path, method, data) {
  return (await boardRequest(path, method, data)).json();
}
async function request(path, token, method, data) {
  return (await fetchResponse(path, token, method, data)).json();
}
function on(selector, event, handler) {
  $(selector).addEventListener(event, e => {
    e.preventDefault();
    Promise.resolve().then(() => handler(e)).catch(err => report(err.message, true));
  });
}
function card(issue) {
  const node = element("article", undefined, "card");
  node.draggable = true;
  node.ondragstart = e => { dragged = issue; e.dataTransfer.setData("text/plain", issue.id); };
  node.ondragend = () => { dragged = null; };
  const move = element("select");
  move.setAttribute("aria-label", "Change status of issue " + issue.number);
  fillStepSelect(move, stepForIssue(issue)?.id);
  move.onchange = () => {
    const to = selectedStepId(move);
    move.value = currentStepValue(issue);
    changeStatus(issue,to).catch(e => report(e.message,true));
  };
  const title = element("button",issue.title,"issue-link");
  title.onclick = () => openIssue(issue.id).catch(e => report(e.message,true));
  const heading = element("label",undefined,"issue-number");
  const check = document.createElement("input");
  check.type = "checkbox"; check.checked = selected.has(issue.id);
  check.setAttribute("aria-label","Select issue " + issue.number);
  check.onchange = () => {
    if (check.checked) selected.set(issue.id,issue); else selected.delete(issue.id);
    for (const other of document.querySelectorAll(".card input[type=checkbox]")) {
      if (other.dataset.issue === issue.id) other.checked = check.checked;
    }
    showSelection();
  };
  check.dataset.issue = issue.id;
  heading.append(check,element("span","#" + issue.number,"number"));
  node.append(heading,title,move);
  if (presentation.showLabels !== false && issue.labels?.length) node.append(element("p",issue.labels.join(" · "),"labels"));
  if (presentation.showAssignees && issue.assignees?.length) node.append(element("p","Assignees: " + issue.assignees.join(", "),"labels"));
  if (presentation.showMilestone && issue.milestone) node.append(element("p","Milestone: " + issue.milestone,"labels"));
  if (presentation.showIssueType && issue.issueType) node.append(element("p","Issue type: " + issue.issueType,"labels"));
  return node;
}
function render() {
  const result = $("#results");
  result.replaceChildren();
  const board = $("#layout").value === "board";
  $("#more").hidden = !nextPage;
  if (!board) {
    result.className = "list";
    for (const issue of listIssues) result.append(card(issue));
    if (!listIssues.length) result.append(element("p","No issues match this view.","empty"));
    report(listIssues.length + (listIssues.length === 1 ? " issue" : " issues") + (nextPage ? " loaded" : ""));
    return;
  }
  const visible = visibleSteps(presentation).map(step => {
    let data = workflowColumns.find(column => column.step?.id === step.id);
    if (!data) {
      const base = columns.find(column => column.status === step.baseStatus) || {};
      const issues = (base.issues || []).filter(issue => (issue.workflowStepId || stepForIssue(issue)?.id) === step.id);
      data = {issues, total:issues.length};
    }
    return {step, data};
  });
  const grouping = groupSwimlanes(presentation, visible.flatMap(column => column.data.issues || []), fieldDefinitions);
  result.className = grouping.rows ? "swimlanes" : "columns";
  if (grouping.rows?.length === 0) result.append(element("p","No issues on this page.","empty"));
  for (const lane of grouping.rows || [null]) {
    let row = result;
    if (lane) {
      const section = element("section",undefined,"swimlane");
      section.append(element("h2",lane.name));
      row = element("div",undefined,"columns");
      section.append(row); result.append(section);
    }
    for (const {step, data} of visible) {
      const issues = (data.issues || []).filter(issue => !lane || lane.issues.has(issue.id));
      const container = element("section",undefined,"column");
      const heading = element("h2"), dot = element("span",undefined,"dot");
      dot.style.setProperty("--dot",colorFor(step));
      heading.append(dot,document.createTextNode(step.name),element("span",lane ? issues.length : data.total || "0","count"));
      container.append(heading);
      const accepts = () => dragged && (!lane || lane.issues.has(dragged.id));
      container.ondragover = e => { if (accepts()) { e.preventDefault(); container.classList.add("over"); } };
      container.ondragleave = () => container.classList.remove("over");
      container.ondrop = e => {
        e.preventDefault(); container.classList.remove("over");
        if (accepts()) changeStatus(dragged,step.id).catch(err => report(err.message,true));
      };
      if (!issues.length) container.append(element("p","No issues on this page","empty"));
      for (const issue of issues) container.append(card(issue));
      row.append(container);
    }
  }
  const total = visible.reduce((sum,column) => sum + Number(column.data.total || 0),0);
  report(total + (total === 1 ? " issue" : " issues") + (grouping.unavailable ? ". Saved swimlane field is unavailable." : ""));
}
async function readFieldDefinitions(channel) {
  const query = new URLSearchParams({boardId:session.board});
  if (channel) query.set("channel", channel);
  const readable = async lookup => {
    try { return (await lookup).entries || []; }
    catch (error) { if (error.status === 403) return []; throw error; }
  };
  const [board, tenant] = await Promise.all([
    readable(api("/metadata?kind=METADATA_KIND_FIELD")),
    readable(request("/v1/issue-definitions?" + query, session.token)),
  ]);
  return {board:board.filter(d => d.multiSelectField),tenant:tenant.filter(d => d.field?.multiSelect)};
}
async function load(more = false) {
  const current = ++generation;
  const board = $("#layout").value === "board";
  const result = await api(board ? "/issues:board" : "/issues:search", "POST", {query:$("#search").elements.query.value,
    filter:activeView?.filter, pageSize:60, pageToken:more ? nextPage : undefined});
  if (current !== generation) return;
  if (board && presentation.multiSelectSwimlane) {
    const channel = result.columns?.find(c => c.issues?.length)?.issues[0].channel;
    const definitions = await readFieldDefinitions(channel);
    if (current !== generation) return;
    fieldDefinitions = definitions;
  }
  if (!more) { selected.clear(); showSelection(); }
  if (!board) {
    listIssues = more ? listIssues.concat(result.issues || []) : result.issues || [];
  } else if (more) {
    for (const c of result.columns || []) {
      const prev = columns.find(v => v.status === c.status);
      if (prev) { prev.issues = [...(prev.issues || []), ...(c.issues || [])]; prev.total = c.total; }
      else columns.push(c);
    }
    for (const c of result.workflowColumns || []) {
      const prev = workflowColumns.find(v => v.step?.id === c.step?.id);
      if (prev) { prev.issues = [...(prev.issues || []), ...(c.issues || [])]; prev.total = c.total; }
      else workflowColumns.push(c);
    }
  } else columns = result.columns || [];
  if (board && !more) workflowColumns = result.workflowColumns || [];
  nextPage = result.nextPageToken;
  render();
}
async function changeStatus(issue,stepId) {
  const step = stepById(stepId);
  if (!step) throw Error("Choose a workflow step.");
  if (issue.workflowStepId === stepId) return;
  if (step.baseStatus === "ISSUE_STATUS_DUPLICATE") {
    duplicate = {issue,stepId}; $("#duplicateForm").reset(); $("#duplicate").showModal(); return;
  }
  const updated = await api("/issues/" + encodeURIComponent(issue.id),"PATCH",{ifRevision:issue.revision,patch:{workflowStepId:stepId}});
  showUpdatedStatus(issue,updated);
  await load();
}
function showUpdatedStatus(issue, updated) {
  if (selectedIssue !== issue || !$("#detail").open) return;
  Object.assign(issue,updated);
  $("#issueForm").elements.issueStatus.value = currentStepValue(updated);
  refreshClonePanel(updated);
}
async function views() {
  const {views: savedViews = []} = await api("/views");
  const bar = $("#views");
  const collapsed = $("#toggleViews").getAttribute("aria-expanded") === "false";
  const pinned = savedViews.filter(view => view.pinned);
  const others = savedViews.filter(view => !view.pinned);
  bar.replaceChildren();
  for (const view of [null,...pinned,...(collapsed ? [] : others)]) {
    const name = view?.name || "All issues";
    const b = element("button",collapsed ? name.split(/\s+/).slice(0,2).map(word => Array.from(word)[0]).join("") : name);
    b.setAttribute("aria-label",name); b.title = name;
    if (view?.pinned) b.className = "pinned-view";
    b.setAttribute("aria-current",String((activeView?.scope === view?.scope) && (activeView?.viewId === view?.viewId)));
    if (view) b.title = name + (view.scope === "shared" ? " (shared)" : " (personal)");
    b.onclick = async () => {
      try {
        activeView = view; presentation = view?.presentation || {}; $("#search").elements.query.value = view?.query || "";
        $("#layout").value = view?.layout || "board"; await views(); await load();
      } catch (e) { report(e.message,true); }
    };
    bar.append(b);
  }
  $("#remove").hidden = !activeView;
  const pin = $("#pinView");
  pin.hidden = !activeView;
  pin.textContent = activeView?.pinned ? "Unpin view" : "Pin view";
  pin.setAttribute("aria-pressed",String(Boolean(activeView?.pinned)));
}
on("#toggleViews","click",async () => {
  const button = $("#toggleViews"), expanded = button.getAttribute("aria-expanded") !== "true";
  button.setAttribute("aria-expanded",String(expanded));
  button.setAttribute("aria-label",expanded ? "Collapse saved views" : "Expand saved views");
  button.textContent = expanded ? "Collapse saved views" : "›";
  $("#repositoryLayout").classList.toggle("rail",!expanded);
  await views();
});
on("#pinView","click",async () => {
  const view = activeView;
  if (!view) return;
  const changed = await api("/views/"+view.scope+"/"+encodeURIComponent(view.viewId)+"/pin","PUT",{pinned:!view.pinned,ifRevision:view.revision});
  if (activeView === view) activeView = changed;
  await views();
});
async function connectBoard(board, token) {
  const form = $("#credentials");
  const base = "/v1/boards/" + encodeURIComponent(board);
  const repo = await request(base, token);
  if (session?.board !== board || session?.token !== token) openInbox.reset();
  session = {base, board, token};
  activeView = null; presentation = {}; $("#layout").value = "board"; $("#search").reset();
  form.elements.board.value = board;
  $("#repository").textContent = repo.name;
  $("#channelInspector").href = "/board/inspect?" + new URLSearchParams({board});
  $("#channels").replaceChildren(...(repo.channels || []).map(c => new Option(c,c)));
  $("#edit").elements.channel.value = (repo.channels || [])[0] || "";
  await loadWorkflow(api);
  refreshWorkflowControls();
  await views(); await load(); mountIssueForms(api, load); mountTriage(api, load);
  form.elements.token.value = "";
  $("#connect").hidden = true; $("#workspace").hidden = false;
  $("#attention").hidden = false; $("#inbox").hidden = false; $("#disconnect").hidden = false;
}
const openDashboard = dashboard(request, async (board, issue, token) => {
  await connectBoard(board, token); await openIssue(issue);
});
const openInbox = inbox(request, async (board, issue, token, comment) => {
  await connectBoard(board, token); await openIssue(issue, undefined, undefined, comment);
});
on("#connectInbox","click",async () => {
  const input = $("#credentials").elements.token;
  if (!input.reportValidity()) return;
  const token = input.value; input.value = "";
  await openDashboard(token);
});
on("#inbox","click",() => openDashboard(session.token));
const projects = mountProjects({
  api, element, report, statuses,
  board: () => session.board,
  openMember: async member => {
    if (member.boardId !== session.board) await connectBoard(member.boardId, session.token);
    await openIssue(member.issueId);
  },
});
on("#projects","click",projects.open);
on("#attention","click",() => openInbox.open(session.token, session.board));
on("#credentials","submit",async () => {
  const form = $("#credentials"), board = form.elements.board.value.trim();
  await connectBoard(board, form.elements.token.value);
  if (destination.get("board") === board && destination.get("issue"))
    await openIssue(destination.get("issue"), destination.get("artifact"), destination.get("version"), destination.get("comment"));
});
on("#disconnect","click",() => location.reload());
on("#search","submit",() => load()); on("#more","click",() => load(true)); on("#layout","change",() => load());
on("#githubAutomation","click",() => githubAutomation.open());
on("#insights","click",() => insights.open());
const composer = $("#edit");
const headerStatus = $("#issueForm").elements.issueStatus;
function refreshWorkflowControls() {
  fillStepSelect(headerStatus, stepForIssue(selectedIssue)?.id);
  const starterSteps = activeSteps().filter(step => [
    "ISSUE_STATUS_BACKLOG", "ISSUE_STATUS_TODO", "ISSUE_STATUS_IN_PROGRESS", "ISSUE_STATUS_IN_REVIEW",
  ].includes(step.baseStatus));
  fillStepSelect(composer.elements.initialStatus, starterSteps[0]?.id, {steps:starterSteps});
  const bulkSteps = activeSteps().filter(step => step.baseStatus !== "ISSUE_STATUS_DUPLICATE");
  fillStepSelect($("#bulk").elements.status, bulkSteps[0]?.id, {steps:bulkSteps});
}
on("#issueForm select[name=issueStatus]","change", async () => {
  const next = selectedStepId(headerStatus);
  headerStatus.value = currentStepValue(selectedIssue);
  headerStatus.disabled = true;
  try { await changeStatus(selectedIssue,next); } finally { headerStatus.disabled = false; }
});

async function readableSharedFields(channel) {
  const query = new URLSearchParams({boardId:session.board});
  if (channel) query.set("channel",channel);
  try { return (await request("/v1/issue-definitions?" + query,session.token)).entries || []; }
  catch (error) { if (error.status === 403) return []; throw error; }
}
let readComposerFields = () => ({}), composerGeneration = 0, composerCatalog;
$("#editor").addEventListener("close", () => {
  composerGeneration++; composerCatalog = undefined;
  $("#composerFields").replaceChildren(); $("#composerMetadata").replaceChildren();
  readComposerFields = () => ({});
});
async function configureComposerFields() {
  const current = ++composerGeneration;
  const entries = await readableSharedFields(composer.elements.channel.value.trim());
  if (current !== composerGeneration || !$("#editor").open) return;
  const catalog = JSON.stringify(entries);
  if (catalog === composerCatalog) return;
  composerCatalog = catalog;
  readComposerFields = tenantFieldControls($("#composerFields"),{},entries);
}
on("#new","click",async () => {
  $("#editor").showModal();
  await Promise.all([configureComposerFields(),mountMetadata($("#composerMetadata"),composer,api,report)]);
});
on("#edit input[name=channel]","change",configureComposerFields);
on("#edit","submit",async () => {
  const form = $("#edit");
  const stepId = selectedStepId(form.elements.initialStatus);
  await api("/issues","POST",{title:form.elements.title.value,body:form.elements.body.value,channel:form.elements.channel.value,
    status:stepById(stepId)?.baseStatus || "ISSUE_STATUS_BACKLOG",
    workflowStepId:stepId,
    labels:form.elements.labels.value.split(",").map(v => v.trim()).filter(Boolean),
    milestone:form.elements.milestone.value.trim() || undefined,...readComposerFields()});
  form.reset(); $("#editor").close(); await load();
});
const optionFields = ["showLabels", "showAssignees", "showMilestone", "showIssueType"];
const optionForm = $("#optionsForm");
function renderWorkflowColumnOptions() {
  const container = $("#visibleColumns");
  container.replaceChildren();
  for (const step of activeSteps()) {
    const label = element("label");
    const check = document.createElement("input");
    check.type = "checkbox"; check.value = step.id; check.name = "column";
    label.append(check, document.createTextNode(step.name));
    container.append(label);
  }
}
function querySort(query, replace) {
  let sort = "created-desc";
  const remainder = query.replace(/(?:[^\s()"\\]|\\.|"(?:\\.|[^"\\])*")+/g, token => {
    if (!/^sort:(?:created|updated)-(?:asc|desc)$/.test(token)) return token;
    sort = token.slice(5);
    return replace === undefined ? token : "";
  });
  if (replace === undefined) return sort;
  return [remainder.trim(), "sort:" + replace].filter(Boolean).join(" ");
}
on("#configure","click",async () => {
  const opened = session, channel = ($("#layout").value === "board" ? columns.find(c => c.issues?.length)?.issues[0] : listIssues[0])?.channel;
  const definitions = await readFieldDefinitions(channel);
  if (opened !== session) return;
  fieldDefinitions = definitions;
  optionForm.elements.sort.value = querySort($("#search").elements.query.value);
  configureSwimlanes(optionForm.elements.swimlane, presentation, fieldDefinitions);
  renderWorkflowColumnOptions();
  const hiddenSteps = new Set(presentation.hiddenWorkflowStepIds || []);
  const hiddenStatuses = new Set(presentation.hiddenColumns || []);
  for (const check of optionForm.elements.column) {
    const step = stepById(check.value);
    check.checked = hiddenSteps.size ? !hiddenSteps.has(check.value) : !hiddenStatuses.has(step?.baseStatus);
  }
  for (const field of optionFields) optionForm.elements[field].checked = presentation[field] ?? (field === "showLabels");
  $("#viewOptions").showModal();
});
on("#optionsForm","submit",async () => {
  const hiddenSteps = [...optionForm.elements.column].filter(check => !check.checked).map(check => check.value);
  if (hiddenSteps.length === activeSteps().length) throw Error("Choose at least one workflow column.");
  const hiddenSet = new Set(hiddenSteps);
  let hiddenColumns, hiddenWorkflowStepIds;
  if (hasCustomSteps()) {
    hiddenWorkflowStepIds = hiddenSteps;
    hiddenColumns = statuses.filter(status => activeSteps()
      .filter(step => step.baseStatus === status.key)
      .every(step => hiddenSet.has(step.id)))
      .map(status => status.key);
  } else {
    hiddenWorkflowStepIds = [];
    hiddenColumns = [...new Set(activeSteps().filter(step => hiddenSet.has(step.id)).map(step => step.baseStatus))];
  }
  presentation = {hiddenColumns, hiddenWorkflowStepIds, ...selectedSwimlane(optionForm.elements.swimlane.value)};
  for (const field of optionFields) presentation[field] = optionForm.elements[field].checked;
  const input = $("#search").elements.query;
  if (optionForm.elements.sort.value !== querySort(input.value)) input.value = querySort(input.value, optionForm.elements.sort.value);
  $("#viewOptions").close(); await load();
});
on("#save","click",() => {
  const form = $("#viewForm"); form.elements.name.value = activeView?.name || "";
  form.elements.scope.value = activeView?.scope || "personal"; form.elements.scope.disabled = Boolean(activeView);
  $("#viewEditor").showModal();
});
on("#viewForm","submit",async () => {
  const form = $("#viewForm"), scope = form.elements.scope.value;
  const id = activeView?.viewId || crypto.randomUUID();
  activeView = await api("/views/"+scope+"/"+encodeURIComponent(id),"PUT",{
    name:form.elements.name.value,query:$("#search").elements.query.value, layout:$("#layout").value,
    ifRevision:activeView?.revision || "0",filter:activeView?.filter,presentation});
  $("#viewEditor").close(); await views(); report("View saved");
});
on("#remove","click",async () => {
  if (!activeView || !confirm("Delete this saved view?")) return;
  await api("/views/"+activeView.scope+"/"+encodeURIComponent(activeView.viewId)+"?ifRevision="+activeView.revision,"DELETE");
  activeView=null; presentation={}; $("#search").reset(); await views(); await load();
});
on("#duplicateForm","submit",async () => {
  const {issue,stepId} = duplicate;
  const updated = await api("/issues/"+encodeURIComponent(issue.id)+":close","POST",{
    reason:"ISSUE_CLOSE_REASON_DUPLICATE", duplicateOf:$("#duplicateForm").elements.canonical.value.trim(),
    ifRevision:issue.revision, workflowStepId:stepId});
  showUpdatedStatus(issue,updated);
  $("#duplicate").close(); await load();
});
for (const button of document.querySelectorAll("[data-close]")) button.onclick = () => button.closest("dialog").close();

mountWorkflow({
  api,
  report,
  refresh: async () => {
    await loadWorkflow(api);
    refreshWorkflowControls();
    await load();
  },
});

async function discussion(revealComment) {
  const thread = await api("/threads/"+encodeURIComponent(selectedIssue.id));
  $("#workerState").textContent = thread.task?.state || "Available for manual planning";
  $("#enqueue").hidden = Boolean(thread.task);
  const target = $("#messages");
  target.replaceChildren();
  for (const message of (thread.messages || []).slice(1)) {
    const block = element("article",undefined,"comment");
    block.id = "comment-" + message.id;
    block.dataset.messageId = message.id;
    block.append(element("strong",message.author),element("p",message.content?.markdown || ""));
    target.append(block);
  }
  if (!target.children.length) target.append(element("p","No comments yet.","empty"));
  if (revealComment) {
    const comment = target.querySelector(`[data-message-id="${CSS.escape(revealComment)}"]`);
    comment?.scrollIntoView({block:"center"});
    comment?.classList.add("highlight");
  }
}
let refreshClonePanel;
async function openIssue(id, revealArtifact, revealVersion, revealComment) {
  if ($("#deleteIssue")) $("#deleteIssue").hidden = true;
  const at = await api("/issues/"+encodeURIComponent(id)+":location");
  if (at.boardId !== session.board) {
    await connectBoard(at.boardId,session.token);
    replaceIssueLocation(at, revealArtifact, revealVersion);
  }
  selectedIssue = await api("/issues/"+encodeURIComponent(at.issueId));
  const openDestination = async target => {
    await connectBoard(target.boardId,session.token);
    replaceIssueLocation(target);
    await openIssue(target.issueId);
  };
  mountTransfer(selectedIssue, api, openDestination, report);
  refreshClonePanel = mountClone(selectedIssue, session.board, api, path => request(path, session.token), openDestination, report);
  $("#issueHeading").textContent = "Issue #" + selectedIssue.number;
  const form = $("#issueForm");
  fillStepSelect(headerStatus, selectedIssue.workflowStepId);
  form.elements.milestone.value = selectedIssue.milestone || "";
  form.elements.title.value = selectedIssue.title;
  form.elements.body.value = selectedIssue.body || "";
  form.elements.labels.value = (selectedIssue.labels || []).join(", ");
  form.elements.assignees.value = (selectedIssue.assignees || []).join(", ");
  const attachments = $("#attachments");
  attachments.replaceChildren();
  if (selectedIssue.attachments?.length) {
    attachments.append(element("h3", "Attachments"));
    for (const file of selectedIssue.attachments) {
      const download = element("button", file.name);
      download.type = "button";
      const path = "/issues/" + encodeURIComponent(selectedIssue.id) + "/attachments/" + file.number + "/download";
      download.onclick = async () => {
        download.disabled = true;
        try {
          const response = await boardRequest(path);
          const url = URL.createObjectURL(await response.blob());
          const link = document.createElement("a");
          link.href = url;
          link.download = file.name;
          link.click();
          setTimeout(() => URL.revokeObjectURL(url), 60000);
        } catch (e) { report(e.message, true); }
        finally { download.disabled = false; }
      };
      attachments.append(download);
    }
  }
  $("#messages").replaceChildren(); $("#reply").reset();
  if (!$("#detail").open) $("#detail").showModal();
  const issueId = selectedIssue.id;
  const boardId = session.board;
  const issue = selectedIssue;
  mountIssueDeletion(issue).catch(error => report(error.message,true));
  let fields = $("#tenantFields");
  if (!fields) {
    fields = element("section");
    fields.id = "tenantFields";
    form.after(fields);
  }
  fields.replaceChildren();
  const definitions = request("/v1/issue-definitions?" + new URLSearchParams({boardId, channel:issue.channel}), session.token);
  const hierarchy = mountHierarchy($("#hierarchy"), boardId, issueId,
    (path) => request(path, session.token),
    async (target) => {
      if (session.board !== target.boardId) await connectBoard(target.boardId, session.token);
      await openIssue(target.issueId);
      replaceIssueLocation({boardId:session.board, issueId:selectedIssue.id});
    }, report);
  await Promise.all([hierarchy, mountMetadata($("#detailMetadata"),form,api,report), definitions.then(({entries}) => {
    if (selectedIssue !== issue) return;
    renderTenantFields(fields, issue, entries || [], async patch => {
      await api("/issues/" + encodeURIComponent(issueId),"PATCH",{ifRevision:issue.revision,patch});
      await load();
      if ($("#detail").open && selectedIssue === issue) await openIssue(issueId);
    }, error => report(error.message,true));
  }), discussion(revealComment), mountSuggestions($("#suggestions"), selectedIssue, api, async () => {
    await load();
    if ($("#detail").open && selectedIssue.id === issueId) await openIssue(issueId);
  }), mountArtifacts($("#artifacts"), selectedIssue, api, $("#credentials").elements.board.value.trim(), revealArtifact, revealVersion)]);
}
async function mountIssueDeletion(issue) {
  let button = $("#deleteIssue");
  if (!button) {
    button = element("button","Delete issue");
    button.id = "deleteIssue";
    button.type = "button";
    $("#detail").append(button);
  }
  button.hidden = true;
  const access = await api("/access:explain?" + new URLSearchParams({channel:issue.channel}));
  if (selectedIssue !== issue || !access.permissions?.includes("PERMISSION_MANAGE")) return;
  button.hidden = false;
  const dialog = $("#confirmDelete"), confirm = $("#commitDelete"), keep = $("#cancelDelete");
  button.onclick = () => {
    $("#deleteDescription").textContent = "Remove issue #" + issue.number + " “" + issue.title + "” from the board? Its comments, files and history will be hidden. Managers can read the deletion record.";
    $("#deleteError").textContent = "";
    confirm.disabled = false;
    dialog.showModal();
    keep.focus();
  };
  keep.onclick = () => dialog.close();
  confirm.onclick = async () => {
    if (selectedIssue !== issue || confirm.disabled) return;
    confirm.disabled = true;
    try {
      await api("/issues/" + encodeURIComponent(issue.id) + "?" + new URLSearchParams({ifRevision:issue.revision}), "DELETE");
      dialog.close();
      $("#detail").close();
      selected.delete(issue.id);
      selectedIssue = undefined;
      await load();
      report("Deleted issue #" + issue.number + ".");
      $("#new").focus();
    } catch (error) {
      $("#deleteError").textContent = error.message;
      confirm.disabled = false;
      await mountIssueDeletion(issue).catch(() => { button.hidden = true; });
    }
  };
}
on("#issueForm","submit",async () => {
  const form = $("#issueForm");
  const values = input => input.value.split(",").map(v => v.trim()).filter(Boolean);
  await api("/issues/"+encodeURIComponent(selectedIssue.id),"PATCH",{
    ifRevision:selectedIssue.revision,patch:{title:form.elements.title.value, body:form.elements.body.value,
    ...(form.elements.milestone.value.trim() !== (selectedIssue.milestone || "")
      ? form.elements.milestone.value.trim() ? {milestone:form.elements.milestone.value.trim()} : {clearMilestone:{}} : {}),
    labels:{values:values(form.elements.labels)},assignees:{values:values(form.elements.assignees)}}});
  $("#detail").close(); await load();
});
on("#reply","submit",async () => {
  const form = $("#reply");
  await api("/threads/"+encodeURIComponent(selectedIssue.id)+"/messages:write","POST",{
    reply:{content:{markdown:form.elements.comment.value}}});
  form.reset(); await discussion();
});

function showSelection() {
  $("#bulk").hidden = selected.size === 0;
  $("#selection").textContent = selected.size + " selected";
}
on("#clear","click",() => {selected.clear(); showSelection(); render();});
const bulkForm = $("#bulk");
const bulkFields = {addLabel:"Label",removeLabel:"Label",addAssignee:"Assignee",removeAssignee:"Assignee",milestone:"Milestone"};
let readBulkFields;
on("#bulk-action","change",async () => {
  const action = bulkForm.elements.action.value;
  const label = bulkFields[action];
  $("#bulk-status").hidden = action !== "status";
  $("#bulk-value").hidden = !label;
  $("#bulk-value span").textContent = label || "";
  bulkForm.elements.value.disabled = !label;
  bulkForm.elements.value.required = Boolean(label);
  bulkForm.elements.value.value = "";
  const shared = $("#bulkFields");
  shared.hidden = action !== "sharedFields";
  readBulkFields = undefined;
  shared.replaceChildren();
  if (!shared.hidden) {
    const entries = await readableSharedFields(selected.values().next().value?.channel);
    if (!shared.hidden) readBulkFields = tenantFieldControls(shared,{},entries,true);
  }
});
async function applyBulkChange(issue, action, value, status, sharedPatch) {
  const path = "/issues/" + encodeURIComponent(issue.id);
  const ifRevision = issue.revision;
  if (action === "addAssignee") {
    return api(path + ":assign","POST",{principalId:value,ifRevision});
  }
  let patch;
  switch (action) {
    case "sharedFields": patch = sharedPatch; break;
    case "status": patch = {workflowStepId:status}; break;
    case "milestone": patch = {milestone:value}; break;
    case "clearMilestone": patch = {clearMilestone:{}}; break;
    case "removeAssignee":
      patch = {assignees:{values:(issue.assignees || []).filter(id => id !== value)}}; break;
    case "addLabel":
      patch = {labels:{values:[...new Set([...(issue.labels || []),value])]}}; break;
    case "removeLabel":
      patch = {labels:{values:(issue.labels || []).filter(label => label !== value)}}; break;
    default: throw Error("Choose a bulk action.");
  }
  return api(path,"PATCH",{ifRevision,patch});
}
on("#bulk","submit",async () => {
  const issues = [...selected.values()];
  const action = bulkForm.elements.action.value;
  const value = bulkForm.elements.value.value.trim();
  const status = selectedStepId(bulkForm.elements.status);
  if (bulkFields[action] && !value) throw Error("Enter a " + bulkFields[action].toLowerCase() + ".");
  const sharedPatch = action === "sharedFields" ? readBulkFields?.() : undefined;
  if (action === "sharedFields" && !Object.keys(sharedPatch || {}).length) throw Error("Choose a shared type or field to apply.");
  const failures = [];
  const button = bulkForm.querySelector("button:not([type=button])");
  button.disabled = true;
  try {
    for (const issue of issues) {
      try { await applyBulkChange(issue,action,value,status,sharedPatch); }
      catch (err) { failures.push("#" + issue.number + " " + err.message); }
    }
    await load();
    const summary = (issues.length - failures.length) + " of " + issues.length + " issues updated.";
    report([summary,...failures].join(" "),failures.length > 0);
  } finally { button.disabled = false; }
});

on("#enqueue","click",async () => {
  const id = selectedIssue.id;
  await api("/issues/"+encodeURIComponent(id)+":enqueue","POST",{idempotencyKey:"enqueue-web-"+id});
  await discussion();
});
