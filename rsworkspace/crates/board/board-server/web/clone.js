const kinds = ["text", "number", "date", "singleSelect", "multiSelect"];

function addField(root, name, input) {
  const label = document.createElement("label");
  label.append(document.createTextNode(name), input);
  root.append(label);
}

function editFields(root, values, definitions, shared) {
  const entries = new Map();
  for (const item of definitions) {
    const kind = kinds.find(k => shared ? item.field?.[k] : item[k + "Field"]);
    if (!kind) continue;
    const rule = shared ? item.field[kind] : item[kind + "Field"];
    const options = (rule.options || []).map(o => shared ? [o.id,o.name] : [o,o]);
    entries.set(shared ? item.id : item.name, {name:item.name,kind,options});
  }
  for (const [id,value] of Object.entries(values || {})) {
    if (!entries.has(id)) entries.set(id,{name:id,kind:Object.keys(value)[0],options:[]});
  }
  const controls = [];
  for (const [id,{name,kind,options}] of entries) {
    const original = values?.[id]?.[kind];
    let input;
    if (kind === "singleSelect" || kind === "multiSelect") {
      input = document.createElement("select");
      input.multiple = kind === "multiSelect";
      if (!input.multiple) input.add(new Option("None",""));
      const chosen = new Set(input.multiple ? (original?.values || []) : [original]);
      for (const value of chosen) if (value && !options.some(([id]) => id === value)) options.push([value,value]);
      for (const [id,name] of options) input.add(new Option(name,id,false,chosen.has(id)));
    } else {
      input = document.createElement("input");
      input.type = kind;
      if (kind === "number") input.step = "any";
      input.value = original ?? "";
    }
    addField(root, (shared ? "Shared field: " : "Board field: ") + name, input);
    controls.push([id,kind,input]);
  }
  return () => Object.fromEntries(controls.filter(([, ,el]) => el.value !== "").map(([id,kind,el]) => [
    id, {[kind]:el.multiple ? {values:[...el.selectedOptions].map(opt => opt.value)} : kind === "number" ? el.valueAsNumber : el.value}
  ]));
}

export function mountClone(issue, sourceBoard, api, request, openDestination, report) {
  const panel = document.querySelector("#clone");
  const target = document.querySelector("#cloneDestination");
  const editor = document.querySelector("#cloneDraft");
  target.elements.destination.value = sourceBoard;
  target.elements.channel.value = issue.channel;
  const path = "/issues/" + encodeURIComponent(issue.id);
  let proposal, readFields, readShared, type, attempt;
  function invalidate() {
    panel.dataset.generation = crypto.randomUUID();
    editor.hidden = true;
    editor.reset();
    document.querySelector("#cloneFields").replaceChildren();
    proposal = undefined;
    attempt = undefined;
  }
  function refresh(source) {
    invalidate();
    panel.hidden = source.state !== "ISSUE_STATE_OPEN";
    panel.open = false;
  }
  refresh(issue);
  target.oninput = invalidate;
  target.onsubmit = async event => {
    event.preventDefault();
    invalidate();
    const generation = panel.dataset.generation;
    const board = target.elements.destination.value.trim(), channel = target.elements.channel.value.trim();
    const optionalEntries = async path => {
      try { return (await request(path)).entries || []; }
      catch (e) { if (e.status === 403) return []; throw e; }
    };
    try {
      const prepared = await api(path + ":prepareClone", "POST", {destinationBoardId:board,destinationChannel:channel});
      const [local,shared] = await Promise.all([
        optionalEntries("/v1alpha1/boards/" + encodeURIComponent(board) + "/metadata?kind=METADATA_KIND_FIELD"),
        optionalEntries("/v1alpha1/issue-definitions?" + new URLSearchParams({boardId:board,channel}))
      ]);
      if (panel.dataset.generation !== generation) return;
      proposal = prepared;
      const draft = proposal.draft;
      for (const name of ["title","body","milestone","issueType"]) editor.elements[name].value = draft[name] || "";
      for (const name of ["labels","assignees"]) editor.elements[name].value = (draft[name] || []).join(", ");
      const root = document.querySelector("#cloneFields");
      root.replaceChildren();
      type = document.createElement("select");
      type.add(new Option("None",""));
      for (const entry of shared.filter(d => d.issueType)) type.add(new Option(entry.name,entry.id));
      if (draft.tenantTypeId && ![...type.options].some(option => option.value === draft.tenantTypeId)) type.add(new Option(draft.tenantTypeId,draft.tenantTypeId));
      type.value = draft.tenantTypeId || "";
      addField(root, "Clone shared issue type", type);
      readFields = editFields(root,draft.fields,local,false);
      readShared = editFields(root,draft.tenantFields,shared,true);
      editor.hidden = false;
      editor.elements.title.focus();
    } catch (e) { if (generation === panel.dataset.generation) report(e.message,true); }
  };
  editor.onsubmit = async event => {
    event.preventDefault();
    if (!proposal || editor.hidden) return;
    const draft = {...proposal.draft, fields:readFields(), tenantFields:readShared()};
    for (const name of ["title","body"]) draft[name] = editor.elements[name].value;
    for (const name of ["milestone","issueType"]) draft[name] = editor.elements[name].value.trim() || undefined;
    for (const name of ["labels","assignees"]) draft[name] = editor.elements[name].value.split(",").map(s => s.trim()).filter(Boolean);
    draft.tenantTypeId = type.value || undefined;
    const fingerprint = JSON.stringify(draft);
    if (attempt?.fingerprint !== fingerprint) attempt = {fingerprint,key:crypto.randomUUID()};
    draft.idempotencyKey = attempt.key;
    const button = editor.querySelector("button");
    button.disabled = true;
    try {
      const copy = await api(path + ":clone","POST",{sourceRevision:proposal.sourceRevision,draft});
      await openDestination({boardId:draft.boardId,issueId:copy.id});
    } catch (e) { report(e.message,true); } finally { button.disabled = false; }
  };
  return refresh;
}
