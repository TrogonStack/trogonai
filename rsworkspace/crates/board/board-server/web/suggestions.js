const actions = {
  addLabel: "Add label", setType: "Set issue type", addField: "Set field",
  addAssignee: "Add assignee", closeIssue: "Close issue", closeAsDuplicate: "Mark as duplicate",
};

function node(tag, text) {
  const item = document.createElement(tag);
  if (text !== undefined) item.textContent = text;
  return item;
}

function select(options) {
  const item = node("select");
  for (const [value, name] of Object.entries(options)) item.add(new Option(name, value));
  return item;
}

function field(label, input) {
  const item = node("label", label);
  item.append(input);
  return item;
}

function description(action) {
  const [kind, value] = Object.entries(action)[0];
  const display = kind === "addField" ? value.name + " = " + (value.value.multiSelect?.values?.join(", ") ?? Object.values(value.value)[0]) : value;
  return actions[kind] + " · " + String(display).replaceAll("_", " ");
}

export async function mountSuggestions(root, issue, api, applied) {
  const path = "/issues/" + encodeURIComponent(issue.id) + "/suggestions";
  const list = node("div"), status = node("p"), form = node("form"), inputs = node("div");
  status.setAttribute("role", "status");
  const kind = select(actions), value = node("input"), name = node("input");
  const type = select({text:"Text", number:"Number", date:"Date", singleSelect:"Single choice", multiSelect:"Multiple choices (comma separated)"});
  const reason = select({completed:"Completed", not_planned:"Not planned"});
  const confidence = select({"":"Unspecified", LOW:"Low", MEDIUM:"Medium", HIGH:"High"});
  const rationale = node("textarea"), submit = node("button", "Propose change");
  name.required = value.required = true;
  function configureValue() {
    value.type = kind.value === "addField" && ["number","date"].includes(type.value) ? type.value : "text";
    if (value.type === "number") value.step = "any";
  }
  function configure() {
    configureValue();
    if (kind.value === "closeIssue") inputs.replaceChildren(field("Close reason", reason));
    else if (kind.value === "addField") inputs.replaceChildren(field("Field name", name), field("Field type", type), field("Field value", value));
    else inputs.replaceChildren(field({addLabel:"Label name", setType:"Issue type", addAssignee:"Principal ID", closeAsDuplicate:"Canonical issue"}[kind.value], value));
  }
  kind.onchange = configure;
  type.onchange = configureValue;
  configure();
  form.append(field("Suggested change", kind), inputs, field("Rationale", rationale), field("Confidence", confidence), submit);
  const editor = node("details");
  editor.append(node("summary","Suggest a change"), form);
  root.replaceChildren(node("h3", "Suggestions"), list, editor, status);
  async function perform(button, fn) {
    button.disabled = true;
    status.textContent = "";
    try { await fn(); } catch (error) { status.textContent = error.message; }
    finally { button.disabled = false; }
  }
  let previous, proposalKey;
  form.onsubmit = event => {
    event.preventDefault();
    perform(submit, async () => {
      let argument = value.value.trim();
      if (kind.value === "closeIssue") argument = reason.value;
      if (kind.value === "addField") {
        const selected = type.value === "multiSelect" ? {values:value.value.split(",").map(v => v.trim()).filter(Boolean)}
          : type.value === "number" ? value.valueAsNumber : value.value;
        argument = {name:name.value.trim(), value:{[type.value]:selected}};
      }
      const request = {action:{[kind.value]:argument}, rationale:rationale.value.trim() || undefined, confidence:confidence.value || undefined};
      const fingerprint = JSON.stringify(request);
      if (fingerprint !== previous) { proposalKey = crypto.randomUUID(); previous = fingerprint; }
      await api(path,"POST",{...request,idempotencyKey:proposalKey});
      previous = undefined;
      form.reset(); configure(); editor.open = false;
      await refresh();
    });
  };
  async function refresh() {
    const {suggestions = []} = await api(path+"?state=all");
    list.replaceChildren();
    for (const item of suggestions) {
      const row = node("article");
      row.append(node("strong",description(item.action)),node("p",item.actorId + " · " + item.state + (item.confidence ? " · " + item.confidence : "")));
      if (item.rationale) row.append(node("p",item.rationale));
      if (item.resolvedBy) row.append(node("p","Reviewed by " + item.resolvedBy));
      if (item.state === "pending") {
        for (const verb of ["Approve","Dismiss"]) {
          const button = node("button",verb), key = crypto.randomUUID();
          button.type = "button";
          button.onclick = () => perform(button,async () => {
            await api(path+"/"+encodeURIComponent(item.id)+":"+verb.toLowerCase(),"POST",{idempotencyKey:key});
            if (verb === "Approve") await applied();
            else await refresh();
          });
          row.append(button);
        }
      }
      list.append(row);
    }
    if (!suggestions.length) list.append(node("p","No suggestions yet."));
  }
  await perform(submit,refresh);
}
