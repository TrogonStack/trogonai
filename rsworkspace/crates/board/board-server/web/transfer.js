export function replaceIssueLocation(target, artifact, version) {
  const url = new URL(location.href);
  url.searchParams.set("board", target.boardId);
  url.searchParams.set("issue", target.issueId);
  if (artifact) url.searchParams.set("artifact", artifact);
  else url.searchParams.delete("artifact");
  if (artifact && version) url.searchParams.set("version", version);
  else url.searchParams.delete("version");
  history.replaceState(null, "", url);
}

export function mountTransfer(issue, api, openDestination, report) {
  const panel = document.querySelector("#transfer");
  const form = document.querySelector("#transferIssue");
  const button = form.querySelector("button");
  panel.hidden = issue.state !== "ISSUE_STATE_OPEN";
  panel.open = false;
  form.reset();
  button.disabled = false;
  let attempt;
  form.onsubmit = async event => {
    event.preventDefault();
    const destination = form.elements.destination.value.trim();
    if (!destination || button.disabled) return;
    if (attempt?.destination !== destination) attempt = {destination, key:crypto.randomUUID()};
    button.disabled = true;
    try {
      const receipt = await api("/issues/"+encodeURIComponent(issue.id)+":transfer", "POST", {
        destinationBoardId:destination, ifRevision:issue.revision, idempotencyKey:attempt.key
      });
      await openDestination(receipt.destination);
    } catch (error) {
      report(error.message, true);
    } finally {
      button.disabled = false;
    }
  };
}
