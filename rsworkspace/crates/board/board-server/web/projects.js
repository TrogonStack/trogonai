const healthLabels = {on_track:"On track", at_risk:"At risk", off_track:"Off track"};
const lifecycleLabels = {active:"Active", completed:"Completed", archived:"Archived"};

function identifier() {
  return Array.from(crypto.getRandomValues(new Uint8Array(13)), byte => byte.toString(16).padStart(2, "0")).join("");
}

export function mountProjects({api, element, report, statuses, board, openMember}) {
  const dialog = document.querySelector("#projectsDialog");
  const picker = dialog.querySelector("#projectPicker");
  const panel = dialog.querySelector("#projectPanel");
  let generation = 0;

  function button(label, action) {
    const node = element("button", label);
    node.type = "button";
    node.onclick = action;
    return node;
  }

  function field(label, name, value = "", type = "text", required = true) {
    const wrapper = element("label", label);
    const input = element(typeof type === "string" ? "input" : "select");
    if (typeof type === "string") input.type = type;
    else for (const [key, text] of Object.entries(type)) input.add(new Option(text, key));
    input.name = name;
    input.required = required;
    input.value = value;
    wrapper.append(input);
    return wrapper;
  }

  function form(label, fields, submit) {
    const node = element("form");
    node.append(...fields, element("button", label, "primary"));
    node.onsubmit = event => {
      event.preventDefault();
      const data = Object.fromEntries(new FormData(node));
      submit(data);
    };
    return node;
  }

  function disclosure(label, ...content) {
    const node = element("details");
    node.append(element("summary", label), ...content);
    return node;
  }

  async function run(request, render) {
    const current = ++generation;
    report();
    panel.inert = true;
    try {
      const response = await request();
      if (current === generation) render(response);
    } catch (error) {
      if (current !== generation) return;
      if (error.status === 409) error.message = "This project changed. Refresh and try again.";
      if ([401, 403, 404].includes(error.status)) {
        picker.replaceChildren();
        panel.replaceChildren();
      }
      report(error.message, true);
    } finally {
      if (current === generation) panel.inert = false;
    }
  }

  function plan(project) {
    const id = project?.id || "bpr-" + identifier();
    return form(project ? "Save plan" : "Create project", [
      field("Project name", "name", project?.name),
      field("Lead ID", "leadId", project?.leadId),
      field("Outcome", "outcome", project?.outcome),
      field("Start", "startDate", project?.startDate, "date", false),
      field("Target", "targetDate", project?.targetDate, "date", false),
    ], data => {
      if (project) return change(project, {details:data});
      if (!data.startDate) delete data.startDate;
      if (!data.targetDate) delete data.targetDate;
      run(() => api("/projects", "POST", {projectId:id, ...data}), show);
    });
  }

  function create() {
    ++generation;
    report();
    panel.inert = false;
    picker.selectedIndex = -1;
    panel.replaceChildren(element("h3", "New project"), plan());
    panel.querySelector("input").focus();
  }

  function change(project, action) {
    run(() => api("/projects/" + encodeURIComponent(project.id), "POST",
      {ifRevision:project.revision, ...action}), show);
  }

  function markerForm(project, marker) {
    const id = marker?.id || identifier();
    const position = marker?.position ?? project.milestones?.length ?? 0;
    return form(marker ? "Save milestone" : "Add milestone", [
      field("Milestone name", "name", marker?.name),
      field("Milestone date", "date", marker?.date, "date"),
    ], data => change(project, {saveMilestone:{id, position, ...data}}));
  }

  function timeline(project) {
    const section = element("section");
    const list = element("ol");
    const items = [];
    if (project.startDate) items.push([project.startDate, "Start"]);
    if (project.targetDate) items.push([project.targetDate, "Target"]);
    for (const marker of project.milestones || []) items.push([marker.date, marker.name, marker]);
    for (const issue of project.members || []) {
      if (issue.plannedStartDate) items.push([issue.plannedStartDate, "Start · " + issue.title]);
      if (issue.plannedTargetDate) items.push([issue.plannedTargetDate, "Target · " + issue.title]);
    }
    for (const [date, title, marker] of items.sort(([a], [b]) => a.localeCompare(b))) {
      const row = element("li", date + " · " + title);
      if (marker && project.canEdit) {
        row.append(disclosure("Edit milestone", markerForm(project, marker),
          button("Remove milestone", () => change(project, {removeMilestone:marker.id}))));
      }
      list.append(row);
    }
    section.append(element("h3", "Timeline"), items.length ? list : element("p", "No dates planned"));
    if (project.canEdit) section.append(disclosure("New milestone", markerForm(project)));
    return section;
  }

  function issues(project) {
    const section = element("section");
    section.append(element("h3", "Linked issues"));
    for (const member of project.members || []) {
      const status = statuses.find(item => item.key === member.status)?.label || member.status;
      const row = element("div", undefined, "tools");
      const link = button("#" + member.number + " " + member.title, () => {
        dialog.close();
        openMember(member).catch(error => report(error.message, true));
      });
      link.className = "member-link";
      row.append(link, element("span", status), element("small", member.boardId));
      if (project.canEdit) row.append(button("Unlink", () => change(project,
        {unlink:{boardId:member.boardId, issueId:member.issueId}})));
      section.append(row);
    }
    if (!project.members?.length) section.append(element("p", "No visible issues"));
    if (project.canEdit) section.append(form("Link issue", [
      field("Source board ID", "boardId", board()), field("Issue number or ID", "issueId"),
      field("Planned start", "plannedStartDate", "", "date", false),
      field("Planned target", "plannedTargetDate", "", "date", false),
    ], issue => {
      if (!issue.plannedStartDate) delete issue.plannedStartDate;
      if (!issue.plannedTargetDate) delete issue.plannedTargetDate;
      change(project, {link:{issues:[issue]}});
    }));
    return section;
  }

  function healthText(update) {
    return [healthLabels[update.health], update.occurredOn, update.author, update.explanation].join(" · ");
  }

  function show(project) {
    let option = Array.from(picker.options).find(item => item.value === project.id);
    if (!option) {
      option = new Option(project.name, project.id);
      picker.add(option);
    }
    option.textContent = project.name;
    picker.value = project.id;
    picker.hidden = false;
    const summary = element("div", undefined, "project-summary");
    const progress = project.progress;
    const updates = project.healthUpdates || [];
    const latest = updates.find(item => item.id === project.latestHealthUpdateId);
    summary.append(element("h3", project.name), element("p", project.outcome),
      element("p", lifecycleLabels[project.lifecycle] + " · Lead " + project.leadId),
      element("strong", "Visible issues only"));
    if (progress.percentCompleted == null) summary.append(element("p", "No eligible issues"));
    else {
      const meter = element("progress");
      meter.max = 100;
      meter.value = progress.percentCompleted;
      meter.setAttribute("aria-label", "Visible issue progress");
      summary.append(element("p", (progress.completedMembers || 0) + " of " + progress.eligibleMembers +
        " eligible issues complete (" + progress.percentCompleted + "%)"), meter);
    }
    summary.append(element("p", latest ? healthText(latest) : "No health update"));
    panel.replaceChildren(summary);
    if (project.canEdit) {
      const id = identifier();
      panel.append(disclosure("Edit project", plan(project),
        form("Change lifecycle", [field("Lifecycle", "lifecycle", project.lifecycle, lifecycleLabels)],
          action => change(project, action))),
        disclosure("New health update", form("Post update", [
          field("Health", "health", "on_track", healthLabels),
          field("Update date", "occurredOn", new Date().toISOString().slice(0, 10), "date"),
          field("Explanation", "explanation"),
        ], data => change(project, {healthUpdate:{id, ...data}}))));
    }
    if (updates.length) panel.append(disclosure("Health history",
      ...updates.slice().reverse().map(update => element("p", healthText(update)))));
    panel.append(timeline(project), issues(project));
  }

  function refresh() {
    const selected = picker.value;
    picker.replaceChildren();
    picker.hidden = true;
    panel.replaceChildren(element("p", "Loading projects…"));
    return run(() => api("/projects"), ({projects = []}) => {
      picker.hidden = !projects.length;
      for (const project of projects) picker.add(new Option(project.name, project.id));
      if (projects.length) show(projects.find(item => item.id === selected) || projects[0]);
      else create();
    });
  }

  picker.onchange = () => {
    panel.replaceChildren();
    run(() => api("/projects/" + encodeURIComponent(picker.value)), show);
  };
  dialog.querySelector("#newProject").onclick = create;
  dialog.querySelector("#refreshProjects").onclick = refresh;
  dialog.onclose = () => {
    ++generation;
    picker.replaceChildren();
    panel.replaceChildren();
  };
  return {open() { dialog.showModal(); return refresh(); }};
}
