function node(tag, text, className) {
  const element = document.createElement(tag);
  if (text !== undefined) element.textContent = text;
  if (className) element.className = className;
  return element;
}

function isoDay(date) {
  return date.toISOString().slice(0, 10);
}

function utcDayRange() {
  const now = new Date();
  const start = new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate()));
  const end = new Date(start);
  end.setUTCDate(end.getUTCDate() + 1);
  return {start: isoDay(start), end: isoDay(end)};
}

function formatDuration(milliseconds) {
  const minutes = Math.round(milliseconds / 60000);
  if (minutes < 60) return minutes + " min";
  const hours = Math.floor(minutes / 60);
  const remainder = minutes % 60;
  return remainder ? hours + " h " + remainder + " min" : hours + " h";
}

function formatTime(milliseconds) {
  return new Date(milliseconds).toISOString().replace("T", " ").replace(/(?:\.000)?Z$/, " UTC");
}

export function mountInsights({api, report, openIssue}) {
  const dialog = document.querySelector("#insightsDialog");
  const form = dialog.querySelector("#insightsRange");
  const start = form.elements.start;
  const end = form.elements.end;
  const status = dialog.querySelector("#insightsStatus");
  const issues = dialog.querySelector("#insightsIssues");
  let generation = 0;

  const metrics = dialog.querySelectorAll("[data-sample]");
  const caption = dialog.querySelector("#insightsCaption");
  const reasons = {
    missing_start: "Missing start",
    inconsistent_timestamps: "Inconsistent timestamps",
    reopened: "Reopened",
    not_planned: "Not planned",
    duplicate: "Duplicate",
  };

  function clear() {
    for (const button of metrics) {
      button.disabled = true;
      button.onclick = null;
      button.setAttribute("aria-pressed", "false");
      button.querySelector("strong").textContent = "";
    }
    for (const id of ["insightsExcludedDetail", "insightsFreshness", "insightsLastProcessed"]) {
      dialog.querySelector("#" + id).replaceChildren();
    }
    caption.textContent = "";
    issues.replaceChildren();
  }

  function render(result) {
    dialog.querySelector("#insightsThroughput").textContent = String(result.throughput || 0);
    dialog.querySelector("#insightsMedian").textContent = result.medianCycleTimeMs == null
      ? "No median"
      : formatDuration(Number(result.medianCycleTimeMs));
    dialog.querySelector("#insightsSample").textContent = String(result.eligibleSampleSize || 0);
    dialog.querySelector("#insightsExcluded").textContent = String(result.excludedCount || 0);
    const all = result.issues || [];
    const eligible = all.filter(issue => issue.cycleTimeMs != null);
    const excluded = all.filter(issue => issue.exclusionReason).concat(result.excludedCompletions || []);
    const groups = {all, eligible, excluded};
    const labels = {all: "Completed issues", eligible: "Issues in the median", excluded: "Excluded issues"};
    function select(group) {
      for (const button of metrics) {
        button.setAttribute("aria-pressed", String(button.dataset.sample === group));
      }
      caption.textContent = labels[group] || reasons[group];
      renderRows(groups[group] || excluded.filter(issue => issue.exclusionReason === group));
    }
    for (const button of metrics) {
      button.disabled = false;
      button.onclick = () => select(button.dataset.sample);
    }
    const detail = dialog.querySelector("#insightsExcludedDetail");
    for (const [key, label] of Object.entries(reasons)) {
      const count = excluded.filter(issue => issue.exclusionReason === key).length;
      if (!count) continue;
      const button = node("button", label + " (" + count + ")");
      button.type = "button";
      button.onclick = () => select(key);
      detail.append(button);
    }
    select("all");
    dialog.querySelector("#insightsFreshness").textContent = result.complete
      ? "Complete history."
      : "Catching up: this report is incomplete.";
    dialog.querySelector("#insightsLastProcessed").textContent = result.lastProcessedEventAtMs == null
      ? "No processed events for visible issues."
      : "Last processed event: " + formatTime(Number(result.lastProcessedEventAtMs));

  }

  function renderRows(rows) {
    issues.replaceChildren();
    for (const issue of rows) {
      const row = node("tr");
      const title = node("td");
      const link = node("button", "#" + issue.number + " " + issue.title, "issue-link");
      link.type = "button";
      link.setAttribute("aria-label", "Open issue #" + issue.number + ": " + issue.title);
      link.onclick = () => {
        dialog.close();
        Promise.resolve(openIssue(issue.id)).catch(error => report(error.message, true));
      };
      title.append(link);
      row.append(
        title,
        node("td", formatTime(Number(issue.completedAtMs))),
        node("td", issue.startedAtMs == null ? "Unknown" : formatTime(Number(issue.startedAtMs))),
        node("td", issue.cycleTimeMs == null
          ? (reasons[issue.exclusionReason] || "Unknown")
          : formatDuration(Number(issue.cycleTimeMs))),
      );
      issues.append(row);
    }
    if (!issues.children.length) {
      const empty = node("tr");
      const cell = node("td", "No matching issues in this range.", "empty");
      cell.colSpan = 4;
      empty.append(cell);
      issues.append(empty);
    }
  }

  async function load() {
    const current = ++generation;
    clear();
    status.textContent = "Loading report...";
    try {
      const query = new URLSearchParams({startDate: start.value, endDate: end.value});
      const result = await api("/insights?" + query);
      if (current !== generation || !dialog.open) return;
      render(result);
      status.textContent = "";
    } catch (error) {
      if (current === generation) status.textContent = error.message;
    }
  }

  form.addEventListener("submit", event => {
    event.preventDefault();
    load();
  });
  dialog.addEventListener("close", () => { if (!dialog.open) { generation++; clear(); } });

  return {
    async open() {
      const defaults = utcDayRange();
      if (!start.value) start.value = defaults.start;
      if (!end.value) end.value = defaults.end;
      if (!dialog.open) dialog.showModal();
      await load();
    },
  };
}
