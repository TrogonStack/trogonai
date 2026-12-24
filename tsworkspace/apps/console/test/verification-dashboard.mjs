// Inspect a running signed integration or its read-only journal. Never sign or advance it.
import assert from 'node:assert/strict';
import test from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';

import { JSDOM } from 'jsdom';

const [port, phase = 'complete'] = process.argv.slice(2);
assert.match(port, /^\d+$/);
assert.ok(['review', 'complete'].includes(phase));
const base = 'http://127.0.0.1:' + port;

async function read(path) {
  const response = await fetch(base + path, { redirect: 'error', signal: AbortSignal.timeout(15000) });
  assert.equal(response.status, 200, path);
  return response;
}

test(
  'signed Scheduler dashboard follows the operator journal without browser approvals',
  { timeout: 60000 },
  async (t) => {
    const state = await (await read('/api/project')).json();
    assert.equal(state.project, 'signed-test');
    assert.ok(['observe', 'operator'].includes(state.mode));
    const { window } = new JSDOM(await (await read('/')).text(), {
      url: base,
      runScripts: 'outside-only',
      pretendToBeVisual: true,
    });
    t.after(() => window.close());
    const find = (selector) => window.document.querySelector(selector);
    const count = (selector) => window.document.querySelectorAll(selector).length;
    const visible = async (selector) => {
      for (let i = 0; i < 150; i++) {
        if (find(selector)) return find(selector);
        await delay(100);
      }
      assert.fail('Dashboard did not render ' + selector);
    };
    const go = async (hash) => {
      window.location.hash = hash;
      await visible('nav a[aria-current][href="#' + hash + '"]');
    };
    const writes = [];
    window.fetch = (path, options = {}) => {
      if (options.method && options.method !== 'GET') {
        writes.push(path);
        throw new Error('Unexpected dashboard write');
      }
      return read(path);
    };
    window.HTMLDialogElement.prototype.showModal = function () {
      this.open = true;
    };
    window.HTMLDialogElement.prototype.close = function () {
      this.open = false;
    };
    window.eval(await (await read('/app.js')).text());
    await visible('.node');
    assert.equal(find('#scope').textContent, state.project);
    assert.match(find('#title').textContent, /disposable identities/);
    assert.equal(find('[data-action="approve"], [data-action="incident"]'), null);
    assert.equal(count('.node'), 10);
    if (phase === 'review') {
      assert.equal(state.mode, 'operator');
      assert.ok(state.progress.review);
      assert.equal(state.progress.position, state.position);
      assert.match(find('#content').textContent, /Waiting for their signature/);
      assert.match(find('[data-download]').textContent, /Review request/);
      find('[data-action="resume"]').click();
      assert.ok(find('dialog').open);
      assert.match(find('#dialog-title').textContent, /Resume workflow/);
      find('dialog .actions [data-close]').click();
      assert.equal(find('dialog').open, false);
    } else {
      assert.equal(find('[data-action], [data-download]'), null);
      if (state.mode === 'observe') {
        assert.match(find('#content').textContent, /saved test run/);
      } else {
        assert.equal(state.progress.stage, 'complete');
        assert.equal(state.progress.position, state.position);
        assert.equal(state.proof.claims['source-proof'].reusable, true);
      }
      assert.equal(state.target.phase, 'routed');
      assert.ok(find('#content').textContent.includes(state.target.artifact_ref));
      assert.ok(count('.tracer') >= (state.route_expired ? 7 : 8));
      for (const tab of ['claims', 'tasks', 'checks', 'releases']) {
        await go(tab);
        find('#content [data-row]').click();
        assert.ok(find('dialog').open);
        assert.ok(find('#dialog-title').textContent);
        find('[data-close]').click();
      }
      await go('evidence');
      await visible('#content details');
      for (const id of ['design-proof', 'source-proof']) {
        assert.ok(find('#content').textContent.includes('Pinned evidence · ' + id));
      }
      if (state.mode === 'operator') {
        (await visible('#content [data-row]')).click();
        assert.match(find('dialog').textContent, /Reproduce/);
        find('[data-close]').click();
      }
      await go('runtime');
      assert.equal(count('#content [data-row]'), state.reports.length);
      for (const [i, report] of state.reports.entries()) {
        assert.ok(report.archived && report.cleaned && report.result);
        assert.equal(report.phase, 'completed');
        assert.equal(report.comparison.routed, true);
        assert.equal(report.comparison.schedule_id, report.schedule);
        assert.equal(report.comparison.artifact, state.target.artifact_ref);
        assert.equal(report.comparison.deployment, state.target.deployment_ref);
        assert.equal(report.comparison.generation, state.target.generation);
        find('#content [data-row="' + i + '"]').click();
        assert.match(
          find('dialog').textContent,
          state.route_expired ? /No match to current route/ : /matched this deployment on Create and Resume/,
        );
        find('[data-close]').click();
      }
      await go('journal');
      assert.equal(count('#content .event'), state.position);
      find('#query').value = 'DeploymentCompleted';
      find('#query').dispatchEvent(new window.Event('input'));
      assert.equal(count('#content .event'), 1);
      find('#content .event').click();
      assert.match(find('dialog').textContent, /wf-complete/);
      find('[data-close]').click();
    }
    assert.deepEqual(writes, []);
    assert.equal((await (await read('/api/project')).json()).head, state.head);
  },
);
