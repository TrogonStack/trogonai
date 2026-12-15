export function mountGitHubAutomation({ api, element, report, statuses, selectedIssue }) {
  const dialog = document.querySelector("#githubAutomationDialog");
  const body = document.querySelector("#githubAutomationBody");
  let snapshot;

  const target = value => ({
    baseStatus: value?.baseStatus || "ISSUE_STATUS_IN_PROGRESS",
    stepId: value?.stepId || undefined,
  });

  function statusLabel(value) {
    return statuses.find(status => status.key === value)?.label || value || "Not set";
  }

  function field(parent, title, input) {
    const label = element("label", undefined, "github-automation-field");
    input.setAttribute("aria-label", title);
    label.append(element("span", title), input);
    parent.append(label);
    return input;
  }

  function section(title) {
    const node = element("section", undefined, "github-automation-section");
    node.append(element("h3", title));
    body.append(node);
    return node;
  }

  function button(title, action) {
    const node = element("button", title);
    node.type = "button";
    node.onclick = () => action().catch(error => report(error.message, true));
    return node;
  }

  function input(name, value, type = "text") {
    const node = element("input");
    node.name = name;
    node.type = type;
    node.value = value ?? "";
    return node;
  }

  function targetControls(parent, title, value) {
    const select = element("select");
    for (const status of statuses) select.add(new Option(status.label, status.key));
    select.value = value?.baseStatus || "ISSUE_STATUS_IN_PROGRESS";
    field(parent, title + " base status", select);
    const step = input(title + " step", value?.stepId);
    step.placeholder = "Optional workflow step ID";
    field(parent, title + " step", step);
    return {
      read: () => ({ baseStatus: select.value, stepId: step.value.trim() || undefined }),
    };
  }

  function render() {
    body.replaceChildren();
    const rule = snapshot?.rule;

    const settings = section("Rule");
    const form = element("form");
    form.className = "github-automation-form";
    const enabled = element("input");
    enabled.type = "checkbox";
    enabled.checked = Boolean(rule?.enabled);
    const enabledLabel = element("label", undefined, "github-automation-check");
    enabledLabel.append(enabled, document.createTextNode(" Enabled"));
    form.append(enabledLabel);
    const integration = input("integration", rule?.integrationId);
    integration.required = true;
    field(form, "GitHub integration ID", integration);
    const repository = input("repository", rule?.repositoryId, "number");
    repository.min = "1";
    repository.required = true;
    field(form, "Rule repository ID", repository);
    const branch = input("branch", rule?.allowedBaseBranch || "main");
    branch.required = true;
    field(form, "Allowed base branch", branch);
    const approvals = input("approvals", rule?.requiredApprovals || 0, "number");
    approvals.min = "0";
    approvals.max = "32";
    field(form, "Required approvals", approvals);
    const draft = targetControls(form, "Draft", target(rule?.draftTarget));
    const review = targetControls(form, "Ready for review", target(rule?.reviewTarget));
    const merge = targetControls(form, "Merged", target(rule?.mergeTarget));
    const save = element("button", "Save rule", "primary");
    save.type = "submit";
    form.append(save);
    form.onsubmit = event => {
      event.preventDefault();
      save.disabled = true;
      api("/github-automation/rule", "PUT", {
        ifRevision: rule?.revision || "0",
        rule: {
          id: rule?.id || "github-default",
          enabled: enabled.checked,
          integrationId: integration.value.trim(),
          repositoryId: Number(repository.value),
          allowedBaseBranch: branch.value.trim(),
          requiredApprovals: Number(approvals.value),
          draftTarget: draft.read(),
          reviewTarget: review.read(),
          mergeTarget: merge.read(),
        },
      }).then(async () => {
        await refresh();
        report("GitHub automation rule saved");
      }).catch(error => report(error.message, true)).finally(() => { save.disabled = false; });
    };
    settings.append(form);

    const links = section("Confirmed issue links");
    const linkForm = element("form");
    linkForm.className = "github-automation-form";
    const issue = input("issue", selectedIssue()?.id || "");
    issue.required = true;
    field(linkForm, "Issue ID", issue);
    const linkRepository = input("link repository", rule?.repositoryId || "", "number");
    linkRepository.min = "1";
    linkRepository.required = true;
    field(linkForm, "Link repository ID", linkRepository);
    const pull = input("pull", "", "number");
    pull.min = "1";
    pull.required = true;
    field(linkForm, "Pull request number", pull);
    const role = element("select");
    role.add(new Option("Closing", "closing"));
    role.add(new Option("Informational", "informational"));
    field(linkForm, "Role", role);
    const confirmed = element("input");
    confirmed.type = "checkbox";
    confirmed.checked = true;
    const confirmedLabel = element("label", undefined, "github-automation-check");
    confirmedLabel.append(confirmed, document.createTextNode(" Confirmed by a maintainer"));
    linkForm.append(confirmedLabel);
    const saveLink = element("button", "Save link", "primary");
    saveLink.type = "submit";
    linkForm.append(saveLink);
    linkForm.onsubmit = event => {
      event.preventDefault();
      saveLink.disabled = true;
      const path = "/issues/" + encodeURIComponent(issue.value.trim()) + "/github-links/" +
        encodeURIComponent(linkRepository.value) + "/" + encodeURIComponent(pull.value);
      api(path, "PUT", {
        ifRevision: "0",
        role: role.value,
        confirmed: confirmed.checked,
      }).then(async () => {
        await refresh();
        report("GitHub pull request link saved");
      }).catch(error => report(error.message, true)).finally(() => { saveLink.disabled = false; });
    };
    links.append(linkForm);

    const linkList = element("ul", undefined, "github-automation-list");
    for (const link of snapshot?.links || []) {
      const item = element("li");
      item.append(element("span", `#${link.pullNumber} · issue ${link.issueId} · ${link.role} · ${
        link.confirmed ? "confirmed" : "unconfirmed"} · revision ${link.revision}`));
      const revoke = button("Revoke", async () => {
        const path = "/issues/" + encodeURIComponent(link.issueId) + "/github-links/" +
          link.repositoryId + "/" + link.pullNumber + ":revoke";
        await api(path, "POST", { ifRevision: link.revision });
        await refresh();
      });
      item.append(revoke);
      linkList.append(item);
    }
    if (!linkList.children.length) linkList.append(element("li", "No pull request links.", "empty"));
    links.append(linkList);

    const evidence = section("Verified pull requests");
    const pulls = element("ul", undefined, "github-automation-list");
    for (const pullRequest of snapshot?.pullRequests || []) {
      const state = [pullRequest.state, pullRequest.draft ? "draft" : "", pullRequest.merged ? "merged" : ""]
        .filter(Boolean).join(" · ");
      pulls.append(element("li", `#${pullRequest.pullNumber} · ${state} · ${pullRequest.baseBranch} · ${pullRequest.headSha.slice(0, 12)}`));
    }
    for (const pending of snapshot?.pendingVerifications || []) {
      pulls.append(element("li", `#${pending.pullNumber} · pending verification: ${pending.reason}`));
    }
    if (!pulls.children.length) pulls.append(element("li", "No verified pull request observations.", "empty"));
    evidence.append(pulls);
    evidence.append(button("Re-evaluate current evidence", async () => {
      await api("/github-automation:reevaluate", "POST", { issueId: selectedIssue()?.id });
      await refresh();
      report("GitHub automation re-evaluated");
    }));

    const audit = section("Audit");
    const entries = element("ul", undefined, "github-automation-list");
    for (const entry of (snapshot?.audits || []).slice(0, 25)) {
      const transition = `${statusLabel(entry.previousStatus)} → ${statusLabel(entry.resultingStatus)}`;
      const reason = entry.reason ? ` · ${entry.reason}` : "";
      entries.append(element("li", `#${entry.pullNumber} · ${entry.trigger} · ${entry.outcome}${reason} · ${transition} · rule ${entry.ruleVersion}`));
    }
    if (!entries.children.length) entries.append(element("li", "No automation decisions recorded.", "empty"));
    audit.append(entries);

    const notifications = snapshot?.notifications || [];
    if (notifications.length) {
      const notices = section("Assignee notifications");
      const list = element("ul", undefined, "github-automation-list");
      for (const notice of notifications) {
        list.append(element("li", `@${notice.assignee} · #${notice.pullNumber} · ${notice.sent ? "sent" : "pending"}`));
      }
      notices.append(list);
    }
  }

  async function refresh() {
    snapshot = await api("/github-automation");
    render();
  }

  return {
    async open() {
      dialog.showModal();
      await refresh();
    },
  };
}
