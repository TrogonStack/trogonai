const { chromium } = require("playwright");
const assert = require("node:assert/strict");

async function verify() {
  const browser = await chromium.launch({
    headless: true,
    executablePath: process.env.BOARD_TEST_CHROMIUM,
  });
  try {
    const page = await browser.newPage();
    page.setDefaultTimeout(6000);
    await page.addInitScript(() => {
      window.fixtureNotifications = [];
      window.Notification = class FixtureNotification {
        static permission = "default";
        static async requestPermission() {
          this.permission = "granted";
          return this.permission;
        }
        constructor(title, options) {
          Object.assign(this, {title, ...options, closed: false});
          window.fixtureNotifications.push(this);
        }
        close() { this.closed = true; }
      };
    });

    await page.goto(process.env.BOARD_ENDPOINT + "/board");
    const inspector = page.getByRole("link", {name: "Channels", exact: true});
    assert.equal(await inspector.getAttribute("href", {timeout: 3000}), "/board/inspect");
    await inspector.click();
    await page.getByLabel("Board ID").fill(process.env.BOARD_ID);
    await page.getByLabel("Access token").fill(process.env.BOARD_TOKEN);
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    await page.getByRole("heading", {name: "Studio", exact: true}).waitFor();
    await page.getByText("No channels yet.", {exact: true}).waitFor();
    await page.locator("#workspace:not([aria-busy])").waitFor();

    await page.getByLabel("Channel", {exact: true}).fill("engineering/releases");
    await page.getByLabel("Message", {exact: true}).fill("Deploy is **ready**.");
    const postLabels = page.getByLabel("Post labels", {exact: true});
    await postLabels.fill("state=ready\nkind=release");
    const creation = page.waitForResponse(response => response.url().endsWith("/messages:write"));
    await page.getByRole("button", {name: "Post message"}).click();
    const posted = await creation;
    assert.equal(posted.status(), 200);
    const channels = page.getByRole("navigation", {name: "Channels"});
    await channels.getByRole("button", {name: "engineering/releases", exact: true}).waitFor();
    const thread = page.getByRole("region", {name: "Thread"});
    await thread.locator("strong", {hasText: "ready"}).waitFor();
    await thread.getByRole("button", {name: "state=ready", exact: true}).waitFor();
    await thread.getByRole("button", {name: "kind=release", exact: true}).waitFor();
    assert.equal(await postLabels.inputValue(), "");

    await page.getByLabel("Reply", {exact: true}).fill("I will confirm the rollout.");
    const replyLabels = page.getByLabel("Reply labels", {exact: true});
    await replyLabels.fill("review=done");
    await page.getByRole("button", {name: "Send reply"}).click();
    await thread.getByText("I will confirm the rollout.", {exact: true}).waitFor();
    await thread.getByRole("button", {name: "review=done", exact: true}).waitFor();
    assert.equal(await replyLabels.inputValue(), "");
    const rootMessage = thread.getByRole("article").filter({hasText: "Deploy is ready."});
    const firstReply = thread.getByRole("article").filter({hasText: "I will confirm the rollout."});
    await rootMessage.getByText("Add reaction", {exact: true}).click();
    await rootMessage.getByRole("button", {name: "Thumbs up", exact: true}).click();
    const reaction = rootMessage.getByRole("button", {name: "Thumbs up, 1 reaction", exact: true});
    await reaction.waitFor();
    assert.equal(await reaction.getAttribute("aria-pressed"), "true");
    assert.equal(await firstReply.getByRole("button", {name: "Thumbs up, 1 reaction"}).count(), 0);

    const permalink = page.url();
    assert.match(permalink, /[?&]thread=thr-/);
    assert.ok(!permalink.includes(process.env.BOARD_TOKEN));

    await page.getByLabel("Channel", {exact: true}).fill("operations");
    await page.getByLabel("Message", {exact: true}).fill("Verify the runbook.");
    await postLabels.fill("Kind=runbook");
    await page.getByRole("button", {name: "Post message"}).click();
    await thread.getByText("Verify the runbook.", {exact: true}).waitFor();
    await page.getByLabel("Search threads").fill("CONFIRM the rollout");
    await page.getByRole("button", {name: "Search", exact: true}).click();
    const results = page.getByRole("region", {name: "Search results", exact: true});
    const match = results.getByRole("button", {name: "Deploy is **ready**."});
    await match.waitFor();
    await results.getByText("engineering/releases", {exact: true}).waitFor();
    assert.equal(await results.getByRole("button", {name: "Verify the runbook."}).count(), 0);
    await match.click();
    await thread.getByText("I will confirm the rollout.", {exact: true}).waitFor();
    assert.equal(await results.isVisible(), true);

    await page.getByLabel("Search threads").fill("unknown rollout");
    await page.getByRole("button", {name: "Search", exact: true}).click();
    await results.getByText("No matching threads.", {exact: true}).waitFor();
    await page.getByRole("button", {name: "Clear search"}).click();
    await page.getByRole("region", {name: "engineering/releases", exact: true})
      .getByRole("button", {name: "Deploy is **ready**."}).waitFor();

    const labelFilters = page.getByLabel("Filter by labels", {exact: true});
    await labelFilters.fill("state=blocked|ready\nreview=done");
    await page.getByLabel("Search threads").fill("confirm the rollout");
    await page.getByRole("button", {name: "Search", exact: true}).click();
    await match.waitFor();
    assert.equal(await results.getByRole("button", {name: "Verify the runbook."}).count(), 0);
    assert.deepEqual(new URL(page.url()).searchParams.getAll("label"), ["state=blocked|ready", "review=done"]);

    const filteredLink = page.url();
    await page.goto(filteredLink);
    await page.getByLabel("Access token").fill(process.env.BOARD_TOKEN);
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    await match.waitFor();
    assert.equal(await labelFilters.inputValue(), "state=blocked|ready\nreview=done");

    const listUrl = new URL("/v1/boards/" + process.env.BOARD_ID + "/threads", process.env.BOARD_ENDPOINT);
    listUrl.search = new URLSearchParams({label: "Kind=runbook", limit: "1"});
    const limited = await fetch(listUrl, {headers: {Authorization: "Bearer " + process.env.BOARD_TOKEN}});
    assert.equal(limited.status, 200);
    const {threads: limitedThreads} = await limited.json();
    assert.deepEqual(limitedThreads.map(item => item.channel), ["operations"]);
    listUrl.searchParams.append("limit", "2");
    const duplicateLimit = await fetch(listUrl, {headers: {Authorization: "Bearer " + process.env.BOARD_TOKEN}});
    assert.equal(duplicateLimit.status, 400);

    await labelFilters.fill("state=absent");
    await page.getByRole("button", {name: "Search", exact: true}).click();
    await results.getByText("No matching threads.", {exact: true}).waitFor();
    const clearSearch = page.getByRole("button", {name: "Clear search"});
    await clearSearch.click();
    await clearSearch.waitFor({state: "hidden"});
    assert.equal(await labelFilters.inputValue(), "");

    await channels.getByRole("button", {name: "operations", exact: true}).click();
    await page.getByRole("region", {name: "operations", exact: true}).waitFor();
    await labelFilters.fill("state");
    const currentChannelOnly = page.getByLabel("Current channel only", {exact: true});
    await currentChannelOnly.check();
    await page.getByRole("button", {name: "Search", exact: true}).click();
    await results.getByText("No matching threads.", {exact: true}).waitFor();
    await currentChannelOnly.uncheck();
    await page.getByRole("button", {name: "Search", exact: true}).click();
    await match.waitFor();
    await page.getByRole("button", {name: "Clear search"}).click();

    await page.goto(permalink);
    assert.equal(await page.getByLabel("Board ID").inputValue(), process.env.BOARD_ID);
    assert.equal(await page.getByLabel("Access token").inputValue(), "");
    await page.getByLabel("Access token").fill(process.env.BOARD_TOKEN);
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    await thread.getByText("I will confirm the rollout.", {exact: true}).waitFor();
    await reaction.waitFor();
    assert.equal(await reaction.getAttribute("aria-pressed"), "true");
    await reaction.click();
    await reaction.waitFor({state: "detached"});
    await firstReply.getByText("Add reaction", {exact: true}).click();
    await firstReply.getByRole("button", {name: "Heart", exact: true}).click();
    const replyReaction = firstReply.getByRole("button", {name: "Heart, 1 reaction", exact: true});
    await replyReaction.waitFor();
    assert.equal(await replyReaction.getAttribute("aria-pressed"), "true");
    const addReaction = rootMessage.getByText("Add reaction", {exact: true});
    await addReaction.click();
    const choices = addReaction.locator("..").getByRole("button");
    const coffee = choices.and(page.getByRole("button", {name: "Coffee", exact: true}));
    await coffee.waitFor();
    assert.equal(await choices.count(), 104);
    await coffee.click();
    const coffeeReaction = rootMessage.getByRole("button", {name: "Coffee, 1 reaction", exact: true});
    await coffeeReaction.waitFor();
    assert.equal(await coffeeReaction.getAttribute("aria-pressed"), "true");
    await addReaction.click();
    await coffee.waitFor();
    assert.equal(await coffee.getAttribute("aria-pressed"), "true");
    await coffee.click();
    await coffeeReaction.waitFor({state: "detached"});

    const threadId = new URL(permalink).searchParams.get("thread");
    const threadUrl = process.env.BOARD_ENDPOINT + "/v1/boards/" + process.env.BOARD_ID +
      "/threads/" + threadId;
    const headers = {Authorization: "Bearer " + process.env.BOARD_OBSERVER_TOKEN};
    const writeAsOwner = action => fetch(threadUrl + "/messages:write", {
      method: "POST",
      headers: {Authorization: "Bearer " + process.env.BOARD_TOKEN, "Content-Type": "application/json"},
      body: JSON.stringify(action),
    });
    const threadResponse = await fetch(threadUrl, {headers});
    assert.equal(threadResponse.status, 200);
    const {messages: [root, replyMessage]} = await threadResponse.json();
    const reactAsObserver = async remove => {
      const response = await fetch(threadUrl + "/messages/" + root.id + "/reactions", {
        method: "POST",
        headers: {...headers, "Content-Type": "application/json"},
        body: JSON.stringify({emoji: "thumbs_up", remove}),
      });
      assert.equal(response.status, 200);
    };
    const draft = page.getByLabel("Reply", {exact: true});
    await draft.fill("A reply I'm still drafting.");
    await reactAsObserver(false);
    await reaction.waitFor();
    assert.equal(await reaction.getAttribute("aria-pressed"), "false");
    assert.equal(await draft.inputValue(), "A reply I'm still drafting.");
    assert.equal(await draft.evaluate(input => document.activeElement === input), true);
    await reaction.click();
    const twoReactions = rootMessage.getByRole("button", {name: "Thumbs up, 2 reactions", exact: true});
    await twoReactions.waitFor();
    assert.equal(await twoReactions.getAttribute("aria-pressed"), "true");
    await reactAsObserver(true);
    await reaction.waitFor();
    assert.equal(await reaction.getAttribute("aria-pressed"), "true");
    await reaction.click();
    await reaction.waitFor({state: "detached"});

    await channels.getByRole("button", {name: "engineering/releases", exact: true}).click();
    await thread.getByText("Open a thread to read and reply.", {exact: true}).waitFor();
    await page.locator("#workspace:not([aria-busy])").waitFor();
    const threads = page.getByRole("region", {name: "engineering/releases", exact: true});
    let interruptedReactionTail = false;
    const interruptReactionTail = async route => {
      if (interruptedReactionTail || route.request().postDataJSON().filter.threadId !== threadId) {
        await route.continue();
        return;
      }
      interruptedReactionTail = true;
      await reactAsObserver(false);
      await route.abort();
    };
    await page.route("**/events:tail", interruptReactionTail);
    await threads.getByRole("button", {name: "Deploy is **ready**.", exact: true}).click();
    await reaction.waitFor({timeout: 10000});
    await page.unroute("**/events:tail", interruptReactionTail);
    assert.equal(interruptedReactionTail, true);
    assert.equal(await reaction.getAttribute("aria-pressed"), "false");

    await firstReply.getByRole("button", {name: "Edit message", exact: true}).click();
    const editor = firstReply.getByLabel("Edit message", {exact: true});
    assert.equal(await editor.inputValue(), "I will confirm the rollout.");
    await editor.fill("An unsaved edit.");
    await firstReply.getByRole("button", {name: "Cancel", exact: true}).click();
    await firstReply.getByText("I will confirm the rollout.", {exact: true}).waitFor();
    await firstReply.getByRole("button", {name: "Edit message", exact: true}).click();
    await editor.fill("Rollout **confirmed**.");
    await firstReply.getByRole("button", {name: "Save changes", exact: true}).click();
    const editedReply = thread.getByRole("article").filter({hasText: "Rollout confirmed."});
    await editedReply.locator("strong", {hasText: "confirmed"}).waitFor();
    await editedReply.getByRole("button", {name: "Heart, 1 reaction", exact: true}).waitFor();
    await page.getByRole("status").getByText("Message updated.", {exact: true}).waitFor();

    const editLabels = editedReply.getByRole("button", {name: "Edit labels", exact: true});
    const labelForm = editedReply.getByRole("form", {name: "Message labels"});
    const labelKey = labelForm.getByLabel("Label key", {exact: true});
    const labelValue = labelForm.getByLabel("Label value", {exact: true});
    const saveLabel = labelForm.getByRole("button", {name: "Save label", exact: true});
    await editLabels.click();
    await labelKey.fill("stage");
    await labelValue.fill("ready");
    await saveLabel.click();
    const readyLabel = editedReply.getByRole("button", {name: "stage=ready", exact: true});
    await readyLabel.waitFor();
    await readyLabel.click();
    assert.equal(await labelValue.inputValue(), "ready");
    await labelForm.getByRole("button", {name: "Remove label", exact: true}).click();
    await readyLabel.waitFor({state: "detached"});

    await editLabels.click();
    await labelKey.fill("stage");
    await labelValue.fill("local draft");
    const concurrentLabel = await writeAsOwner({labels: {
      messageId: replyMessage.id,
      changes: [{key: "stage", absent: {}, value: "deployed"}],
    }});
    assert.equal(concurrentLabel.status, 200);
    await saveLabel.click();
    await page.getByRole("status").getByText("label compare-and-set failed: stage", {exact: true}).waitFor();
    assert.equal(await labelValue.inputValue(), "local draft");

    const remoteReply = await writeAsOwner({edit: {
      messageId: replyMessage.id,
      content: {markdown: "A newer reply from another session."},
    }});
    assert.equal(remoteReply.status, 200);
    await labelKey.fill("verified");
    await labelValue.fill("yes");
    await saveLabel.click();
    await editedReply.getByRole("button", {name: "verified=yes", exact: true}).waitFor();
    await editedReply.getByRole("button", {name: "Edit message", exact: true}).click();
    const staleReply = editedReply.getByLabel("Edit message", {exact: true});
    await staleReply.fill("Must not overwrite the newer reply.");
    const staleResponse = page.waitForResponse(response => response.url() === threadUrl + "/messages:write");
    await editedReply.getByRole("button", {name: "Save changes", exact: true}).click();
    assert.equal((await staleResponse).status(), 409);
    await page.getByRole("status").getByText("message revision differs from the requested revision", {exact: true}).waitFor();
    assert.equal(await staleReply.inputValue(), "Must not overwrite the newer reply.");

    await rootMessage.getByRole("button", {name: "Edit message", exact: true}).click();
    const rootEditor = rootMessage.getByLabel("Edit message", {exact: true});
    await rootEditor.fill("Conflicting local draft.");
    const concurrent = await writeAsOwner({edit: {
      messageId: root.id,
      ifRevision: root.revision,
      content: {markdown: "An edit from another session."},
    }});
    assert.equal(concurrent.status, 200);
    await rootMessage.getByRole("button", {name: "Save changes", exact: true}).click();
    await page.getByRole("status").getByText("message revision differs from the requested revision", {exact: true}).waitFor();
    assert.equal(await rootEditor.inputValue(), "Conflicting local draft.");

    const boardUrl = process.env.BOARD_ENDPOINT + "/v1/boards/" + process.env.BOARD_ID;
    const ownerJson = {Authorization: "Bearer " + process.env.BOARD_TOKEN, "Content-Type": "application/json"};
    const privateGrant = await fetch(boardUrl + ":mutate", {
      method: "POST",
      headers: ownerJson,
      body: JSON.stringify({grant: {
        id: "private-inspector-activity",
        pattern: "private",
        grantee: {person: "owner"},
        permissions: ["PERMISSION_READ", "PERMISSION_POST", "PERMISSION_MANAGE"],
      }}),
    });
    assert.equal(privateGrant.status, 200);
    const postOutsideInspector = async (channel, markdown, labels = {}) => {
      const response = await fetch(boardUrl + "/messages:write", {
        method: "POST",
        headers: ownerJson,
        body: JSON.stringify({post: {channel, content: {markdown}, labels}}),
      });
      assert.equal(response.status, 200);
      return response.json();
    };
    await postOutsideInspector("private", "Private activity entry.");
    const activityButton = channels.getByRole("button", {name: "Activity", exact: true});
    await activityButton.click();
    const activity = page.getByRole("region", {name: "Recent activity", exact: true});
    const privateEntry = activity.getByRole("button", {name: "Private activity entry.", exact: true});
    await privateEntry.waitFor();
    await activity.getByRole("button", {name: "Verify the runbook.", exact: true}).waitFor();
    assert.equal(await activity.getByRole("listitem").first().getByRole("button").textContent(), "Private activity entry.");

    await postOutsideInspector("operations", "Activity delivered live.");
    const liveEntry = activity.getByRole("button", {name: "Activity delivered live.", exact: true});
    await liveEntry.waitFor();
    assert.equal(await activity.getByRole("listitem").first().getByRole("button").textContent(), "Activity delivered live.");
    await liveEntry.click();
    await thread.getByText("Activity delivered live.", {exact: true}).waitFor();
    assert.equal(new URL(page.url()).searchParams.get("view"), "activity");
    const activityLink = page.url();

    const snapshot = await fetch(boardUrl + "/events:read", {
      method: "POST",
      headers: ownerJson,
      body: JSON.stringify({recent: true, limit: 1, filter: {kinds: ["message.posted"]}}),
    });
    assert.equal(snapshot.status, 200);
    const {events} = await snapshot.json();
    assert.deepEqual(events.map(event => event.message.content.markdown), ["Activity delivered live."]);

    await page.goto(permalink);
    await page.getByLabel("Access token").fill(process.env.BOARD_OBSERVER_TOKEN);
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    await thread.getByText("An edit from another session.", {exact: true}).waitFor();
    await thread.getByText("A newer reply from another session.", {exact: true}).waitFor();
    assert.equal(await thread.getByRole("button", {name: "Edit message", exact: true}).count(), 0);
    await thread.getByText("stage=deployed", {exact: true}).waitFor();
    assert.equal(await thread.getByRole("button", {name: "Edit labels", exact: true}).count(), 0);
    await page.goto(activityLink);
    await page.getByLabel("Access token").fill(process.env.BOARD_OBSERVER_TOKEN);
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    await activity.getByRole("button", {name: "Activity delivered live.", exact: true}).waitFor();
    await thread.getByText("Activity delivered live.", {exact: true}).waitFor();
    assert.equal(await privateEntry.count(), 0);
    const operationsChannel = channels.getByRole("button", {name: "operations", exact: true});
    assert.equal(await operationsChannel.getAttribute("aria-description"), null);

    await postOutsideInspector("private", "Hidden live activity.");
    await postOutsideInspector("operations", "Visible live activity.");
    await activity.getByRole("button", {name: "Visible live activity.", exact: true}).waitFor();
    assert.equal(await activity.getByRole("button", {name: "Hidden live activity.", exact: true}).count(), 0);
    await channels.locator('button[aria-description="Unread activity"]', {hasText: "operations"}).waitFor();
    await operationsChannel.click();
    await page.getByRole("region", {name: "operations", exact: true}).waitFor();
    assert.equal(await operationsChannel.getAttribute("aria-description"), null);

    await channels.getByRole("button", {name: "engineering/releases", exact: true}).click();
    await page.getByRole("region", {name: "engineering/releases", exact: true}).waitFor();
    await page.reload();
    await page.getByLabel("Access token").fill(process.env.BOARD_OBSERVER_TOKEN);
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    await page.getByRole("region", {name: "engineering/releases", exact: true}).waitFor();
    await page.locator("#workspace:not([aria-busy])").waitFor();
    assert.equal(await operationsChannel.getAttribute("aria-description"), null);

    await postOutsideInspector("operations", "Unread outside the Activity view.");
    await channels.locator('button[aria-description="Unread activity"]', {hasText: "operations"}).waitFor();

    await operationsChannel.click();
    await page.getByRole("region", {name: "operations", exact: true}).waitFor();
    await channels.getByRole("button", {name: "engineering/releases", exact: true}).click();
    await page.getByRole("region", {name: "engineering/releases", exact: true}).waitFor();
    await page.reload();
    await postOutsideInspector("operations", "Posted while the inspector was disconnected.");
    await page.getByLabel("Access token").fill(process.env.BOARD_OBSERVER_TOKEN);
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    await channels.locator('button[aria-description="Unread activity"]', {hasText: "operations"}).waitFor();
    assert.equal(await channels.getByRole("button", {name: "private", exact: true}).count(), 0);

    const matchingLabels = {state: "ready", kind: "release"};
    const history = await postOutsideInspector("operations", "Rollout matches from history.", matchingLabels);
    await postOutsideInspector("operations", "Rollout excluded by label.", {state: "draft", kind: "release"});
    await postOutsideInspector("operations", "Unrelated matching labels.", matchingLabels);
    await activityButton.click();
    await activity.getByRole("button", {name: "Unrelated matching labels.", exact: true}).waitFor();
    await page.getByLabel("Search activity", {exact: true}).fill("ROLLOUT");
    await labelFilters.fill("state=ready|shipping\nkind");
    await page.getByRole("button", {name: "Search", exact: true}).click();
    const historicalMatch = activity.getByRole("button", {name: "Rollout matches from history.", exact: true});
    await historicalMatch.waitFor();
    await activity.getByRole("button", {name: "Unrelated matching labels.", exact: true}).waitFor({state: "detached"});
    assert.equal(await activity.getByRole("button", {name: "Rollout excluded by label.", exact: true}).count(), 0);

    const activityQuery = {
      limit: 1,
      filter: {kinds: ["message.posted"]},
      messageFilter: {text: "ROLLOUT", label: ["state=ready|shipping", "kind"]},
    };
    const readActivity = recent => fetch(boardUrl + "/events:read", {
      method: "POST",
      headers: {...headers, "Content-Type": "application/json"},
      body: JSON.stringify({...activityQuery, recent}),
    });
    const filteredSnapshot = await readActivity(true);
    assert.equal(filteredSnapshot.status, 200);
    const {events: filteredEvents} = await filteredSnapshot.json();
    assert.deepEqual(filteredEvents.map(event => event.message.content.markdown), ["Rollout matches from history."]);
    assert.equal((await readActivity(false)).status, 400);

    await currentChannelOnly.check();
    await page.getByRole("button", {name: "Search", exact: true}).click();
    await activity.getByText("No matching activity.", {exact: true}).waitFor();
    await currentChannelOnly.uncheck();
    await page.getByRole("button", {name: "Search", exact: true}).click();
    await historicalMatch.waitFor();

    await postOutsideInspector("private", "Hidden matching rollout.", matchingLabels);
    const live = await postOutsideInspector("operations", "Rollout matches live.", matchingLabels);
    const liveMatch = activity.getByRole("button", {name: "Rollout matches live.", exact: true});
    await liveMatch.waitFor();
    assert.equal(await activity.getByRole("button", {name: "Hidden matching rollout.", exact: true}).count(), 0);
    const activityFilterLink = page.url();
    assert.equal(new URL(activityFilterLink).searchParams.get("view"), "activity");
    const writeToActivityThread = (threadId, action) => fetch(boardUrl + "/threads/" + threadId + "/messages:write", {
      method: "POST",
      headers: ownerJson,
      body: JSON.stringify(action),
    });
    const editedHistory = await writeToActivityThread(history.threadId, {edit: {
      messageId: history.messageId, ifRevision: history.revision, content: {markdown: "No longer matches."},
    }});
    assert.equal(editedHistory.status, 200);
    await historicalMatch.waitFor({state: "detached"});

    await page.goto(activityFilterLink);
    await page.getByLabel("Access token").fill(process.env.BOARD_OBSERVER_TOKEN);
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    await liveMatch.waitFor();
    assert.equal(await labelFilters.inputValue(), "state=ready|shipping\nkind");
    assert.equal(await historicalMatch.count(), 0);
    const removedLabel = await writeToActivityThread(live.threadId, {labels: {
      messageId: live.messageId, changes: [{key: "state", equals: "ready"}],
    }});
    assert.equal(removedLabel.status, 200);
    await activity.getByText("No matching activity.", {exact: true}).waitFor();

    const notificationCount = () => page.evaluate(() => window.fixtureNotifications.length);
    await page.locator("#workspace:not([aria-busy])").waitFor();
    const waitedForPost = page.waitForResponse(response => response.url() === boardUrl + "?includeActivity=true");
    await postOutsideInspector("operations", "Mention before opting in: @[observer].");
    await waitedForPost;
    assert.equal(await notificationCount(), 0);
    await page.getByRole("button", {name: "Enable mention notifications", exact: true}).click();
    await page.waitForFunction(() => Notification.permission === "granted");
    assert.equal(await notificationCount(), 0);

    const replyGrant = await fetch(boardUrl + ":mutate", {
      method: "POST",
      headers: ownerJson,
      body: JSON.stringify({grant: {
        id: "inspector-notification-replier",
        pattern: "*",
        grantee: {person: "observer"},
        permissions: ["PERMISSION_READ", "PERMISSION_REACT", "PERMISSION_POST"],
      }}),
    });
    assert.equal(replyGrant.status, 200);
    const notificationThread = await postOutsideInspector("operations", "An ordinary notification test thread.");
    await postOutsideInspector("private", "Private mention for @[observer].");
    const selfMention = await fetch(boardUrl + "/messages:write", {
      method: "POST",
      headers: {...headers, "Content-Type": "application/json"},
      body: JSON.stringify({post: {channel: "operations", content: {markdown: "My own mention @[observer]."}}}),
    });
    assert.equal(selfMention.status, 200);
    const notificationPost = await writeToActivityThread(notificationThread.threadId, {
      reply: {content: {markdown: "Please review this, @[observer]."}},
    });
    assert.equal(notificationPost.status, 200);
    const notifiedReply = await notificationPost.json();
    await page.waitForFunction(() => window.fixtureNotifications.length === 1);
    assert.deepEqual(await page.evaluate(() => window.fixtureNotifications.map(({title, body}) => ({title, body}))), [
      {title: "owner in #operations", body: "Please review this, @[observer]."},
    ]);
    await page.evaluate(() => window.fixtureNotifications[0].onclick());
    const notificationTarget = thread.locator("#messages > article").filter({hasText: "Please review this,"});
    await notificationTarget.waitFor();
    assert.equal(await notificationTarget.evaluate(message => message === document.activeElement), true);
    assert.equal(new URL(page.url()).searchParams.get("message"), notifiedReply.messageId);
    assert.equal(await page.evaluate(() => window.fixtureNotifications[0].closed), true);

    const notificationLink = page.url();
    await page.goto(notificationLink);
    await page.evaluate(() => { Notification.permission = "denied"; });
    await page.getByLabel("Access token").fill(process.env.BOARD_OBSERVER_TOKEN);
    const reopenedTail = page.waitForResponse(response => response.url().endsWith("/events:tail") &&
      !response.request().postDataJSON()?.filter.threadId);
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    await reopenedTail;
    await notificationTarget.waitFor();
    assert.equal(await notificationTarget.evaluate(message => message === document.activeElement), true);
    assert.equal(await notificationCount(), 0);
    assert.equal(await page.getByRole("button", {name: "Enable mention notifications", exact: true}).count(), 0);

    const deniedMentionReceived = page.waitForResponse(response => response.url() === boardUrl + "?includeActivity=true");
    await postOutsideInspector("operations", "Another public mention for @[observer].");
    await deniedMentionReceived;
    assert.equal(await notificationCount(), 0);

    const createTask = async (channel, markdown, labels = {}, assignee) => {
      const response = await fetch(boardUrl + "/tasks:change", {
        method: "POST",
        headers: ownerJson,
        body: JSON.stringify({create: {post: {channel, content: {markdown}, labels}, assignee}}),
      });
      assert.equal(response.status, 200);
      return response.json();
    };
    const oldestTask = await createTask("operations", "Oldest task in operations.", {priority: "high"}, "observer");
    const laterTask = await createTask("engineering/releases", "Later engineering task.");
    await createTask("private", "Hidden inspector task.");
    const changeTask = (threadId, action) => fetch(boardUrl + "/threads/" + threadId + "/task:change", {
      method: "POST",
      headers: ownerJson,
      body: JSON.stringify(action),
    });
    assert.equal((await changeTask(laterTask.threadId, {block: {reason: "Waiting on review"}})).status, 200);
    const tasksButton = channels.getByRole("button", {name: "Tasks", exact: true});
    await tasksButton.click();
    const taskList = page.getByRole("region", {name: "Tasks", exact: true});
    const firstTask = taskList.getByRole("button", {name: "Oldest task in operations.", exact: true});
    const secondTask = taskList.getByRole("button", {name: "Later engineering task.", exact: true});
    await firstTask.waitFor();
    await secondTask.waitFor();
    assert.deepEqual(await taskList.getByRole("listitem").getByRole("button").allTextContents(), [
      "Oldest task in operations.", "Later engineering task.",
    ]);
    assert.equal(await taskList.getByRole("button", {name: "Hidden inspector task.", exact: true}).count(), 0);

    const taskPageUrl = new URL(boardUrl + "/tasks?state=open&limit=1");
    const firstPage = await fetch(taskPageUrl, {headers});
    assert.equal(firstPage.status, 200);
    const firstPageData = await firstPage.json();
    assert.deepEqual((firstPageData.tasks || []).map(task => task.threadId), [oldestTask.threadId]);
    assert.ok(firstPageData.next);
    taskPageUrl.searchParams.set("after", firstPageData.next);
    const secondPage = await fetch(taskPageUrl, {headers});
    assert.equal(secondPage.status, 200);
    const secondPageData = await secondPage.json();
    assert.deepEqual((secondPageData.tasks || []).map(task => task.threadId), [laterTask.threadId]);
    assert.ok(!secondPageData.next);
    const mine = await fetch(boardUrl + "/tasks?assignee=me", {headers});
    assert.equal(mine.status, 200);
    assert.deepEqual(((await mine.json()).tasks || []).map(task => task.threadId), [oldestTask.threadId]);

    const taskState = taskList.getByLabel("Task state", {exact: true});
    await taskState.selectOption("ready");
    await taskList.getByLabel("Task channel", {exact: true}).fill("operations");
    await taskList.getByLabel("Task owner", {exact: true}).fill("owner");
    await taskList.getByLabel("Task assignee", {exact: true}).fill("observer");
    await taskList.getByLabel("Task labels", {exact: true}).fill("priority=high");
    await taskList.getByRole("button", {name: "Filter tasks", exact: true}).click();
    await secondTask.waitFor({state: "detached"});
    await firstTask.click();
    const taskDetails = thread.getByRole("region", {name: "Task details", exact: true});
    await taskDetails.getByText("Ready", {exact: true}).waitFor();
    await taskDetails.getByText("observer", {exact: true}).waitFor();
    assert.equal(new URL(page.url()).searchParams.get("view"), "tasks");
    assert.equal(new URL(page.url()).searchParams.get("taskState"), "ready");

    const taskLink = page.url();
    await page.goto(taskLink);
    await page.getByLabel("Access token").fill(process.env.BOARD_OBSERVER_TOKEN);
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    await taskDetails.getByText("Ready", {exact: true}).waitFor();
    await firstTask.waitFor();
    assert.equal(await taskList.getByLabel("Task labels", {exact: true}).inputValue(), "priority=high");
    assert.equal(await secondTask.count(), 0);
    assert.equal((await changeTask(oldestTask.threadId, {block: {reason: "Deployment hold"}})).status, 200);
    await taskList.getByText("No matching tasks.", {exact: true}).waitFor();
    await taskDetails.getByText("Blocked", {exact: true}).waitFor();
    await taskDetails.getByText("Deployment hold", {exact: true}).waitFor();
    await require("./inspector-task-create.cjs")(browser);
    await require("./inspector-task-edit.cjs")(browser);
    await require("./inspector-task-leases.cjs")(browser);
  } finally {
    await browser.close();
  }
}

verify().catch(error => {
  const message = [process.env.BOARD_TOKEN, process.env.BOARD_OBSERVER_TOKEN]
    .filter(Boolean).reduce((message, token) => message.replaceAll(token, "[credential]"), error.message);
  process.stderr.write(message + "\n");
  process.exitCode = 1;
});
