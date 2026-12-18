let session;
let dialog;
let opener;
let renderGeneration = 0;

function node(tag, text, attributes = {}) {
  const element = document.createElement(tag);
  if (text !== undefined) element.textContent = text;
  for (const [key, value] of Object.entries(attributes)) element.setAttribute(key, value);
  return element;
}

function button(title, action) {
  const element = node("button", title, { type: "button" });
  element.addEventListener("click", () => safely(action));
  return element;
}

async function safely(action) {
  const status = dialog?.querySelector("[role=alert]");
  if (status) status.textContent = "";
  try { await action(); }
  catch (error) {
    const target = dialog?.querySelector("[role=alert]");
    if (target) target.textContent = error.message || String(error);
  }
}

function field(parent, title, input) {
  const label = node("label");
  label.append(node("span", title), input);
  parent.append(label);
  return input;
}

const actionFields = {
  take: [],
  reassign: [["Reviewer", "reviewer"]],
  accept: [["Classification", "classification"], ["Assignee", "assignee"]],
  decline: [["Reason", "reason"]],
  snooze: [["Snooze minutes", "minutes"]],
  duplicate: [["Canonical issue", "target"]],
};

function controls(entry, refresh) {
  const area = node("div");
  area.className = "triage-controls";
  if (entry.state === "accepted" || entry.state === "declined" || entry.state === "duplicate") {
    return area;
  }
  const select = node("select", undefined, { "aria-label": "Triage action" });
  select.append(new Option("Choose action", ""));
  for (const [value, label] of [
    ["take", "Take"], ["reassign", "Reassign"], ["accept", "Accept"],
    ["decline", "Decline"], ["snooze", "Snooze"], ["duplicate", "Mark duplicate"],
  ]) select.add(new Option(label, value));
  const fields = node("div");
  const apply = button("Apply", async () => {
    const action = select.value;
    if (!action) return;
    const values = {};
    for (const input of fields.querySelectorAll("input")) values[input.name] = input.value.trim();
    const base = "/triage/" + encodeURIComponent(entry.id);
    if (action === "take") await session.api(base + ":take", "POST", { ifRevision: entry.revision });
    if (action === "reassign") {
      await session.api(base + ":reassign", "POST", { ifRevision: entry.revision, reviewer: values.reviewer });
    }
    if (action === "accept") {
      await session.api(base + ":accept", "POST", {
        ifRevision: entry.revision,
        classification: values.classification,
        assignee: values.assignee,
      });
    }
    if (action === "decline") {
      await session.api(base + ":decline", "POST", { ifRevision: entry.revision, reason: values.reason });
    }
    if (action === "snooze") {
      const minutes = Number(values.minutes);
      if (!Number.isFinite(minutes) || minutes <= 0) throw Error("Enter a positive number of minutes.");
      await session.api(base + ":snooze", "POST", {
        ifRevision: entry.revision,
        untilMs: Date.now() + minutes * 60_000,
      });
    }
    if (action === "duplicate") {
      await session.api(base + ":duplicate", "POST", { ifRevision: entry.revision, target: values.target });
    }
    await refresh();
    await render();
  });
  select.addEventListener("change", () => {
    fields.replaceChildren();
    for (const [label, name] of actionFields[select.value] || []) {
      const input = node("input", undefined, { name });
      input.required = true;
      if (name === "minutes") input.type = "number";
      field(fields, label, input);
    }
  });
  area.append(field(area, "Action", select), fields, apply);
  return area;
}

async function render() {
  const generation = ++renderGeneration;
  const view = dialog.querySelector("[name=view]").value;
  const data = await session.api("/triage?" + new URLSearchParams({ view }));
  if (generation !== renderGeneration) return;
  const list = dialog.querySelector(".triage-list");
  list.replaceChildren();
  const entries = data.entries || [];
  if (!entries.length) list.append(node("p", "No triage entries in this queue."));
  for (const entry of entries) {
    const row = node("article");
    row.className = "triage-entry";
    const heading = node("h3", entry.issueId);
    try {
      const issue = await session.api("/issues/" + encodeURIComponent(entry.issueId));
      heading.textContent = "#" + issue.number + " " + issue.title;
    } catch {
      // The queue still shows the stable issue ID when the issue is unavailable.
    }
    if (generation !== renderGeneration) return;
    const details = [
      "State: " + entry.state,
      "Reviewer: " + (entry.reviewer || "Unassigned"),
      entry.ruleId ? "Rule: " + entry.ruleId : "",
      entry.snoozedUntilMs ? "Returns: " + new Date(Number(entry.snoozedUntilMs)).toLocaleString() : "",
      entry.decision?.outcome ? "Decision: " + entry.decision.outcome : "",
      entry.decision?.reason ? "Reason: " + entry.decision.reason : "",
    ].filter(Boolean).join(" · ");
    row.append(heading, node("p", details));
    row.append(controls(entry, session.refresh));
    list.append(row);
  }
}

export function mountTriage(api, refresh) {
  session = { api, refresh };
  const create = document.querySelector("#new");
  if (!create || opener?.isConnected) return;
  dialog = node("dialog", undefined, { "aria-labelledby": "triage-title" });
  dialog.id = "triage";
  const heading = node("h2", "Triage", { id: "triage-title" });
  const status = node("p", "", { role: "alert", "aria-live": "polite" });
  const view = node("select", undefined, { name: "view", "aria-label": "Queue" });
  for (const [value, label] of [
    ["active", "Active"], ["unassigned", "Unassigned"],
    ["snoozed", "Snoozed"], ["all", "All entries"],
  ]) view.add(new Option(label, value));
  view.addEventListener("change", () => safely(render));
  const list = node("div");
  list.className = "triage-list";
  const close = button("Close", () => dialog.close());
  const controlsRow = node("div", undefined, { class: "triage-filters" });
  controlsRow.append(field(controlsRow, "Queue", view));
  dialog.append(heading, status, controlsRow, list, close);
  document.body.append(dialog);
  opener = button("Triage", async () => {
    dialog.showModal();
    await render();
  });
  create.insertAdjacentElement("afterend", opener);
}
