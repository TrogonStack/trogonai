import type { Locator, Page } from 'playwright-core';

const PROJECT = 'shop';
const TEAM = 'checkout';
const AGENT = 'sol';
const CHANNEL = 'reviews';
const FIRST_PAGE = Array.from({ length: 32 }, (_, i) => 'Checkout update ' + (i + 1));
const NOTE = 'Checkout status note.';
const REPLY = 'Acknowledged on checkout.';

async function visible(locator: Locator) {
  await locator.waitFor({ state: 'visible' });
}

async function gone(locator: Locator) {
  await locator.waitFor({ state: 'hidden' });
}

function button(page: Page | Locator, name: string | RegExp) {
  return page.getByRole('button', { name, exact: true });
}

async function fillNamed(page: Page, name: string, value: string) {
  await page.getByRole('textbox', { name, exact: true }).fill(value);
}

async function lookupTeam(page: Page) {
  await fillNamed(page, 'Project ID', PROJECT);
  await fillNamed(page, 'Team ID', TEAM);
  await button(page, 'View roster').click();
}

async function refreshRoster(page: Page) {
  await button(page, 'Refresh').click();
}

async function refreshChannel(page: Page) {
  await button(page, 'Refresh channel').click();
}

async function waitOwnerRoster(page: Page) {
  await visible(page.getByText('No handoff activity for this team.'));
}

async function waitMemberRoster(page: Page) {
  await visible(page.getByText('You do not have access to this handoff activity.'));
}

async function openChannel(page: Page) {
  await page
    .getByRole('list', { name: 'Discovered channels' })
    .getByRole('button', { name: CHANNEL, exact: true })
    .click();
  await visible(page.getByText('Reader cursor', { exact: true }));
}

async function expectCursor(page: Page, revision: string) {
  await visible(
    page
      .locator('dt')
      .filter({ hasText: /^Reader cursor$/ })
      .locator('..')
      .getByText(revision, { exact: true }),
  );
}

async function assertHasPost(page: Page, text: string) {
  const posts = page.getByRole('list', { name: 'Channel posts' });
  await visible(posts.getByText(text, { exact: true }));
}

async function assertNoComposer(page: Page) {
  await gone(page.getByRole('textbox', { name: 'Message' }));
}

async function createTeam(owner: Page) {
  await lookupTeam(owner);
  await visible(owner.getByText('No team found for this project and team ID.'));
  await button(owner, 'Review create team').click();
  const dialog = owner.getByRole('dialog');
  await visible(dialog.getByRole('heading', { name: 'Create team?' }));
  await button(dialog, 'Confirm create').click();
  await gone(dialog);
  await waitOwnerRoster(owner);
  await visible(owner.getByRole('textbox', { name: 'Agent ID to add' }));
}

async function addSol(owner: Page) {
  await fillNamed(owner, 'Agent ID to add', AGENT);
  await button(owner, 'Review add').click();
  const dialog = owner.getByRole('dialog');
  await visible(dialog.getByRole('heading', { name: 'Add member?' }));
  await visible(dialog.getByText(AGENT, { exact: true }));
  await button(dialog, 'Confirm add').click();
  await gone(dialog);
  await visible(owner.getByRole('list', { name: 'Team members' }).getByText(AGENT, { exact: true }));
}

async function createAndJoinChannel(owner: Page, member: Page) {
  await fillNamed(owner, 'Channel ID', CHANNEL);
  await button(owner, 'Create channel').click();
  await button(owner, 'Join').click();
  await visible(owner.getByRole('textbox', { name: 'Message' }));

  await lookupTeam(member);
  await waitMemberRoster(member);
  await openChannel(member);
  await button(member, 'Join').click();
  await visible(member.getByRole('textbox', { name: 'Message' }));
}

async function postAs(page: Page, text: string) {
  const message = page.getByRole('textbox', { name: 'Message' });
  await message.fill(text);
  await button(page, 'Send').click();
  await assertHasPost(page, text);
}

async function markFirstPage(page: Page) {
  // Create and both joins precede the 32 posts.
  await button(page, 'Mark read through 35').click();
  await expectCursor(page, '35');
}

async function reopenConversation(page: Page, role: 'owner' | 'member') {
  await page.reload({ waitUntil: 'domcontentloaded' });
  await visible(page.getByRole('heading', { name: 'Agent teams' }));
  await lookupTeam(page);
  if (role === 'owner') await waitOwnerRoster(page);
  else await waitMemberRoster(page);
  await openChannel(page);
}

async function assertIndependentCursors(owner: Page, member: Page) {
  await assertHasPost(owner, NOTE);
  await expectCursor(owner, '35');
  await expectCursor(member, '3');
  await visible(owner.getByLabel('1 unread post', { exact: true }));
  await visible(member.getByLabel('33 unread posts', { exact: true }));
  const posts = member.getByRole('list', { name: 'Channel posts' });
  const texts = await posts.getByRole('listitem').locator('p').allTextContents();
  if (texts.length !== FIRST_PAGE.length || texts.some((text, i) => text !== FIRST_PAGE[i])) {
    throw new Error('First unread page changed after replacement');
  }
  await button(member, 'Next unread page').click();
  await assertHasPost(member, NOTE);
  await expectCursor(member, '3');
  await button(member, 'First unread page').click();
  await assertHasPost(member, FIRST_PAGE[0]);
  await markFirstPage(member);
  await assertHasPost(member, NOTE);
  await visible(member.getByLabel('1 unread post', { exact: true }));
}

async function expectAccessLost(page: Page) {
  await page.getByText('You do not have access to this team.').waitFor({ timeout: 20_000 });
  await gone(button(page, 'Refresh channel'));
  await gone(page.getByRole('list', { name: 'Channel posts' }));
  await gone(page.getByRole('list', { name: 'Discovered channels' }));
  await gone(page.getByRole('list', { name: 'Team members' }));
  await assertNoComposer(page);
  for (const text of [NOTE, REPLY]) {
    if ((await page.getByText(text, { exact: true }).count()) !== 0) {
      throw new Error('Channel text remained in the document after access loss');
    }
  }
}

async function assertMemberStillHasChannel(member: Page) {
  await reopenConversation(member, 'member');
  await assertHasPost(member, NOTE);
  await assertHasPost(member, REPLY);
  await visible(member.getByRole('textbox', { name: 'Message' }));
}

async function assertMemberRestored(member: Page) {
  await refreshRoster(member);
  await waitMemberRoster(member);
  await openChannel(member);
  await assertHasPost(member, NOTE);
  await assertHasPost(member, REPLY);
  await visible(member.getByRole('textbox', { name: 'Message' }));
}

async function assertOwnerStillDenied(owner: Page) {
  await owner.reload();
  await lookupTeam(owner);
  await expectAccessLost(owner);
}

/**
 * Drive the signed Console Teams UI for independent channel readers.
 * Caller signs both pages into `/teams` before invoking this.
 */
export async function runScenario(
  owner: Page,
  member: Page,
  control: (action: 'replace' | 'revoke' | 'archive' | 'reopen') => Promise<void>,
): Promise<void> {
  await visible(owner.getByRole('heading', { name: 'Agent teams' }));
  await visible(member.getByRole('heading', { name: 'Agent teams' }));

  await createTeam(owner);
  await addSol(owner);
  await createAndJoinChannel(owner, member);

  // Joining changes the expected revision for both readers.
  await refreshChannel(owner);
  await visible(owner.getByRole('list', { name: 'Discovered channels' }).getByText('rev 3', { exact: true }));
  for (const text of FIRST_PAGE) await postAs(owner, text);
  await markFirstPage(owner);
  await visible(owner.getByText('No posts in this channel view.'));
  await postAs(owner, NOTE);
  await refreshChannel(member);
  await assertHasPost(member, FIRST_PAGE[0]);
  await visible(member.getByLabel('33 unread posts', { exact: true }));

  await control('replace');

  await reopenConversation(owner, 'owner');
  await reopenConversation(member, 'member');
  await assertIndependentCursors(owner, member);

  await button(member, /^Reply to /).click();
  await postAs(member, REPLY);
  await refreshChannel(owner);
  await assertHasPost(owner, REPLY);

  // Let the visible roster's own refresh discover access loss on the open page.
  await owner.bringToFront();
  await control('revoke');
  await expectAccessLost(owner);
  await assertMemberStillHasChannel(member);

  await control('archive');
  await refreshRoster(member);
  await expectAccessLost(member);

  await control('reopen');
  await assertMemberRestored(member);
  await assertOwnerStillDenied(owner);
}
