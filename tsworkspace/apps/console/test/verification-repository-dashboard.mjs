// Exercise the embedded dashboard against the same local journal as the checkout test.
import assert from 'node:assert/strict';
import { setTimeout as delay } from 'node:timers/promises';

import { JSDOM } from 'jsdom';
const [port, commit, profile] = process.argv.slice(2);
assert.match(port, /^\d+$/);
const base = 'http://127.0.0.1:' + port;
const { window } = new JSDOM(await (await fetch(base)).text(), {
  url: base,
  runScripts: 'outside-only',
  pretendToBeVisual: true,
});
const find = (selector) => window.document.querySelector(selector);
const waitFor = async (selector) => {
  for (let i = 0; i < 100; i++) {
    if (find(selector)) return find(selector);
    await delay(100);
  }
  assert.fail(
    'Dashboard did not render ' +
      selector +
      ' / ' +
      find('#connection').textContent +
      ' / ' +
      find('#scope').textContent +
      ' / ' +
      find('#content').textContent.slice(0, 90),
  );
};

try {
  window.fetch = (path, opts) => fetch(base + path, { ...opts, signal: AbortSignal.timeout(12000) });
  window.HTMLDialogElement.prototype.showModal = function () {
    this.open = true;
  };
  window.HTMLDialogElement.prototype.close = function () {
    this.open = false;
  };
  window.eval(await (await fetch(base + '/app.js')).text());
  await waitFor('[data-row="removal"]');
  assert.equal(find('#scope').textContent, 'repo-test');
  assert.ok(find('#content').textContent.includes(commit));
  const pending = profile === 'partial';
  if (pending) {
    assert.match(find('#content').textContent, /trogon verify status/);
    assert.doesNotMatch(find('#content').textContent, /trogon verify (release|confirm)/);
  } else {
    assert.match(find('#content').textContent, /trogon verify release/);
    assert.match(find('#content').textContent, /trogon verify confirm FILE/);
  }
  assert.equal(find('.node, [data-action], [href="#runtime"], [href="#releases"]'), null);
  const response = await window.fetch('/api/project');
  assert.equal(response.status, 200);
  const snapshot = await response.json();
  assert.equal(snapshot.project, 'repo-test-' + commit);
  const expected = [['removal', 'Lean', 'removalPreventsResume']];
  if (profile === 'mixed' || pending) {
    expected.push(
      ['journal', 'TLC', 'RefreshGuard.cfg'],
      ['scheduler-interleavings', 'Hydro', 'resurrection_is_detected'],
    );
  }
  const claims = Object.values(snapshot.proof.claims);
  assert.equal(claims.length, expected.length);
  const reusable = claims.filter((claim) => claim.reusable).length;
  assert.equal(reusable, pending ? 1 : expected.length);
  assert.equal(find('.metric[href="#claims"] span').textContent, 'Reusable claims');
  assert.equal(find('.metric[href="#claims"] .row').textContent, `${reusable} of ${claims.length}`);
  const field = (label, root = find('dialog')) =>
    [...root.querySelectorAll('dt')].find((node) => node.textContent === label)?.nextElementSibling?.textContent;
  const work = snapshot.repository_work;
  assert.ok(work, 'Missing requirement work for the submitted report');
  assert.equal(work.project, snapshot.project);
  assert.equal(work.report, snapshot.claims.removal.manifest);
  assert.match(work.manifest, /^[a-f0-9]{64}$/);
  assert.deepEqual([work.requirements, work.questions, work.proposals], [2, 1, 4]);
  const summary = [...window.document.querySelectorAll('#content h2')]
    .find((heading) => heading.textContent === 'Requirement work')
    ?.closest('section');
  assert.ok(summary);
  assert.equal(field('Requirements', summary), String(work.requirements));
  assert.equal(field('Open questions', summary), String(work.questions));
  assert.equal(field('Proposed tasks', summary), String(work.proposals));
  assert.equal(field('Manifest SHA-256', summary), work.manifest);
  assert.match(summary.textContent, /unproved even after publication/);
  assert.equal(summary.querySelector('code').textContent, 'trogon verify plan --submission');
  assert.equal(summary.querySelector('a, button'), null);
  for (const [id, method, evidence] of expected) {
    const row = await waitFor('[data-row="' + id + '"]');
    assert.ok(row.querySelector('p').textContent.startsWith(method + ' · '));
    row.click();
    assert.ok(find('dialog').open);
    assert.equal(find('#dialog-title').textContent, id);
    assert.ok(find('dialog').textContent.includes(evidence));
    assert.equal(field('Method'), method);
    const claim = snapshot.proof.claims[id];
    assert.equal(field('Reusable'), claim.reusable ? 'Yes' : 'No');
    if (claim.reusable) {
      assert.match(claim.publication, /^[a-f0-9]{64}$/);
      assert.equal(field('Guarantee reference'), claim.publication);
    } else {
      assert.equal(field('Guarantee reference'), undefined);
    }
    find('[data-close]').click();
  }
  window.location.hash = 'evidence';
  await waitFor('nav a[aria-current][href="#evidence"]');
  assert.match(find('#content').textContent, /BrokenRemoval.lean/);
  window.location.hash = 'journal';
  await waitFor('nav a[aria-current][href="#journal"]');
  assert.ok(find('#content .event'));
} finally {
  window.close();
}
