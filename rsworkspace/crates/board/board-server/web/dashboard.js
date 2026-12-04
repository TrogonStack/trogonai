export function dashboard(request, openIssue) {
  const panel = document.querySelector("#dashboard");
  const form = panel.querySelector("form");
  const results = panel.querySelector(".inbox-results");
  const saved = panel.querySelector(".inbox-views");
  const feedback = panel.querySelector("[role=status]");
  const more = panel.querySelector(".inbox-more");
  const duplicate = panel.querySelector(".inbox-duplicate");
  const remove = panel.querySelector(".inbox-remove");
  let token, current, next, version = 0, session = 0;
  function action(label, run) {
    const button = document.createElement("button");
    button.type = "button"; button.textContent = label;
    button.onclick = () => perform(button, run);
    return button;
  }
  async function perform(trigger, run) {
    const activeSession = session;
    trigger.disabled = true; feedback.textContent = "";
    try { await run(); } catch (error) { if (session === activeSession) feedback.textContent = error.message; }
    finally { trigger.disabled = false; }
  }
  async function api(path, method, data) {
    const activeSession = session;
    const result = await request("/v1" + path, token, method, data);
    if (session !== activeSession) throw new DOMException("Dashboard closed","AbortError");
    return result;
  }
  async function load(append = false) {
    const generation = ++version;
    const page = await api("/issues:search","POST",{inbox:form.elements.inbox.value,query:form.elements.query.value,
      filter:current?.filter,pageSize:30,pageToken:append ? next : undefined});
    if (generation !== version || !panel.open) return;
    if (!append) results.replaceChildren();
    for (const record of page.issues || []) {
      const issue = record.issue;
      const link = action(record.boardName + " #" + issue.number + " · " + issue.title, async () => {
        await openIssue(record.boardId, issue.id, token);
        panel.close();
      });
      const item = document.createElement("li");
      item.append(link); results.append(item);
    }
    if (!results.children.length) feedback.textContent = "No matching issues.";
    next = page.nextPageToken;
    more.hidden = !next;
  }
  function selectView(view) {
    current = view;
    form.elements.inbox.value = view.inbox || "ISSUE_INBOX_SCOPE_ALL";
    form.elements.query.value = view.query || "";
    form.elements.name.value = view.name;
    form.elements.icon.value = view.icon || "";
    form.elements.description.value = view.description || "";
    duplicate.hidden = remove.hidden = false;
  }
  async function views() {
    const {views = []} = await api("/dashboard/views");
    saved.replaceChildren();
    for (const view of views) {
      const button = action(view.name, async () => {
        selectView(view);
        await load();
      });
      button.setAttribute("aria-label",view.name);
      if (view.icon) {
        const glyph = document.createElement("span");
        glyph.setAttribute("aria-hidden","true"); glyph.textContent = view.icon + " ";
        button.prepend(glyph);
      }
      if (view.description) { button.title = view.description; button.setAttribute("aria-description",view.description); }
      saved.append(button);
    }
  }
  function reset() {
    current = undefined; form.reset(); duplicate.hidden = remove.hidden = true;
  }
  form.onsubmit = event => { event.preventDefault(); perform(event.submitter, () => load()); };
  more.onclick = () => perform(more, () => load(true));
  const save = panel.querySelector(".inbox-save");
  save.onclick = () => perform(save, async () => {
    const name = form.elements.name.value.trim();
    if (!name) { form.elements.name.focus(); throw Error("Enter a view name."); }
    const id = current?.viewId || crypto.randomUUID();
    const view = await api("/dashboard/views/" + id, "PUT", {name, query:form.elements.query.value,
      description:form.elements.description.value, icon:form.elements.icon.value.trim(),
      layout:current?.layout || "list", inbox:form.elements.inbox.value, filter:current?.filter, ifRevision:current?.revision || "0"});
    selectView(view); await views();
    feedback.textContent = "Personal view saved.";
  });
  duplicate.onclick = () => perform(duplicate, async () => {
    if (!current) return;
    const view = await api("/dashboard/views/" + encodeURIComponent(current.viewId) + ":duplicate","POST",{
      ifRevision:current.revision, newViewId:crypto.randomUUID(),
    });
    selectView(view); await views(); await load(); feedback.textContent = "Personal view duplicated.";
  });
  remove.onclick = () => perform(remove, async () => {
    if (!current || !confirm("Delete this personal view?")) return;
    await api("/dashboard/views/" + encodeURIComponent(current.viewId) + "?ifRevision=" + current.revision, "DELETE");
    reset(); await views(); await load();
  });
  const clear = panel.querySelector(".inbox-new");
  clear.onclick = () => perform(clear, async () => { reset(); await load(); });
  panel.onclose = () => { token = undefined; session++; version++; saved.replaceChildren(); results.replaceChildren(); reset(); };
  return async credential => {
    const activeSession = ++session;
    token = credential; reset(); feedback.textContent = "";
    panel.showModal();
    try { await views(); await load(); }
    catch (error) { if (session === activeSession) feedback.textContent = error.message; }
  };
}
