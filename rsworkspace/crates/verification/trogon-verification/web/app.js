const $ = (id) => document.getElementById(id);
const escape = (value) =>
  String(value ?? "").replace(
    /[&<>"']/g,
    (c) =>
      ({
        "&": "&amp;",
        "<": "&lt;",
        ">": "&gt;",
        '"': "&quot;",
        "'": "&#39;",
      })[c],
  );
const human = (value) =>
  String(value || "Pending")
    .replaceAll(/[_-]/g, " ")
    .replace(/([a-z])([A-Z])/g, "$1 $2")
    .replace(/^./, (c) => c.toUpperCase());
const short = (text) => (text ? String(text).slice(0, 12) : "None");
const date = (seconds) => (seconds ? new Date(seconds * 1000).toLocaleString() : "None");
const paths = {
  overview: "M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z",
  evidence: "M4 4h16v16H4zM4 9h16M9 9v11M13 13h3m-3 3h3",
  claims: "M12 2 3 6v6q0 6 9 10 9-4 9-10V6z M8 12l3 3 5-6",
  tasks: "M9 5h12M9 12h12M9 19h12M2 5l1 1 3-3M2 12l1 1 3-3M2 19l1 1 3-3",
  checks: "M8 3h8M10 3v6L3 19q-1 2 2 2h14q3 0 2-2L14 9V3M7 14h10",
  releases: "M12 2 2 7l10 5 10-5zM2 7v10l10 5 10-5V7M12 12v10M7 4.5l10 5",
  runtime: "M1 12h6l3-9 4 18 3-9h6",
  findings: "M12 3 1 21h22zM12 10v4m0 3v.5",
  journal: "M5 4h14v16H5zM9 8h6m-6 4h6m-6 4h3",
  arrow: "M5 12h14m-6-6 6 6-6 6",
  open: "M9 6l6 6-6 6",
  close: "M5 5l14 14M5 19 19 5",
  refresh: "M4 5v6h6M4 11a8 8 0 1 1 2 7",
  atlas: "M2 6l7-3 6 3 7-3v15l-7 3-6-3-7 3zM9 3v15m6-12v15",
  harness: "M8 6 2 12l6 6m8-12 6 6-6 6M14 3l-4 18",
  check: "M4 12l5 5L20 6",
  hold: "M8 5v14M16 5v14",
  download: "M12 3v12m-5-5 5 5 5-5M4 16v5h16v-5",
};
const icon = (name) =>
  `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="${paths[name]}"/></svg>`;
const pages = {
  overview: "Overview",
  claims: "Claims",
  tasks: "Tasks",
  checks: "Checks",
  evidence: "Evidence",
  releases: "Releases",
  runtime: "Runtime",
  findings: "Findings",
  journal: "Event journal",
};
const modes = { observe: "Read only", rehearsal: "Local rehearsal", operator: "Signed release" };
const scopeLabel = () =>
  view.project === "signed-test" ? "Local test · disposable identities" : modes[view.mode];
const visiblePage = (id) =>
  Object.hasOwn(pages, id) && !(repositoryRun() && ["releases", "runtime"].includes(id));
const page = () => (visiblePage(location.hash.slice(1)) ? location.hash.slice(1) : "overview");
const empty = (message) => `<div class="empty">${escape(message)}</div>`;
const panel = (label, body, extra = "") =>
  `<section class="panel"><div class="section-heading"><h2>${escape(label)}</h2>${extra}</div>${body}</section>`;
const link = (dest, label) =>
  `<a class="text-button" href="#${dest}">${escape(label)} ${icon("arrow")}</a>`;
const tone = (phase) => {
  if (
    /^(current|serving|routed|approved|accepted|supported|completed|verified|settled|published|qualified|ready|reusable)$/.test(
      phase,
    )
  )
    return "ok";
  if (
    /invalid|stale|failed|refuted|declined|rejected|drift|held|withdrawn|contained|halt|uncertain|unknown|blocked|expired/.test(
      phase,
    )
  )
    return "bad";
  return "wait";
};
const badge = (status, color = tone(status)) =>
  `<span class="pill ${color}">${escape(human(status))}</span>`;
const fields = (pairs) =>
  `<dl class="kv">${pairs
    .filter(([, value]) => value != null && value !== "")
    .map(([label, value]) => `<dt>${escape(label)}</dt><dd>${escape(value)}</dd>`)
    .join("")}</dl>`;
const list = (label, items) =>
  items?.length
    ? `<details><summary>${escape(label)} · ${items.length}</summary>
  <ul class="details-list">${items.map((x) => `<li>${escape(x)}</li>`).join("")}</ul></details>`
    : "";

let view,
  events = [],
  online = false,
  updating = false,
  submitting = false;
const journal = (item, index) => ({ ...item, ...view.events[index] });
const lifecycle = (type) => view.lifecycle.filter((row) => row.kind === type);
const has = (id) => events.some((event) => !event.refusal && event.id === "wf-" + id);
const pending = () =>
  view.progress && view.progress.position === view.position ? view.progress : null;
const counts = () => ({
  claims: Object.keys(view.proof.claims).length,
  tasks: Object.keys(view.proof.tasks).length,
  checks: Object.keys(view.proof.checks).length,
  releases: lifecycle("release").length,
  runtime: view.reports.length,
  findings: lifecycle("finding").length,
  journal: events.length,
});

const repositoryRun = () =>
  events.some((event) => event.id === "repo-register" && event.event === "ProjectRegistered");

function navigation() {
  const totals = counts();
  $("nav").innerHTML = Object.entries(pages)
    .filter(([id]) => visiblePage(id))
    .map(
      ([id, name]) =>
        (id === "claims"
          ? '<span class="group">Verification</span>'
          : id === "releases"
            ? '<span class="group">Operations</span>'
            : "") +
        `<a href="#${id}" ${id === page() ? 'aria-current="page"' : ""}>${icon(id)}${name}${totals[id] ? `<code>${totals[id]}</code>` : ""}</a>`,
    )
    .join("");
  $("scope").textContent = repositoryRun() ? view.project.slice(0, -41) : view.project;
  $("crumb").innerHTML = `${escape(view.project)} <span>/</span> <b>${pages[page()]}</b>`;
}

function actions() {
  if (view.mode === "observe") return "";
  if (submitting || view.busy) return badge("Working…");
  const step = pending();
  if (step?.stage === "incident") return badge("Contained");
  if (step?.stage === "complete")
    return view.mode === "rehearsal"
      ? `<button class="outline danger" data-action="incident">${icon("findings")} Rehearse incident</button>`
      : "";
  if (step?.role && view.mode === "rehearsal")
    return `<button class="primary" data-action="approve">Review ${escape(human(step.stage).toLowerCase())} ${icon("arrow")}</button>`;
  return `<div class="actions">${step?.review || step?.build ? `<button class="outline" data-download>${icon("download")} ${step.review ? "Review request" : "Build request"}</button>` : ""}
    <button class="primary" data-action="resume">${view.position ? "Resume workflow" : "Start workflow"} ${icon("arrow")}</button></div>`;
}

function metrics() {
  const total = counts();
  const data = [
    [
      "claims",
      "Claims",
      total.claims,
      Object.values(view.proof.claims).filter((c) => c.reusable).length + " reusable",
    ],
    [
      "tasks",
      "Tasks",
      total.tasks,
      Object.values(view.proof.tasks).filter((t) => t.available).length + " available",
    ],
    [
      "checks",
      "Checks",
      total.checks,
      Object.values(view.proof.checks).filter((c) => c.status === "supported").length +
        " supported",
    ],
    [
      "findings",
      "Findings",
      total.findings,
      lifecycle("finding").filter((r) => r.held).length + " on hold",
    ],
  ];
  return `<div class="metrics">${data
    .map(
      ([id, label, value, detail]) => `<a class="metric" href="#${id}">
    <span>${icon(id)}${label}</span><div class="row"><b>${value}</b><em>${detail}</em></div></a>`,
    )
    .join("")}</div>`;
}

const routeStatus = () =>
  view.runtime_status ??
  (view.target_unavailable ? "unknown" : view.route_expired ? "expired" : view.target?.phase);

function matchesRoute(report) {
  const c = report?.comparison,
    target = view.target;
  return (
    !!c &&
    routeStatus() === "routed" &&
    c.deployment === target.deployment_ref &&
    c.artifact === target.artifact_ref &&
    c.generation === target.generation &&
    c.position <= view.position
  );
}

function pipeline() {
  const stage = pending()?.stage || "";
  const held = lifecycle("deployment").some((row) => row.held) || view.target_unavailable;
  const provider = (pattern) => view.reports.find((r) => pattern.test(r.provider));
  const target = view.target;
  const proof = (name) => view.claims[name + "-proof"]?.requirements?.[0];
  const verified = (key) => view.proof.checks[key + "-check"]?.status === "supported";
  const runtime = (label, y, record) => [
    label,
    928,
    y,
    "runtime",
    "runtime",
    record
      ? matchesRoute(record)
        ? "Matched"
        : record.archived
          ? "Archive"
          : human(record.phase)
      : "No receipt",
    !!record,
    false,
    record && (record.phase === "failed" || !record.cleaned),
  ];
  const nodes = [
    ["Atlas", 76, 110, "atlas", "claims", "Design", has("open")],
    [
      "Model",
      218,
      53,
      "checks",
      "claims",
      proof("design")?.method?.toUpperCase() || "TLC",
      verified("design"),
      stage.startsWith("design"),
    ],
    [
      "Controls",
      218,
      167,
      "claims",
      "checks",
      (proof("design")?.controls.length ?? 0) + " cases",
      verified("design"),
    ],
    ["Board", 360, 110, "tasks", "tasks", "Issue", has("link")],
    ["Harness", 500, 110, "harness", "releases", "Patch", has("patch")],
    ["Source", 642, 53, "checks", "claims", "Lean", verified("source"), stage.startsWith("source")],
    [
      "Decider",
      642,
      167,
      "releases",
      "releases",
      "Wasm suite",
      has("check-component"),
      stage === "release-review",
    ],
    [
      "Wasmtime",
      786,
      110,
      "runtime",
      "releases",
      held ? "Held" : human(routeStatus()),
      !!target || view.runtime_status === "ready",
      false,
      held ||
        view.route_expired ||
        target?.phase === "contained" ||
        tone(view.runtime_status) === "bad",
    ],
    runtime("wasmCloud", 53, provider(/wasm/i)),
    runtime("Kubernetes", 167, provider(/kube|kind/i)),
  ];
  const saved = [provider(/wasm/i), provider(/kube|kind/i)];
  const matched = saved.map(matchesRoute);
  const routed = saved.every((report) => report?.comparison?.routed);
  const links = [
    [0, 1],
    [0, 2],
    [1, 3],
    [2, 3],
    [3, 4],
    [4, 5],
    [5, 6],
    [6, 7],
    [7, 8],
    [7, 9],
  ]
    .map(([from, to]) => {
      const [, x, y] = nodes[from],
        [, u, v] = nodes[to];
      const path =
        x === u
          ? `M${x} ${y + 28}V${v - 28}`
          : `M${x + 58} ${y} C${(x + u) / 2} ${y} ${(x + u) / 2} ${v} ${u - 58} ${v}`;
      const active =
        nodes[from][6] &&
        nodes[to][6] &&
        !nodes[from][8] &&
        !nodes[to][8] &&
        (to < 8 || matched[to - 8]);
      return `<path class="link ${active ? "active" : ""}" d="${path}" ${to >= 8 && !matched[to - 8] ? 'stroke-dasharray="3 4"' : ""}/>
      ${active ? `<path class="tracer" pathLength="100" d="${path}"/>` : ""}`;
    })
    .join("");
  const boxes = nodes
    .map(
      ([name, x, y, symbol, dest, caption, ready, current, blocked]) =>
        `<a href="#${dest}" aria-label="${escape(name + " · " + caption)}" class="node ${blocked ? "blocked" : current ? "current" : ready ? "ready" : ""}">
      <g transform="translate(${x - 58},${y - 28})"><rect width="116" height="56" rx="9"/>
      <g class="symbol" transform="translate(9,18) scale(.76)" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" fill="none"><path d="${paths[symbol]}"/></g>
      <text x="34" y="24">${escape(name)}</text><text x="34" y="39" class="caption">${escape(caption)}</text></g></a>`,
    )
    .join("");
  return `<section class="flow"><div class="section-heading"><h2>Scheduler · Verification flow</h2><code>${escape(scopeLabel())}</code></div>
    <div class="canvas"><svg viewBox="0 0 1004 222" role="group" aria-label="Recorded Scheduler decisions and separate provider runs">${links}${boxes}</svg></div>
    <div class="legend"><span><i class="dot"></i>Recorded</span><span><i class="dot wait"></i>Pending</span>
      <span><i class="dot held"></i>Held</span><span>${matched.every(Boolean) ? (routed ? "Recorded · Wasm command execution" : "Matched · saved native and Wasm events") : "Dashed · no matching route receipt"}</span><code>Position ${view.position}</code></div></section>`;
}

function activity(items) {
  return (
    items
      .map(
        (e) => `<button class="event" data-event="${e.position}">
    <span class="marker ${e.refusal ? "bad" : "ok"}">${icon(e.refusal ? "findings" : "check")}</span>
    <span><b>${escape(e.refusal ? "Command refused" : human(e.event))}</b><p>${escape(e.kind + " / " + e.key + " · " + e.actor)}</p></span>
    <time title="${escape(date(e.at))}">${new Date(e.at * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}</time></button>`,
      )
      .join("") || empty("No matching decisions in this journal.")
  );
}

const routeLabel = () => (view.runtime_status ? "Scheduler runtime" : "Local route");

function targetDetails() {
  if (view.runtime_status) {
    const grant = view.route_grant;
    if (!grant) return empty("Waiting for a signed destination and release.");
    return `<div class="body">${fields([
      ["Destination", grant.target],
      ["Generation", grant.generation],
      ["Approval expires", date(grant.expires_at)],
      ["Merged revision", short(grant.merged)],
      ["Wasm component", short(grant.artifact)],
      ["Qualification", short(grant.report)],
    ])}
      ${list("Release references", [grant.merged, grant.candidate, grant.artifact, grant.deployment, grant.report])}
      <p>Readiness reflects the route and Scheduler marker in this pod. See scheduled reports for observed deliveries.</p></div>`;
  }
  const t = view.target;
  if (view.target_unavailable)
    return empty("Readback unavailable. Check the local target before resuming.");
  if (!t)
    return empty(
      view.mode === "observe"
        ? "No local target configured for readback."
        : "Awaiting the first installation.",
    );
  return `<div class="body">${fields([
    ["Target", t.target_id],
    ["Generation", t.generation],
    ["Approval expires", t.expires_at ? date(t.expires_at) : null],
    ["Operation", t.operation],
    ["Artifact", short(t.artifact_ref)],
    ["Deployment", short(t.deployment_ref)],
  ])}
    ${list("Receipt digests", [t.artifact_ref, t.deployment_ref, t.evidence_ref, t.suite_digest].filter(Boolean))}</div>`;
}

function reviewInstruction(step) {
  if (step.build)
    return "The builder compiles the approved commit and signs the resulting Wasm component.";
  if (!step.review) return step.next;
  const action = {
    verifier: "checks the proof and its controls, then signs the result",
    reviewer: "reviews the claim and signs this decision",
    "design-reviewer": "decides whether Board can assign the implementation",
    "code-reviewer": "reviews the candidate and decides whether it can be built",
    "release-owner": "decides whether this exact component can run locally",
  }[step.role];
  return action ? `${step.reviewer} ${action}. Waiting for their signature.` : step.next;
}

function nextDecision() {
  const step = pending();
  const message =
    view.mode === "observe"
      ? view.project === "signed-test"
        ? "This is a saved test run. No human approved a release. The Scheduler and report workers have stopped."
        : "This view follows the project journal."
      : !step
        ? view.position
          ? "Resume to reconcile the recorded decisions with the current inputs."
          : "Start with the Scheduler design and its evidence."
        : step.role && view.mode === "rehearsal"
          ? "Review the evidence and approve this rehearsal stage explicitly."
          : reviewInstruction(step);
  return panel(
    "Workflow",
    `<div class="body"><h3>${escape(human(step?.stage || (view.position ? "Recorded history" : "Ready to start")))}</h3>
    <p>${escape(message)}</p>${fields([
      ["Reviewer", step?.reviewer],
      ["Implementation request", step?.request_ref],
      ["Candidate commit", step?.build?.commit],
      ["Source proof", step?.build?.source],
      ["Plan", step?.build?.plan_ref],
      ["Review role", step?.role],
      ["Scope", scopeLabel()],
      ["Inputs", view.product_mode],
      ["Policy", short(view.policy)],
    ])}</div>`,
  );
}

function repositoryView() {
  const commit = view.project.slice(-40);
  const name = view.project.slice(0, -41);
  const claims = Object.values(view.proof.claims);
  const published = claims.length > 0 && claims.every((claim) => claim.reusable);
  const held = view.withdrawn.length || events.some((event) => event.refusal);
  const message = held
    ? "Review the journal before using these results."
    : published
      ? "All claims have published guarantees. Export the receipt with trogon verify release."
      : "Use trogon verify status in this checkout to see the next decision. Passing a local check alone cannot publish a guarantee.";
  const details = fields([
    ["Repository project", name],
    ["Git commit", commit],
    ["Journal position", view.position],
    ["Policy", view.policy],
  ]);
  return (
    metrics() +
    `<div class="columns">
    <div class="stack">
      ${panel("Repository checks", rows(proofRows("claims")), link("evidence", "Inspect evidence"))}
      ${panel("Recent decisions", activity(events.slice(0, 7)), link("journal", "View journal"))}
    </div>
    ${panel("Git revision", `<div class="body"><p>${message}</p>${details}</div>`, badge(held ? "blocked" : published ? "published" : "submitted"))}
    </div>`
  );
}

function overview() {
  if (repositoryRun()) return repositoryView();
  return (
    metrics() +
    pipeline() +
    `<div class="columns">
    ${panel("Recent decisions", activity(events.slice(0, 7)), link("journal", "View journal"))}
    <div class="stack">${nextDecision()}${panel(routeLabel(), targetDetails(), badge(routeStatus()))}</div></div>`
  );
}

function rows(entries) {
  return (
    entries
      .map(
        ([id, label, sub, status]) => `<button class="table-row" data-row="${escape(id)}">
    <div><b>${escape(label)}</b><p>${escape(sub)}</p></div>${badge(status)}${icon("open")}</button>`,
      )
      .join("") || empty("Nothing recorded here yet.")
  );
}
function proofRows(kind) {
  return Object.entries(view.proof[kind]).map(([id, row]) => {
    if (kind === "claims")
      return [
        id,
        view.claims[id]?.objective || id,
        `${id} · revision ${row.revision}`,
        row.reusable ? "reusable" : row.status,
      ];
    if (kind === "tasks")
      return [id, row.obligation, `${id} · ${row.claim} · attempt ${row.generation}`, row.status];
    return [id, id, `${row.task} · ${row.slot} · round ${row.round}`, row.status];
  });
}
function lifecycleRows(kind) {
  return lifecycle(kind).map((row) => [
    row.kind + "/" + row.key,
    row.key,
    [
      human(row.kind),
      row.generation && "generation " + row.generation,
      row.held && human(row.phase),
    ]
      .filter(Boolean)
      .join(" · "),
    row.held ? "held" : row.phase,
  ]);
}
function releases() {
  return (
    panel(
      "Change, release and deployment",
      rows(["change", "release", "deployment"].flatMap(lifecycleRows)),
    ) +
    `<div class="columns">${panel(
      "Delivery requests",
      rows(
        Object.entries(view.deliveries).map(([id, d]) => [
          "delivery/" + id,
          id,
          `${d.source} · attempt ${d.attempt}`,
          d.status,
        ]),
      ),
    )}
    ${panel(view.runtime_status ? routeLabel() : "Wasmtime readback", targetDetails(), badge(routeStatus()))}</div>`
  );
}
function runtime() {
  return (
    (view.runtime_status ? panel(routeLabel(), targetDetails(), badge(routeStatus())) : "") +
    panel(
      "Scheduled reports",
      rows(
        view.reports.map((r, i) => [
          i,
          r.provider,
          `${r.archived ? "Saved result" : "Report journal"} · ${r.schedule} · occurrence ${r.sequence}`,
          r.phase,
        ]),
      ),
      view.missing_reports ? badge(view.missing_reports + " unavailable", "bad") : "",
    ) +
    `<p>Provider runs use their own schedules and receipts. Saved results show the last observation from a separate environment.</p>`
  );
}
let evidence,
  readingEvidence = false;
function pinnedEvidence() {
  return Object.entries(view.proof.claims)
    .filter(([id]) => view.claims[id])
    .map(([id, claim]) =>
      panel(
        "Pinned evidence · " + escape(id),
        `<div class="body">${requirement(id)}</div>`,
        badge(claim.reusable ? "reusable" : claim.status),
      ),
    )
    .join("");
}

async function loadEvidence() {
  if (view.mode === "observe") {
    $("content").innerHTML = pinnedEvidence() || empty("No claim has requested evidence yet.");
    return;
  }
  if (readingEvidence) return;
  readingEvidence = true;
  $("content").innerHTML = empty("Checking the latest local receipts…");
  try {
    const response = await fetch("/api/evidence", { signal: AbortSignal.timeout(12000) });
    if (!response.ok) throw new Error();
    evidence = await response.json();
    if (page() === "evidence") {
      const entries = evidence.producers.map((r) => [
        r.producer,
        r.producer,
        r.receipt
          ? `${r.inventory.length} checks · ${r.controls.length} controls · ${short(r.receipt)}`
          : "No inspected receipt",
        r.status,
      ]);
      $("content").innerHTML =
        pinnedEvidence() +
        panel("Local producer receipts", rows(entries), badge("Advisory", "")) +
        "<p>Local receipts describe this checkout. Each claim above retains the evidence selected for that release.</p>" +
        (evidence.truncated
          ? '<p class="bad">Inspection limit reached. Some data is unavailable.</p>'
          : "");
    }
  } catch {
    if (page() === "evidence")
      $("content").innerHTML =
        pinnedEvidence() + empty("Could not inspect local evidence. Refresh to retry.");
  } finally {
    readingEvidence = false;
  }
}

function filtered() {
  const query = $("query").value.trim().toLowerCase(),
    kind = $("kind").value;
  return events.filter(
    (e) =>
      (!kind || kind === e.kind) &&
      (!query ||
        [
          e.position,
          e.key,
          e.kind,
          e.id,
          e.actor,
          e.event,
          human(e.event),
          e.role,
          e.refusal,
          e.cause,
          e.correlation,
          ...e.pins.map((p) => p.digest),
        ]
          .join(" ")
          .toLowerCase()
          .includes(query)),
  );
}
function drawJournal() {
  const matches = filtered();
  $("content").innerHTML = panel(
    "Project decisions",
    activity(matches),
    `<p>${matches.length} of ${events.length}</p>`,
  );
}
function draw() {
  if (!view) return;
  const id = page();
  navigation();
  $("title").innerHTML =
    `<div><h1>${pages[id]}</h1><p>${escape(scopeLabel())} · ${escape(view.project)} · JetStream ${view.head}</p></div>${actions()}`;
  $("filters").hidden = id !== "journal";
  if (id === "journal") {
    const kind = $("kind").value;
    $("kind").replaceChildren(
      new Option("All streams", ""),
      ...[...new Set(events.map((e) => e.kind))].sort().map((k) => new Option(human(k), k)),
    );
    $("kind").value = kind;
    drawJournal();
  } else if (id === "overview") $("content").innerHTML = overview();
  else if (id === "evidence") loadEvidence();
  else if (id === "releases") $("content").innerHTML = releases();
  else if (id === "runtime") $("content").innerHTML = runtime();
  else if (id === "findings")
    $("content").innerHTML =
      panel("Findings", rows(lifecycleRows("finding"))) +
      panel(
        "Withdrawn references",
        view.withdrawn.length
          ? `<div class="body">${list("References", view.withdrawn)}</div>`
          : empty("No withdrawals."),
      );
  else $("content").innerHTML = panel(pages[id], rows(proofRows(id)));
}

function detail(title, content) {
  const dialog = $("detail");
  dialog.innerHTML = `<div class="section-heading"><h2 id="dialog-title" class="long">${escape(title)}</h2>
    <button class="icon" aria-label="Close" data-close>${icon("close")}</button></div><div class="body">${content}</div>`;
  if (!dialog.open) dialog.showModal();
  dialog.scrollTop = 0;
  dialog.querySelector("button").focus();
}
function eventDetail(e) {
  detail(
    e.refusal ? "Command refused" : human(e.event),
    fields([
      ["Position", e.position],
      ["JetStream sequence", e.sequence],
      ["Recorded", date(e.at)],
      ["Command", e.id],
      ["Stream", e.kind + " / " + e.key],
      ["Version", e.version],
      ["Actor", e.actor],
      ["Role", e.role],
      ["Correlation", e.correlation],
      ["Cause", e.cause],
      ["Refusal", e.refusal],
    ]) +
      list(
        "Pinned objects",
        e.pins.map((p) => `${p.digest} · ${p.length} bytes · ${p.generation}`),
      ),
  );
}
function requirement(id) {
  const p = view.claims[id];
  if (!p) return "";
  return (
    `<h3 class="long">${escape(p.objective)}</h3><p class="long">${escape(p.domain)}</p>` +
    p.requirements
      .map(
        (r) =>
          fields([
            ["Obligation", r.obligation],
            ["Method", r.method],
            ["Task", r.task],
            ["Evidence", r.package],
          ]) +
          list("Inventory", r.inventory) +
          list("Negative controls", r.controls),
      )
      .join("")
  );
}
function rowDetail(id) {
  const section = page() === "overview" && repositoryRun() ? "claims" : page();
  if (section === "evidence") {
    const r = evidence.producers.find((row) => row.producer === id);
    detail(
      r.producer,
      fields([
        ["Status", human(r.status)],
        ["Receipt", r.receipt],
        ["Duration", r.duration_ms == null ? null : (r.duration_ms / 1000).toFixed(2) + " s"],
        ["Limitations", r.limits],
        ["Blocked", r.blocked],
        ["Reproduce", r.reproducer],
      ]) +
        list("Changed inputs", r.changed) +
        list("Checks", r.inventory) +
        list("Controls", r.controls) +
        list("Direct inputs", r.inputs) +
        list(
          "Recorded versions",
          Object.entries(r.versions).map((pair) => pair.join(" ")),
        ),
    );
    return;
  }
  if (section === "runtime") {
    const r = view.reports[id];
    detail(
      r.provider,
      fields([
        ["Source", r.archived ? "Saved provider result" : "Report journal"],
        ["Schedule", r.schedule],
        ["Occurrence", r.sequence],
        ["Due", r.due],
        ["Phase", r.phase],
        ["Result receipt", r.result ? "Recorded" : "Missing"],
        ["Cleanup receipt", r.cleaned ? "Recorded" : "Missing"],
        [
          "Event comparison",
          matchesRoute(r)
            ? r.comparison?.routed
              ? "Saved Wasm execution matched this deployment on Create and Resume"
              : "Saved native and Wasm events matched this deployment"
            : "No match to current route",
        ],
        ["Generation", r.comparison?.generation],
        ["Command digest", r.comparison?.command_digest],
        ["Event digest", r.comparison?.event_digest],
        ["Isolation", "Not qualified for production"],
      ]),
    );
    return;
  }
  let key = id,
    kind = section.slice(0, -1),
    body = "";
  if (section === "releases" || section === "findings") {
    [kind, key] = id.split("/");
    if (kind === "delivery") {
      const d = view.deliveries[key];
      body = fields([
        ["Source", d.source],
        ["Digest", d.digest],
        ["Attempt", d.attempt],
        ["State", d.status],
      ]);
    } else {
      const r = lifecycle(kind).find((item) => item.key === key);
      body = fields([
        ["Phase", r.phase],
        ["Generation", r.generation],
        ["Hold", r.held ? "Active" : "None"],
      ]);
    }
  } else {
    const r = view.proof[section][key];
    body =
      fields([
        ["Status", human(r.status)],
        ["Revision", r.revision],
        ["Generation", r.generation],
        ["Task", r.task],
        ["Claim", r.claim],
        ["Manifest", r.manifest],
        ["Slot", r.slot],
        ["Round", r.round],
        ["Budget remaining", r.remaining],
        ["Attempts left", r.remaining_attempts],
        ["Expires", r.expires_at && date(r.expires_at)],
        ["Deadline", r.deadline && date(r.deadline)],
        ["Decision", r.decision],
        ["Publication", r.publication],
        ["Reusable", r.reusable == null ? null : r.reusable ? "Yes" : "No"],
      ]) +
      list("Issues", r.issues) +
      list("Open questions", Object.keys(r.questions || {})) +
      requirement(section === "claims" ? key : r.claim || view.proof.tasks[r.task]?.claim);
  }
  detail(
    key,
    body +
      "<h3>Related decisions</h3>" +
      activity(events.filter((e) => e.key === key && e.kind === kind)),
  );
}

function notice(message = "") {
  $("alert").textContent = message;
  $("alert").hidden = !message;
}

function confirmAction(intent) {
  const { project, incarnation, position } = view;
  const stage = view.progress?.stage || "";
  const title = {
    incident: "Rehearse incident",
    approve: "Approve " + human(stage).toLowerCase(),
    resume: position ? "Resume workflow" : "Start workflow",
  }[intent];
  const description =
    intent === "incident"
      ? "Inject a finding, hold the source guarantee and contain the local route. This rehearsal will stay contained."
      : intent === "approve"
        ? "Record this rehearsal decision and advance to the next gate. A review can accept the claim and publish its scoped guarantee."
        : "Reconcile existing receipts and advance to the next review. Approved work may install, probe and route the local component.";
  const evidence =
    intent === "approve"
      ? stage.startsWith("release")
        ? activity(events.filter((e) => e.kind === "release"))
        : requirement(stage.split("-")[0] + "-proof")
      : "";
  detail(
    title,
    `<p>${escape(description)}</p>${fields([
      ["Project", view.project],
      ["Position", position],
      ["Stage", stage],
      ["Scope", scopeLabel()],
    ])}
    ${evidence}<div class="actions"><button class="outline" data-close>Cancel</button><button class="${intent === "incident" ? "outline danger" : "primary"}" id="confirm">${escape(title)}</button></div>`,
  );
  $("confirm").onclick = async () => {
    $("detail").close();
    if (!online || submitting) return;
    submitting = true;
    notice();
    draw();
    try {
      const response = await fetch("/api/action", {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-Verification-Action": "review" },
        body: JSON.stringify({ project, incarnation, intent, stage, position }),
      });
      if (!response.ok) notice((await response.json()).message || "Action refused.");
    } catch {
      notice("The response was lost. Check the journal before resuming.");
    } finally {
      submitting = false;
      await refresh(true);
      draw();
    }
  };
}

async function refresh(force = false) {
  if (updating && !force) return;
  const request = Symbol();
  updating = request;
  try {
    const response = await fetch("/api/project", { signal: AbortSignal.timeout(12000) });
    if (!response.ok) throw new Error();
    const { sampled_at, ...next } = await response.json();
    if (updating !== request) return;
    const changed = !online || JSON.stringify(next) !== JSON.stringify(view);
    if (!online) notice();
    online = true;
    $("connection").className = "";
    $("connection").innerHTML = '<i class="dot"></i>Connected';
    $("connection").title = "Last read " + date(sampled_at);
    if (changed || (force && page() === "evidence")) {
      if (view && (view.project !== next.project || view.incarnation !== next.incarnation)) {
        $("detail").close();
        $("query").value = "";
        $("kind").value = "";
        evidence = undefined;
      }
      view = next;
      events = view.receipts.map(journal).reverse();
      draw();
    }
  } catch {
    if (updating !== request) return;
    online = false;
    $("connection").textContent = "Disconnected";
    $("connection").className = "offline";
    notice("Cannot verify the journal. Displayed data may be stale. Actions are paused.");
    if (!view)
      $("content").innerHTML = empty("Reconnect the pinned JetStream journal, then refresh.");
    $("title")
      .querySelectorAll("button")
      .forEach((button) => {
        button.disabled = true;
      });
  } finally {
    if (updating === request) updating = false;
  }
}

document.addEventListener("click", (event) => {
  const button = event.target.closest("button");
  if (!button) return;
  const data = button.dataset;
  if ("close" in data) $("detail").close();
  if ("row" in data) rowDetail(data.row);
  if ("event" in data) eventDetail(events.find((e) => String(e.position) === data.event));
  if (data.action && online) confirmAction(data.action);
  const packet = pending();
  if ("download" in data && online && (packet?.review || packet?.build)) {
    const a = document.createElement("a");
    a.href = URL.createObjectURL(
      new Blob([packet.review || JSON.stringify(packet.build)], { type: "application/json" }),
    );
    a.download = packet.review ? "review-" + packet.stage + ".json" : "build-request.json";
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 1000);
  }
});
$("query").oninput = drawJournal;
$("kind").onchange = drawJournal;
$("refresh").innerHTML = icon("refresh");
$("refresh").onclick = () => refresh(true);
addEventListener("hashchange", () => {
  $("detail").close();
  draw();
  if (location.hash === "#main") $("main").focus();
});
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) refresh();
});
setInterval(() => {
  if (!document.hidden) refresh();
}, 4000);
refresh();
