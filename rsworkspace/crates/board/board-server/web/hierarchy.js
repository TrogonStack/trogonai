export async function mountHierarchy(container, boardId, issueId, request, navigate, report) {
  const panel = document.createElement("div");
  container.hidden = true;
  container.replaceChildren(panel);

  function relationships(target) {
    return request("/v1alpha1/boards/" + encodeURIComponent(target.boardId) +
      "/issues/" + encodeURIComponent(target.issueId) + "/relationships");
  }

  function issueLink(target, prefix = "") {
    const link = document.createElement("a");
    const url = new URL("/board", location.origin);
    url.search = new URLSearchParams({board:target.boardId, issue:target.issueId});
    link.href = url.href;
    link.textContent = prefix + "#" + target.number + " " + target.title;
    link.onclick = event => {
      if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
      event.preventDefault();
      navigate(target).catch(error => report(error.message, true));
    };
    return link;
  }

  function children(data) {
    const list = document.createElement("ol");
    for (const id of data.children || []) {
      const target = data.hierarchyIssues[id];
      const row = document.createElement("li");
      if (target.closed) row.classList.add("closed-sub-issue");
      const toggle = document.createElement("button");
      const branch = document.createElement("div");
      function expanded(open) {
        branch.hidden = !open;
        toggle.setAttribute("aria-expanded", String(open));
        toggle.textContent = open ? "Collapse" : "Expand";
        toggle.setAttribute("aria-label", toggle.textContent + " sub-issues of " + target.title);
      }
      toggle.type = "button";
      expanded(false);
      toggle.onclick = async () => {
        if (!branch.hidden) {
          expanded(false);
          branch.replaceChildren();
          return;
        }
        toggle.disabled = true;
        try {
          const next = await relationships(target);
          if (!row.isConnected) return;
          if (next.children?.length) branch.replaceChildren(children(next));
          else branch.textContent = "No sub-issues";
          expanded(true);
        } catch (error) {
          if (row.isConnected) report(error.message, true);
        } finally {
          toggle.disabled = false;
        }
      };
      row.append(issueLink(target), " ", toggle, branch);
      list.append(row);
    }
    return list;
  }

  const result = await relationships({boardId, issueId});
  if (!panel.isConnected || (!result.parentIssueId && !result.children?.length)) return;
  if (result.parentIssueId) panel.append(issueLink(result.hierarchyIssues[result.parentIssueId], "Parent: "));
  if (result.children?.length) {
    const heading = document.createElement("h3");
    heading.textContent = "Sub-issues";
    const progress = document.createElement("p");
    progress.textContent = (result.progress?.completed || 0) + " of " + result.children.length + " complete";
    const label = document.createElement("label");
    const hideClosed = document.createElement("input");
    hideClosed.type = "checkbox";
    hideClosed.onchange = () => panel.classList.toggle("hide-closed", hideClosed.checked);
    label.append(hideClosed, " Hide closed sub-issues");
    panel.append(heading, progress, label, children(result));
  }
  container.hidden = false;
}
