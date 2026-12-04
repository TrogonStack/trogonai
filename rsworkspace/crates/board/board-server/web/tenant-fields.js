function labelFor(name, control) {
  const label = document.createElement("label");
  label.append(document.createTextNode(name), control);
  return label;
}

function select(options, current, currentLabel) {
  const control = document.createElement("select");
  control.add(new Option("None", ""));
  for (const item of options) {
    const option = new Option(item.name, item.id);
    option.title = item.description || "";
    control.add(option);
  }
  if (current && !options.some(item => item.id === current)) {
    const retired = new Option(currentLabel || current, current);
    retired.disabled = true;
    control.add(retired);
  }
  control.value = current || "";
  return control;
}

export function tenantFieldControls(form, issue, entries, bulk = false) {
  form.replaceChildren();
  const types = entries.filter(item => item.issueType);
  const type = select(types, issue.tenantTypeId, issue.tenantTypeName);
  if (bulk) type.options[0].text = "Keep current type";
  const clearType = new Option("Clear shared type","");
  if (bulk) type.add(clearType);
  if (types.length) form.append(labelFor("Shared issue type", type));
  const pinned = document.createElement("div");
  const other = document.createElement("details");
  const summary = document.createElement("summary");
  summary.textContent = "More fields";
  other.append(summary);
  form.append(pinned, other);
  const fields = [];
  for (const {id, name, field} of entries.filter(item => item.field)) {
    const kind = ["text", "number", "date", "singleSelect", "multiSelect"].find(key => Object.hasOwn(field, key));
    const original = issue.tenantFields?.[id]?.[kind];
    let control, description, clear;
    if (kind === "multiSelect") {
      control = document.createElement("select");
      control.multiple = true;
      const chosen = new Set(original?.values || []);
      const available = field.multiSelect.options || [];
      const retained = (issue.tenantSelectedOptions?.[id]?.options || []).filter(item => item.retired);
      for (const item of [...available, ...retained]) {
        const option = new Option(item.name + (item.retired ? " (retired)" : ""), item.id, false, chosen.has(item.id));
        option.title = item.description || "";
        control.add(option);
      }
      control.addEventListener("change", () => {
        for (const option of control.options) {
          if (!option.selected && retained.some(item => item.id === option.value)) option.disabled = true;
        }
      });
      clear = document.createElement("button");
      clear.type = "button";
      clear.textContent = "Clear " + name;
      clear.onclick = () => { control.selectedIndex = -1; control.dispatchEvent(new Event("change")); };
    } else if (kind === "singleSelect") {
      const options = field.singleSelect.options || [];
      control = select(options, original, issue.tenantOptionNames?.[id]);
      description = document.createElement("small");
      const update = () => {
        const option = options.find(value => value.id === control.value);
        description.textContent = option?.description || "";
        description.style.borderInlineStart = option?.color ? "0.4em solid #" + option.color.replace(/^#/, "") : "";
        description.style.paddingInlineStart = option?.color ? "0.4em" : "";
      };
      update();
      control.addEventListener("change", update);
    } else {
      control = document.createElement("input");
      control.type = kind;
      if (kind === "number") control.step = "any";
      control.value = original ?? "";
    }
    const label = labelFor(name, control);
    control.setAttribute("aria-label", name);
    if (description) label.append(description);
    const container = document.createElement("div");
    container.append(label);
    if (clear) container.append(clear);
    const read = () => control.multiple ? Array.from(control.selectedOptions, option => option.value).sort() : control.value;
    let apply;
    if (bulk) {
      apply = document.createElement("input");
      apply.type = "checkbox";
      container.prepend(labelFor("Apply " + name, apply));
      control.addEventListener("change", () => { apply.checked = true; });
    }
    fields.push({id, field, control, label:container, kind, read, original:read(), apply});
  }
  function arrange() {
    for (const {id, field, control, label} of fields) {
      const pinnedForType = issue.id && type.value === (issue.tenantTypeId || "")
        ? issue.pinnedTenantFieldIds?.includes(id)
        : type.value ? field.pinnedTypeIds?.includes(type.value) : field.pinUntyped;
      (pinnedForType || control.value !== "" ? pinned : other).append(label);
    }
    other.hidden = other.children.length === 1;
  }
  type.addEventListener("change", arrange);
  arrange();
  return () => {
    const patch = {};
    if (clearType.selected && bulk) patch.clearTenantType = {};
    else if (type.value !== (issue.tenantTypeId || "")) {
      if (type.value) patch.tenantTypeId = type.value;
      else patch.clearTenantType = {};
    }
    for (const {id, control, kind, read, original, apply} of fields) {
      const value = read();
      if (bulk ? !apply.checked : JSON.stringify(value) === JSON.stringify(original)) continue;
      if (!value.length) (patch.clearTenantFields ??= []).push(id);
      else if (control.multiple) (patch.tenantFields ??= Object.create(null))[id] = {multiSelect:{values:value}};
      else (patch.tenantFields ??= Object.create(null))[id] = {[kind]: kind === "number" ? control.valueAsNumber : control.value};
    }
    return patch;
  };
}

export function renderTenantFields(root, issue, entries, save, failed) {
  root.replaceChildren();
  if (!entries.length) return;
  const heading = document.createElement("h3");
  heading.textContent = "Shared issue fields";
  const form = document.createElement("form");
  root.append(heading, form);
  const read = tenantFieldControls(form, issue, entries);
  const submit = document.createElement("button");
  submit.textContent = "Save shared fields";
  form.append(submit);
  form.onsubmit = async event => {
    event.preventDefault();
    const patch = read();
    if (!Object.keys(patch).length) return;
    submit.disabled = true;
    try { await save(patch); } catch (error) { failed(error); } finally { submit.disabled = false; }
  };
}
