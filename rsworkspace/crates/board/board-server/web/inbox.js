const reasonLabels = {
  mention: "Mentioned",
  assignment: "Assigned",
  review_request: "Review requested",
  subscription: "Subscribed",
  reminder: "Reminder",
};

export function inbox(request, openIssue) {
  const panel = document.querySelector("#inboxPanel");
  const list = panel.querySelector("#inboxItems");
  const summary = panel.querySelector("#inboxSummary");
  const badge = document.querySelector("#attentionCount");
  let board, generation = 0, latestRead = 0;

  async function api(path, method = "GET", data) {
    const active = generation;
    const result = await request("/v1alpha1/boards/" + encodeURIComponent(board) + path, method, data);
    if (active !== generation) throw new DOMException("Inbox closed", "AbortError");
    return result;
  }

  function button(label, run, className) {
    const control = document.createElement("button");
    control.type = "button";
    control.textContent = label;
    if (className) control.className = className;
    control.onclick = async () => {
      control.disabled = true;
      const active = generation;
      try { await run(); } catch (error) {
        if (active === generation) summary.textContent = error.message;
      }
      finally { control.disabled = false; }
    };
    return control;
  }

  function render(items) {
    list.replaceChildren();
    if (!items.length) {
      const empty = document.createElement("li");
      empty.className = "empty";
      empty.textContent = "No unread attention.";
      list.append(empty);
      return;
    }
    for (const item of items) {
      const row = document.createElement("li");
      row.className = "inbox-item";
      const permission = item.threadId && item.reasons.some(reason =>
        reason.kind === "review_request" && reason.sourceId?.startsWith("permission:"));
      const taskOnly = item.threadId && !Number(item.issueNumber);
      const target = taskOnly ? {threadId:item.threadId} : {issueId:item.issueId};
      const reviewTask = () => {
        const destination = new URLSearchParams({board, view: "tasks", thread: item.threadId});
        if (taskOnly && item.commentId) destination.set("message", item.commentId);
        location.assign("/board/inspect?" + destination);
      };
      const title = button(item.title, async () => {
        if (taskOnly) return reviewTask();
        await openIssue(board, item.issueId, item.commentId);
        panel.close();
      }, "issue-link");
      title.setAttribute("aria-label", "Open " + item.title);
      const reasons = document.createElement("p");
      reasons.className = "labels";
      reasons.textContent = item.reasons.map(reason => reasonLabels[reason.kind] || reason.kind).join(" · ");
      const preview = document.createElement("p");
      preview.textContent = item.preview;
      const actions = document.createElement("div");
      actions.className = "actions";
      if (permission && !taskOnly) actions.append(button("Review permission", reviewTask));
      actions.append(
        button("Mark read", async () => {
          await api("/inbox:markRead", "POST", {...target, throughRevision:item.revision});
          await refresh();
        }),
        button("Dismiss", async () => {
          await api("/inbox:dismiss", "POST", {...target, throughRevision:item.revision});
          await refresh();
        }),
        button("Snooze 1 hour", async () => {
          await api("/inbox:snooze", "POST", {...target, untilMs:Date.now() + 3600000});
          await refresh();
        }),
        button("Remind me", async () => {
          await api("/inbox:remind", "POST", {...target, remindAtMs:Date.now() + 3600000});
          await refresh();
        }),
      );
      row.append(title, reasons, preview, actions);
      list.append(row);
    }
  }

  function clearItems() {
    list.replaceChildren();
    summary.textContent = "";
    badge.textContent = "";
    badge.hidden = true;
  }

  async function refresh() {
    const active = generation;
    const read = ++latestRead;
    clearItems();
    try {
      const result = await api("/inbox");
      if (read !== latestRead || active !== generation) return;
      const unread = Number(result.unreadCount || 0);
      summary.textContent = unread + (unread === 1 ? " unread item" : " unread items");
      badge.textContent = String(unread);
      badge.hidden = unread === 0;
      render(result.items || []);
    } catch (error) {
      if (read === latestRead && active === generation) summary.textContent = error.message;
    }
  }

  panel.addEventListener("close", () => { generation++; });
  panel.querySelector("#refreshInbox").onclick = refresh;
  return {
    reset() {
      generation++;
      board = undefined;
      clearItems();
    },
    async open(boardId) {
      board = boardId;
      generation++;
      panel.showModal();
      await refresh();
    },
  };
}
