let session;
let dialog;
let opener;

export function validateUploads(files) {
  if (files.some(file => file.size > 256 * 1024)) throw Error("Each file must be 256 KiB or smaller.");
  if (files.length > 8 || files.reduce((size, file) => size + file.size, 0) > 512 * 1024) {
    throw Error("Choose up to eight files totaling 512 KiB or less.");
  }
}

export async function encodeUploads(files) {
  const values = [];
  for (const file of files) {
    const bytes = new Uint8Array(await file.arrayBuffer());
    let binary = "";
    for (let offset = 0; offset < bytes.length; offset += 8192) {
      binary += String.fromCharCode(...bytes.subarray(offset, offset + 8192));
    }
    values.push({name: file.name, content: btoa(binary)});
  }
  return values;
}

function node(tag, text, attributes = {}) {
  const element = document.createElement(tag);
  if (text !== undefined) element.textContent = text;
  for (const [key, value] of Object.entries(attributes)) element.setAttribute(key, value);
  return element;
}

function field(parent, title, input, hint) {
  const label = node("label");
  label.append(node("span", title), input);
  if (hint) label.append(node("small", hint));
  parent.append(label);
  return input;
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

function screen(title) {
  dialog.replaceChildren();
  const area = node("form");
  const heading = node("h2", title);
  heading.id = "issue-forms-title";
  const status = node("p", "", { role: "alert", "aria-live": "polite" });
  area.append(heading, status);
  dialog.append(area);
  return area;
}

function actions(area, ...elements) {
  const row = node("div");
  row.className = "form-actions";
  row.append(...elements);
  area.append(row);
}

function outputQuestion(area, q) {
  const label = q.required ? q.label + " (required)" : q.label;
  const defaults = q.defaultAnswer || {};
  let input;
  let read;
  if (q.multiSelect) {
    const group = node("fieldset");
    group.append(node("legend", label));
    if (q.description) group.append(node("p", q.description));
    const required = new Set(q.multiSelect.requiredOptions || []);
    const checks = (q.multiSelect.options || []).map((value) => {
      const checkbox = node("input");
      checkbox.type = "checkbox";
      checkbox.value = value;
      checkbox.checked = (defaults.choices?.values || []).includes(value);
      checkbox.required = required.has(value);
      const item = node("label");
      item.append(checkbox, document.createTextNode(value));
      group.append(item);
      return checkbox;
    });
    area.append(group);
    return () => {
      const values = checks.filter((c) => c.checked).map((c) => c.value);
      if (!values.length && q.required) throw new Error("Choose at least one option for " + q.label);
      return values.length ? { choices: { values } } : undefined;
    };
  }
  if (q.select) {
    input = node("select");
    input.append(node("option", "Choose an option", { value: "" }));
    for (const option of q.select.values || []) input.append(node("option", option, { value: option }));
    input.value = defaults.choice || "";
    read = () => input.value ? { choice: input.value } : undefined;
  } else if (q.upload) {
    input = node("input", undefined, {type: "file", multiple: ""});
    read = async () => {
      const values = await encodeUploads(input.files);
      return values.length ? { uploads: { values } } : undefined;
    };
  } else if (q.artifacts) {
    input = node("textarea");
    input.placeholder = "One issue ID and artifact number per line, separated by a space";
    input.value = (defaults.artifacts?.values || []).map((r) => r.issueId + " " + r.number).join("\n");
    read = () => {
      if (!input.value.trim()) return undefined;
      const values = input.value.trim().split(/\r?\n/).map((line) => {
        const [issueId, number, extra] = line.trim().split(/\s+/);
        if (!issueId || !/^[1-9]\d*$/.test(number || "") || extra) throw new Error("Enter an issue ID and artifact number for " + q.label);
        return { issueId, number };
      });
      return { artifacts: { values } };
    };
  } else {
    input = node(q.textarea ? "textarea" : "input");
    input.value = defaults.text || "";
    read = () => input.value ? { text: input.value } : undefined;
  }
  input.required = Boolean(q.required);
  const hint = q.upload ? [q.description, "Up to eight files per issue, 256 KiB per file and 512 KiB total."].filter(Boolean).join(" ") : q.description;
  field(area, label, input, hint);
  return read;
}

function openForm(form) {
  const area = screen(form.name);
  if (form.description) area.append(node("p", form.description));
  const title = field(area, "Issue title", node("input"));
  title.value = form.defaultTitle || "";
  title.required = true;
  if (form.body) area.append(node("p", form.body));
  const questions = [];
  for (const element of form.elements || []) {
    if (element.instructions !== undefined) area.append(node("p", element.instructions));
    if (element.question) questions.push([element.question.id, outputQuestion(area, element.question)]);
  }
  let priorInput;
  let key;
  const submit = node("button", "Create issue", { type: "submit" });
  actions(area, button("Back", choose), button("Close", () => dialog.close()), submit);
  area.addEventListener("submit", (event) => {
    event.preventDefault();
    safely(async () => {
      if (submit.disabled) return;
      submit.disabled = true;
      try {
        const files = Array.from(area.querySelectorAll("input[type=file]")).flatMap(input => Array.from(input.files));
        validateUploads(files);
        const answers = Object.create(null);
        for (const [id, read] of questions) {
          const answer = await read();
          if (answer !== undefined) answers[id] = answer;
        }
        const request = { title: title.value, answers, formRevision: form.revision };
        const encoded = JSON.stringify(request);
        if (encoded !== priorInput) { key = crypto.randomUUID(); priorInput = encoded; }
        await session.api("/issue-forms/" + encodeURIComponent(form.id) + ":submit", "POST", { ...request, idempotencyKey: key });
        await session.refresh();
        dialog.close();
      } finally { submit.disabled = false; }
    });
  });
}

function editForm(existing) {
  const area = screen(existing ? "Edit issue form" : "Publish issue form");
  const id = field(area, "Form ID", node("input"));
  id.value = existing?.id || "";
  id.pattern = "[A-Za-z0-9_-]+";
  id.required = true;
  id.readOnly = Boolean(existing);
  const source = field(area, "Form definition (JSON)", node("textarea"));
  source.rows = 15;
  source.required = true;
  source.value = JSON.stringify(existing || {
    name: "Bug report", channel: "", description: "", defaultTitle: "",
    elements: [
      { question: { id: "details", label: "What happened?", required: true, textarea: {} } },
      { question: { id: "evidence", label: "Supporting files", upload: {} } },
    ],
  }, null, 2);
  const save = node("button", existing ? "Save changes" : "Publish", { type: "submit" });
  actions(area, button("Back", choose), save);
  if (existing) actions(area, button("Delete form", () => {
    const confirmation = screen("Delete " + existing.name + "?");
    actions(confirmation, button("Keep form", () => editForm(existing)), button("Delete form", async () => {
      await session.api("/issue-forms/" + encodeURIComponent(existing.id) + "?ifRevision=" + encodeURIComponent(existing.revision), "DELETE");
      await choose();
    }));
  }));
  area.addEventListener("submit", (event) => {
    event.preventDefault();
    safely(async () => {
      const form = JSON.parse(source.value);
      await session.api("/issue-forms/" + encodeURIComponent(id.value), "PUT", { form, ifRevision: existing?.revision || "0" });
      await choose();
    });
  });
}

async function choose() {
  const area = screen("Issue forms");
  const data = await session.api("/issue-forms");
  const entries = data.forms || [];
  if (!entries.length) area.append(node("p", "No issue forms are available on this board."));
  for (const form of entries) {
    const row = node("div");
    row.append(button(form.name, () => openForm(form)), button("Edit " + form.name, () => editForm(form)));
    if (form.description) row.append(node("p", form.description));
    area.append(row);
  }
  actions(area, button("Publish form", () => editForm()), button("Close", () => dialog.close()));
}

export function mountIssueForms(api, refresh) {
  session = { api, refresh };
  const create = document.querySelector("#new");
  if (!create || opener?.isConnected) return;
  dialog = node("dialog", undefined, { "aria-labelledby": "issue-forms-title" });
  dialog.id = "issue-forms";
  document.body.append(dialog);
  opener = button("Issue forms", async () => {
    dialog.showModal();
    await choose();
  });
  create.insertAdjacentElement("afterend", opener);
}
