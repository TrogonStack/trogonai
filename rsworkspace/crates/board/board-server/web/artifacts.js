import { encodeUploads, validateUploads } from "./forms.js";
import { renderMarkdown, webLink } from "./markdown.js";
const kinds = {
  ISSUE_ARTIFACT_KIND_GENERIC: "Note",
  ISSUE_ARTIFACT_KIND_LINK: "Link",
  ISSUE_ARTIFACT_KIND_PLAN: "Plan",
  ISSUE_ARTIFACT_KIND_EMBEDDED_HTML: "HTML",
};

function node(tag, text) {
  const item = document.createElement(tag);
  if (text !== undefined) item.textContent = text;
  return item;
}

// Rebuild the preview from inert markup to keep navigation and script execution outside the frame.
const previewTags = new Set("div span section article button output p br h1 h2 h3 h4 h5 h6 strong em b i s u sub sup ul ol li dl dt dd blockquote pre code hr table thead tbody tr th td caption details summary label select option textarea".split(" "));
const omitted = new Set("script style template svg math iframe object embed link meta base img audio video source track".split(" "));
function previewMarkup(source) {
  const template = node("template");
  template.innerHTML = source;
  const clean = node("div");
  const scripts = template.content.querySelector("script,[onclick],[oninput],[onchange]") !== null;
  function identify(input, copy) {
    if (/^[A-Za-z][A-Za-z0-9_.:-]{0,63}$/.test(input.id)) copy.id = input.id;
  }
  function copy(input, target, depth) {
    if (input.nodeType === Node.TEXT_NODE) {
      target.append(document.createTextNode(input.textContent));
      return;
    }
    if (input.nodeType !== Node.ELEMENT_NODE) return;
    if (omitted.has(input.localName)) return;
    if (depth >= 64) {
      target.append(document.createTextNode(input.textContent));
      return;
    }
    let parent = target;
    if (previewTags.has(input.localName)) {
      parent = node(input.localName);
      identify(input,parent);
      if (input.localName === "label" && input.htmlFor) parent.htmlFor = input.htmlFor;
      if (input.localName === "details") parent.open = input.hasAttribute("open");
      if (input.localName === "option") {
        parent.defaultSelected = input.hasAttribute("selected");
        if (input.hasAttribute("value")) parent.value = input.value;
      }
      if (input.localName === "select") parent.multiple = input.hasAttribute("multiple");
      target.append(parent);
    } else if (input.localName === "input") {
      const type = input.getAttribute("type") || "text";
      if (["text","number","range","checkbox","radio","date","color"].includes(type)) {
        const control = node("input");
        identify(input,control);
        control.type = type;
        control.defaultValue = input.getAttribute("value") || "";
        control.defaultChecked = input.hasAttribute("checked");
        if (type === "number" || type === "range" || type === "date") {
          for (const attr of ["min","max","step"]) {
            if (input.hasAttribute(attr)) control.setAttribute(attr,input.getAttribute(attr));
          }
        }
        if (type === "radio") control.name = input.getAttribute("name") || "";
        target.append(control);
      }
      return;
    }
    for (const child of input.childNodes) copy(child, parent, depth + 1);
  }
  for (const child of template.content.childNodes) copy(child, clean, 0);
  return {markup: clean.innerHTML, scripts};
}

function preview(artifact, loadMedia) {
  if (artifact.kind === "ISSUE_ARTIFACT_KIND_EMBEDDED_HTML") {
    const panel = node("div"), content = node("div");
    const source = button("Source"), render = button("Preview");
    const status = node("p"); status.setAttribute("role","status");
    function showSource() {
      content.replaceChildren(node("pre",artifact.body)); status.textContent = "";
      source.disabled = true; render.disabled = false;
    }
    render.onclick = () => {
      const preview = previewMarkup(artifact.body);
      source.disabled = false; render.disabled = true;
      status.textContent = preview.scripts ? "Showing HTML controls. This server has script execution disabled." : "";
      const frame = node("iframe");
      frame.title = artifact.name + " preview"; frame.setAttribute("sandbox","");
      frame.referrerPolicy = "no-referrer";
      frame.srcdoc = '<!doctype html><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src \'none\'; base-uri \'none\'; form-action \'none\'">' + preview.markup;
      content.replaceChildren(frame);
    };
    source.onclick = showSource;
    showSource();
    panel.append(source, render, status, content);
    return panel;
  }
  if (artifact.kind === "ISSUE_ARTIFACT_KIND_GENERIC" || artifact.kind === "ISSUE_ARTIFACT_KIND_PLAN") {
    return renderMarkdown(artifact.body, artifact.attachments, id => loadMedia(artifact, id));
  }
  if (artifact.kind === "ISSUE_ARTIFACT_KIND_LINK") {
    const url = webLink(artifact.body);
    if (url) {
      const link = node("a", artifact.body);
      link.href = url.href;
      link.target = "_blank";
      link.rel = "noopener noreferrer";
      return link;
    }
  }
  return node("pre", artifact.body);
}

function control(label, input) {
  const field = node("label", label);
  field.append(input);
  return field;
}
function button(text) {
  const b = node("button", text);
  b.type = "button";
  return b;
}

export async function mountArtifacts(root, issue, api, board, revealArtifact, revealVersion) {
  const path = "/issues/" + encodeURIComponent(issue.id) + "/artifacts";
  const loadMedia = (artifact, id) => api(path + "/" + artifact.number + "/versions/" + artifact.revision + "/media/" + encodeURIComponent(id));
  const panel = node("div");
  const list = node("div");
  const editor = node("div");
  const status = node("p");
  status.setAttribute("role", "status");
  const add = button("Add artifact");
  const more = button("Load more artifacts");
  more.hidden = true;
  panel.append(node("h3", "Artifacts"), list, more, add, editor, status);
  root.replaceChildren(panel);
  let next, orderToken, draggedNumber;
  function permalink(artifact, revision) {
    const url = new URL("/board", location.origin);
    url.searchParams.set("board", board);
    url.searchParams.set("issue", issue.id);
    url.searchParams.set("artifact", artifact.number);
    if (revision) url.searchParams.set("version", revision);
    const link = node("a", revision ? "Version permalink" : "Permalink");
    link.href = url.href;
    return link;
  }
  async function perform(trigger, work) {
    trigger.disabled = true;
    status.textContent = "";
    try { await work(); } catch (e) { status.textContent = e.message; }
    finally { trigger.disabled = false; }
  }
  function edit(artifact) {
    const form = node("form");
    const kind = node("select");
    for (const [value, label] of Object.entries(kinds)) kind.add(new Option(label, value));
    if (!artifact) form.append(control("Type", kind));
    const name = node("input");
    name.required = true;
    name.maxLength = 1024;
    name.value = artifact?.name || "";
    const body = node("textarea");
    body.required = true;
    body.rows = 5;
    body.value = artifact?.body || "";
    const files = node("input");
    files.type = "file";
    files.multiple = true;
    files.accept = "image/png,image/jpeg,image/gif,image/webp,video/mp4,video/webm";
    const uploads = control("Attach images or videos", files);
    function updateFields() {
      uploads.hidden = !["ISSUE_ARTIFACT_KIND_GENERIC","ISSUE_ARTIFACT_KIND_PLAN"].includes(artifact?.kind || kind.value);
      if (uploads.hidden) files.value = "";
      body.required = !files.files.length;
    }
    kind.onchange = files.onchange = updateFields;
    updateFields();
    const cancel = button("Cancel");
    cancel.onclick = () => { editor.replaceChildren(); add.focus(); };
    const save = node("button", artifact ? "Save artifact" : "Create artifact");
    const actions = node("div");
    actions.className = "actions";
    actions.append(cancel, save);
    form.append(control("Name", name), control("Content", body), uploads, actions);
    let previous, key;
    form.onsubmit = event => {
      event.preventDefault();
      perform(save, async () => {
        const data = {name: name.value, body: body.value};
        if (files.files.length) {
          validateUploads(Array.from(files.files));
          data.attachments = await encodeUploads(files.files);
          if (artifact && artifact.body === body.value) delete data.body;
        }
        if (artifact) data.ifRevision = artifact.revision;
        else data.kind = kind.value;
        const fingerprint = JSON.stringify(data);
        if (fingerprint !== previous) { key = crypto.randomUUID(); previous = fingerprint; }
        data.idempotencyKey = key;
        await api(artifact ? path + "/" + artifact.number : path, artifact ? "PATCH" : "POST", data);
        editor.replaceChildren();
        await load(false);
        add.focus();
      });
    };
    editor.replaceChildren(form);
    name.focus();
  }
  function historyPanel(artifact) {
    const history = node("details");
    history.append(node("summary","Version history"));
    const versions = node("div"), detail = node("div"), older = button("More versions");
    const versionPath = path + "/" + artifact.number + "/versions";
    let cursor, initialized = false;
    async function showVersion(revision) {
      const record = await api(versionPath + "/" + encodeURIComponent(revision));
      const timestamp = new Date(Number(record.updatedAtMs)).toLocaleString();
      detail.replaceChildren(node("p","Version "+record.revision+" · "+record.updatedBy+" · "+timestamp),preview(record, loadMedia),permalink(artifact, record.revision));
      if (record.revision !== artifact.revision) {
        const restore = button("Restore this version");
        const key = crypto.randomUUID();
        restore.onclick = () => perform(restore,async () => {
          await api(versionPath+"/"+record.revision+":restore","POST",{ifRevision:artifact.revision,idempotencyKey:key});
          await load(false);
        });
        detail.append(restore);
      }
    }
    async function loadVersions() {
      const page = await api(versionPath + (cursor ? "?afterRevision="+cursor : ""));
      for (const version of page.versions || []) {
        const label = button("Version " + version.revision + " · " + version.name);
        label.onclick = () => perform(label,() => showVersion(version.revision));
        versions.append(label);
      }
      cursor = page.nextAfterRevision;
      older.hidden = !cursor;
    }
    older.hidden = true;
    older.onclick = () => perform(older,loadVersions);
    history.ontoggle = () => {
      if (history.open && !initialized) {
        initialized = true;
        perform(older,async () => {
          await loadVersions();
          if (artifact.number === revealArtifact && revealVersion) await showVersion(revealVersion);
        });
      }
    };
    history.append(versions,older,detail);
    if (artifact.number === revealArtifact && revealVersion) history.open = true;
    return history;
  }
  function row(artifact) {
    const details = node("details");
    const summary = node("summary",artifact.name+" · "+kinds[artifact.kind]);
    summary.draggable = true;
    summary.ondragstart = event => {draggedNumber=artifact.number; event.dataTransfer.setData("text/plain",artifact.number);};
    summary.ondragend = () => {draggedNumber=null;};
    const move = async beforeNumber => {
      await api(path+"/"+artifact.number+":move","POST",{beforeNumber,ifOrder:orderToken});
      await load(false);
    };
    details.ondragover = event => {if(draggedNumber) event.preventDefault();};
    details.ondrop = event => {
      if(!draggedNumber) return;
      event.preventDefault();
      const number=draggedNumber;
      perform(summary,async () => {
        await api(path+"/"+number+":move","POST",{beforeNumber:artifact.number,ifOrder:orderToken});
        await load(false);
      });
    };
    details.append(summary);
    let loaded = false;
    details.ontoggle = () => {
      if (!details.open || loaded) return;
      loaded = true;
      const change = button("Edit");
      change.onclick = () => edit(artifact);
      const remove = button("Delete");
      const key = crypto.randomUUID();
      remove.onclick = () => {
        if (!confirm("Delete this artifact?")) return;
        perform(remove, async () => {
          await api(path + "/" + artifact.number + "?ifRevision=" + artifact.revision + "&idempotencyKey=" + key, "DELETE");
          if (artifact.number === revealArtifact) revealArtifact=null;
          editor.replaceChildren();
          await load(false);
        });
      };
      const link = permalink(artifact);
      const moveForm = node("form");
      const anchor = node("input");
      anchor.type = "number"; anchor.min = "1"; anchor.placeholder = "End of list";
      const moveButton = node("button","Move artifact");
      moveForm.append(control("Move before artifact number",anchor),moveButton);
      moveForm.onsubmit = event => {event.preventDefault(); perform(moveButton,() => move(anchor.value || undefined));};
      details.append(node("p","Artifact #" + artifact.number),preview(artifact, loadMedia),change,remove,link,historyPanel(artifact),moveForm);
    };
    return details;
  }
  async function load(append) {
    const query = new URLSearchParams({order:"manual"});
    if(append) {query.set("afterNumber",next); query.set("ifOrder",orderToken);}
    const result = await api(path+"?"+query);
    orderToken=result.orderToken;
    if (!append) list.replaceChildren();
    const items = result.artifacts || [];
    if (!append && revealArtifact && !items.some(a => a.number === revealArtifact)) {
      items.unshift(await api(path + "/" + encodeURIComponent(revealArtifact)));
    }
    for (const artifact of items) {
      if (append && artifact.number === revealArtifact) continue;
      const item = row(artifact);
      list.append(item);
      if (artifact.number === revealArtifact) item.open = true;
    }
    if (!list.children.length) list.append(node("p", "No artifacts yet."));
    next = result.nextAfterNumber;
    more.hidden = !next;
  }
  add.onclick = () => edit();
  more.onclick = () => perform(more, () => load(true));
  await perform(more, () => load(false));
}
