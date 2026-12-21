const BUILTIN_VALUES = {
  "wfs-backlog":"ISSUE_STATUS_BACKLOG",
  "wfs-todo":"ISSUE_STATUS_TODO",
  "wfs-in-progress":"ISSUE_STATUS_IN_PROGRESS",
  "wfs-in-review":"ISSUE_STATUS_IN_REVIEW",
  "wfs-done":"ISSUE_STATUS_DONE",
  "wfs-not-planned":"ISSUE_STATUS_NOT_PLANNED",
  "wfs-duplicate":"ISSUE_STATUS_DUPLICATE",
};
const COLORS = {
  ISSUE_STATUS_BACKLOG:"#808987",
  ISSUE_STATUS_TODO:"#4b7c88",
  ISSUE_STATUS_IN_PROGRESS:"#b88424",
  ISSUE_STATUS_IN_REVIEW:"#9064ae",
  ISSUE_STATUS_DONE:"#248363",
  ISSUE_STATUS_NOT_PLANNED:"#727780",
  ISSUE_STATUS_DUPLICATE:"#9a7262",
};
const BASE_LABELS = {
  ISSUE_STATUS_BACKLOG:"Backlog",
  ISSUE_STATUS_TODO:"Todo",
  ISSUE_STATUS_IN_PROGRESS:"In progress",
  ISSUE_STATUS_IN_REVIEW:"In review",
  ISSUE_STATUS_DONE:"Done",
  ISSUE_STATUS_NOT_PLANNED:"Not planned",
  ISSUE_STATUS_DUPLICATE:"Duplicate",
};
const $ = selector => document.querySelector(selector);
let workflow = {revision:0,steps:[],defaults:[],canEdit:false};

export function activeSteps() {
  return (workflow.steps || []).filter(step => !step.retired).sort((a,b) => a.position - b.position);
}
export function retiredSteps() {
  return (workflow.steps || []).filter(step => step.retired).sort((a,b) => a.position - b.position);
}
export function hasCustomSteps() {
  return activeSteps().some(step => !(step.id in BUILTIN_VALUES));
}
export function stepValue(step) {
  return BUILTIN_VALUES[step.id] || "step:" + step.id;
}
export function stepById(id) {
  return (workflow.steps || []).find(step => step.id === id);
}
export function stepForIssue(issue) {
  return stepById(issue?.workflowStepId) || defaultStepForStatus(issue?.status);
}
export function defaultStepForStatus(status) {
  const mapping = (workflow.defaults || []).find(entry => entry.baseStatus === status);
  return stepById(mapping?.stepId) || activeSteps().find(step => step.baseStatus === status);
}
export function selectedStepId(select) {
  return select?.selectedOptions?.[0]?.dataset?.stepId;
}
export function colorFor(step) {
  return COLORS[step?.baseStatus] || COLORS.ISSUE_STATUS_BACKLOG;
}
export function visibleSteps(presentation = {}) {
  const steps = activeSteps();
  if (presentation.hiddenWorkflowStepIds?.length) {
    const hidden = new Set(presentation.hiddenWorkflowStepIds);
    return steps.filter(step => !hidden.has(step.id));
  }
  const hidden = new Set(presentation.hiddenColumns || []);
  return steps.filter(step => !hidden.has(step.baseStatus));
}
export function fillStepSelect(select, selectedId, options = {}) {
  if (!select) return;
  const allowed = options.steps || activeSteps();
  select.replaceChildren();
  for (const step of allowed) {
    const option = new Option(step.name, stepValue(step));
    option.dataset.stepId = step.id;
    select.add(option);
  }
  const selected = allowed.find(step => step.id === selectedId) || allowed[0];
  if (selected) select.value = stepValue(selected);
}
export function currentStepValue(issue) {
  const step = stepForIssue(issue);
  return step ? stepValue(step) : issue?.status;
}
export async function loadWorkflow(api) {
  workflow = await api("/workflow");
  const button = $("#workflow");
  if (button) button.hidden = !workflow.canEdit;
  return workflow;
}
export function workflowState() {
  return workflow;
}
export function mountWorkflow({api, report, refresh}) {
  const dialog = $("#workflowEditor");
  const retireDialog = $("#retireStep");
  let retiring;

  const mutate = async action => {
    try {
      await action();
      await refresh();
      render();
    } catch (error) {
      if (error.status === 409 || error.status === 412) {
        await refresh();
        if (retireDialog.open) {
          retireDialog.close();
          retiring = undefined;
        }
        render();
      }
      throw error;
    }
  };
  const run = action => Promise.resolve().then(action).catch(error => report(error.message, true));
  const render = () => {
    $("#workflowRevision").textContent = "Revision " + workflow.revision;
    const list = $("#workflowSteps");
    list.replaceChildren();
    for (const [index, step] of activeSteps().entries()) {
      const row = document.createElement("div");
      row.className = "workflow-row";
      const name = document.createElement("input");
      name.value = step.name;
      name.maxLength = 128;
      name.setAttribute("aria-label", "Name for " + step.name);
      const base = document.createElement("span");
      base.textContent = BASE_LABELS[step.baseStatus] || step.baseStatus;
      const counts = document.createElement("span");
      counts.className = "workflow-counts";
      counts.textContent = step.issueCount + " issues, " + step.ruleCount + " rules";
      const rename = document.createElement("button");
      rename.type = "button";
      rename.textContent = "Rename";
      rename.onclick = () => run(() => mutate(() => api(
        "/workflow/steps/" + encodeURIComponent(step.id),
        "PATCH",
        {ifRevision:workflow.revision,name:name.value},
      )));
      const up = document.createElement("button");
      up.type = "button";
      up.textContent = "↑";
      up.title = "Move up";
      up.setAttribute("aria-label", "Move " + step.name + " up");
      up.disabled = index === 0;
      up.onclick = () => run(() => mutate(() => api(
        "/workflow/steps/" + encodeURIComponent(step.id),
        "PATCH",
        {ifRevision:workflow.revision,position:index - 1},
      )));
      const down = document.createElement("button");
      down.type = "button";
      down.textContent = "↓";
      down.title = "Move down";
      down.setAttribute("aria-label", "Move " + step.name + " down");
      down.disabled = index === activeSteps().length - 1;
      down.onclick = () => run(() => mutate(() => api(
        "/workflow/steps/" + encodeURIComponent(step.id),
        "PATCH",
        {ifRevision:workflow.revision,position:index + 1},
      )));
      const makeDefault = document.createElement("button");
      makeDefault.type = "button";
      makeDefault.textContent = step.defaultForBase ? "Default" : "Make default";
      makeDefault.disabled = step.defaultForBase;
      makeDefault.onclick = () => run(() => mutate(() => api(
        "/workflow/steps/" + encodeURIComponent(step.id),
        "PATCH",
        {ifRevision:workflow.revision,makeDefault:true},
      )));
      const retire = document.createElement("button");
      retire.type = "button";
      retire.textContent = "Retire";
      retire.onclick = () => openRetire(step);
      row.append(name,base,counts,rename,up,down,makeDefault,retire);
      list.append(row);
    }
    const retired = $("#retiredSteps");
    retired.replaceChildren();
    for (const step of retiredSteps()) {
      const item = document.createElement("p");
      const replacement = stepById(step.replacementStepId);
      item.textContent = step.name + " (" + (BASE_LABELS[step.baseStatus] || step.baseStatus) + ")"
        + (replacement ? " → " + replacement.name : "");
      retired.append(item);
    }
    $("#retiredWorkflow").hidden = retiredSteps().length === 0;
  };

  const openRetire = step => {
    retiring = step;
    $("#retireCounts").textContent = step.name + " has " + step.issueCount
      + " issues and " + step.ruleCount + " rule references.";
    const select = $("#retireReplacement");
    select.replaceChildren(new Option("No replacement", ""));
    for (const candidate of activeSteps()) {
      if (candidate.id !== step.id && candidate.baseStatus === step.baseStatus) {
        select.add(new Option(candidate.name, candidate.id));
      }
    }
    retireDialog.showModal();
  };

  $("#workflow").addEventListener("click", () => run(async () => {
    await refresh();
    render();
    dialog.showModal();
  }));
  $("#workflowAdd").addEventListener("submit", event => {
    event.preventDefault();
    const form = event.currentTarget;
    run(() => mutate(async () => {
      await api("/workflow/steps", "POST", {
        ifRevision:workflow.revision,
        stepId:"wfs_" + crypto.randomUUID().replaceAll("-", ""),
        name:form.elements.name.value,
        baseStatus:form.elements.baseStatus.value,
        position:Number(form.elements.position.value),
        makeDefault:form.elements.makeDefault.checked,
      });
      form.reset();
    }));
  });
  $("#retireConfirm").addEventListener("click", () => run(() => mutate(async () => {
    if (!retiring) return;
    const replacement = $("#retireReplacement").value;
    await api(
      "/workflow/steps/" + encodeURIComponent(retiring.id) + ":retire",
      "POST",
      {
        ifRevision:workflow.revision,
        replacementStepId:replacement || undefined,
        confirmedIssueCount:retiring.issueCount,
        confirmedRuleCount:retiring.ruleCount,
      },
    );
    retireDialog.close();
  })));
}
