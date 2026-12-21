const builtIns = {
  REPOSITORY_SWIMLANE_MILESTONE: ["milestone", "No milestone"],
  REPOSITORY_SWIMLANE_ISSUE_TYPE: ["issueType", "No issue type"],
  REPOSITORY_SWIMLANE_CHANNEL: ["channel", "No channel"],
};

function selectorValue(group) {
  if (group?.tenantFieldId) return "tenant:" + group.tenantFieldId;
  if (group?.boardFieldId) return "board:" + group.boardFieldId;
}

export function configureSwimlanes(select, presentation, definitions) {
  for (const item of select.querySelectorAll("optgroup, [data-unavailable]")) item.remove();
  for (const scope of ["board", "tenant"]) {
    const fields = definitions[scope];
    const group = document.createElement("optgroup");
    group.label = scope === "board" ? "Board fields" : "Shared fields";
    for (const field of fields) group.append(new Option(field.name, scope + ":" + field.id));
    if (fields.length) select.append(group);
  }
  const value = selectorValue(presentation.multiSelectSwimlane) || presentation.swimlane || "REPOSITORY_SWIMLANE_UNSPECIFIED";
  if (![...select.options].some(option => option.value === value)) {
    const missing = new Option("Saved field (unavailable)", value);
    missing.dataset.unavailable = "true";
    select.add(missing);
  }
  select.value = value;
}
export function selectedSwimlane(value) {
  if (value.startsWith("tenant:")) return {multiSelectSwimlane:{tenantFieldId:value.slice(7)}};
  if (value.startsWith("board:")) return {multiSelectSwimlane:{boardFieldId:value.slice(6)}};
  return {swimlane:value};
}

// Membership is derived from issues the server projected for the current reader.
export function groupSwimlanes(presentation, issues, definitions) {
  const field = presentation.multiSelectSwimlane;
  const builtin = builtIns[presentation.swimlane];
  let optionsFor, order = [];
  if (field?.tenantFieldId) {
    const definition = definitions.tenant.find(item => item.id === field.tenantFieldId);
    if (!definition && !issues.some(issue => issue.tenantSelectedOptions?.[field.tenantFieldId]?.options?.length)) return {unavailable:true};
    order = (definition?.field.multiSelect.options || []).map(option => option.id);
    optionsFor = issue => issue.tenantSelectedOptions?.[field.tenantFieldId]?.options || [];
  } else if (field?.boardFieldId) {
    const definition = definitions.board.find(item => item.id === field.boardFieldId);
    if (!definition) return {unavailable:true};
    order = definition.multiSelectField.options || [];
    optionsFor = issue => (issue.fields?.[definition.name]?.multiSelect?.values || []).map(id => ({id,name:id}));
  } else if (builtin) {
    optionsFor = issue => issue[builtin[0]] ? [{id:issue[builtin[0]],name:issue[builtin[0]]}] : [];
  } else return {};

  const groups = new Map();
  for (const issue of issues) {
    let options = optionsFor(issue);
    if (!options.length) options = [{id:"",name:builtin?.[1] || "No selection"}];
    for (const option of options) {
      if (!groups.has(option.id)) groups.set(option.id,{id:option.id,name:option.name,issues:new Set()});
      groups.get(option.id).issues.add(issue.id);
    }
  }
  const rank = new Map(order.map((id,i) => [id,i]));
  const rows = [...groups.values()].sort((a,b) => {
    if (!a.id || !b.id) return Number(!a.id) - Number(!b.id);
    return (rank.get(a.id) ?? Infinity) - (rank.get(b.id) ?? Infinity) || a.name.localeCompare(b.name) || a.id.localeCompare(b.id);
  });
  return {rows};
}
