function labeled(text, control) {
  const label = document.createElement("label");
  label.append(text,control);
  return label;
}

export async function mountMetadata(root, form, api, report) {
  root.replaceChildren();
  const details = document.createElement("details");
  const summary = document.createElement("summary");
  summary.textContent = "Choose or create labels and milestones";
  details.append(summary);
  root.append(details);
  const catalog = async () => (await api("/metadata")).entries || [];
  let entries;
  try { entries = await catalog(); }
  catch (error) {
    details.remove();
    if (error.status !== 403) report(error.message,true);
    return;
  }
  if (!root.contains(details)) return;
  for (const kind of ["label","milestone"]) {
    const select = document.createElement("select");
    const name = document.createElement("input");
    name.maxLength = 256;
    const create = document.createElement("button");
    create.type = "button";
    create.textContent = "Create " + kind;
    const available = () => entries.filter(entry => entry[kind] && !entry.milestone?.closed);
    const refresh = () => select.replaceChildren(new Option("Choose…",""),
      ...available().map(entry => new Option(entry.name,entry.name)));
    function choose(value) {
      if (kind === "milestone") form.elements.milestone.value = value;
      else {
        const labels = form.elements.labels.value.split(",").map(v => v.trim()).filter(Boolean);
        form.elements.labels.value = [...new Set([...labels,value])].join(", ");
      }
    }
    refresh();
    select.onchange = () => { if (select.value) choose(select.value); select.value = ""; };
    create.onclick = async () => {
      const wanted = name.value.trim();
      if (!wanted) { name.focus(); return; }
      const match = () => available().find(item => item.name.toLowerCase() === wanted.toLowerCase());
      create.disabled = true;
      try {
        let entry = match();
        if (!entry) {
          const id = kind + "-" + Array.from(crypto.getRandomValues(new Uint32Array(4)), n => n.toString(16).padStart(8,"0")).join("");
          try {
            entry = await api("/metadata/" + id,"PUT",{ifRevision:"0",entry:{name:wanted,
              [kind]:kind === "label" ? {color:"657a70"} : {}}});
            entries.push(entry);
          } catch (error) {
            if (![400,409].includes(error.status)) throw error;
            entries = await catalog();
            entry = match();
            if (!entry) throw error;
          }
        }
        if (!root.contains(details)) return;
        refresh(); choose(entry.name); name.value = "";
      } catch (error) { if (root.contains(details)) report(error.message,true); }
      finally { create.disabled = false; }
    };
    details.append(labeled("Existing " + kind,select),labeled("New " + kind + " name",name),create);
  }
}
