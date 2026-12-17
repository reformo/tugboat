import test from 'node:test';
import assert from 'node:assert/strict';
import { deferred, flush, interfaceHarness } from './frontend-harness.mjs';

const complete = bytes => ({ status: 'complete', bytes });
const unknown = { status: 'unknown', bytes: null };
const projects = [
  { projectId: 'first', environmentId: 'a'.repeat(32), name: 'First', home: complete(1024), breakdown: [['npm', complete(0)]], writableLayer: unknown },
  { projectId: 'second', environmentId: 'b'.repeat(32), name: 'A second project with a long name '.repeat(5), home: complete(4096), breakdown: [], writableLayer: unknown },
];
const report = overrides => ({
  runtime: 'Tugboat Dev', volume: 'Fixture volume', scannedAt: '2026-12-06T08:00:00Z',
  hostFree: complete(1024 * 1024), store: 'detached', storeNote: null, storeAllocation: complete(4096),
  storeInternal: unknown, homes: { status: 'partial', bytes: 5120 }, packageCache: complete(0), projects, guests: [], guestNote: null,
  ...overrides,
});
const before = { allocatedBytes: 4096, hostFreeBytes: 1024 * 1024, internalBytes: null };
const compactReview = { kind: 'compact-store', token: 'reviewed-compact', before };
const app = async (t, handlers) => {
  const harness = await interfaceHarness({ cancel_storage_scan: () => null, cancel_storage_preview: () => null, ...handlers });
  t.after(() => harness.dom.window.close());
  await harness.ready;
  harness.element('settings-navigation').click();
  harness.element('settings-tab-storage').click();
  return harness;
};

test('Storage scans on demand, preserves zero, and restores focus when a review is canceled', async t => {
  const harness = await app(t, { storage_scan: () => report(), storage_preview: () => compactReview });
  assert.equal(harness.calls.some(call => call.command === 'storage_scan'), false);
  harness.element('storage-analyze').click();
  await flush();
  assert.match(harness.element('storage-summary').textContent, /Tugboat Dev · Fixture volume/);
  assert.match(harness.element('storage-totals').textContent, /Used inside HullUnknown/);
  assert.match(harness.element('storage-totals').textContent, /partial/);
  assert.match(harness.element('storage-totals').textContent, /cache0 B/);
  harness.element('storage-review-compact').click();
  await flush();
  const document = harness.dom.window.document;
  assert.equal(document.activeElement.id, 'storage-cancel-review');
  harness.element('settings-view').dispatchEvent(new harness.dom.window.KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }));
  assert.equal(document.activeElement.id, 'storage-apply');
  harness.element('settings-view').dispatchEvent(new harness.dom.window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
  assert.equal(document.activeElement.id, 'storage-review-compact');
  assert.equal(harness.calls.filter(call => call.command === 'storage_apply').length, 0);
});

test('Storage refuses busy or stale reviews and refreshes after one confirmed zero-change operation', async t => {
  const applying = deferred();
  let attempts = 0;
  const harness = await app(t, {
    storage_scan: () => report(),
    storage_preview: () => {
      if (++attempts === 1) throw new Error('A Hull instance is active. Stop the guest and retry.');
      return compactReview;
    },
    storage_apply: () => attempts === 2 ? Promise.reject(new Error('The store changed. Review it again.')) : applying.promise,
  });
  const click = async id => { harness.element(id).click(); await flush(); };
  await click('storage-analyze');
  await click('storage-review-compact');
  assert.match(harness.element('storage-status').textContent, /active/);
  await click('storage-review-compact');
  await click('storage-apply');
  assert.match(harness.element('storage-status').textContent, /changed/);
  await click('storage-review-compact');
  await click('storage-apply');
  await click('storage-apply');
  assert.equal(harness.calls.filter(call => call.command === 'storage_apply').length, 2);
  applying.resolve({ kind: 'compact-store', before, after: before });
  await flush();
  assert.match(harness.element('storage-result-message').textContent, /No change/);
  assert.equal(harness.calls.filter(call => call.command === 'storage_scan').length, 2);
});

test('Storage cancels closed scans and invalidates project reviews when the selection changes', async t => {
  const oldScan = deferred();
  const oldReview = deferred();
  let scans = 0;
  const harness = await app(t, {
    storage_scan: () => ++scans === 1 ? oldScan.promise : report(),
    storage_preview: () => oldReview.promise,
  });
  harness.element('storage-analyze').click();
  harness.element('close-settings').click();
  harness.element('settings-navigation').click();
  harness.element('settings-tab-storage').click();
  harness.element('storage-analyze').click();
  await flush();
  oldScan.resolve(report({ runtime: 'Stale result', projects: [] }));
  await flush();
  assert.match(harness.element('storage-summary').textContent, /Tugboat Dev/);
  harness.element('storage-review-installations').click();
  await flush();
  const project = harness.element('storage-project');
  project.value = 'second';
  project.dispatchEvent(new harness.dom.window.Event('change'));
  oldReview.resolve({ kind: 'remove-installations', token: 'old', projectName: 'First', agent: 'codex', review: { candidates: [], protected: [] } });
  await flush();
  assert.equal(harness.element('storage-review').hidden, true);
  for (const command of ['cancel_storage_scan', 'cancel_storage_preview']) {
    assert.equal(harness.calls.filter(call => call.command === command).length, 1);
  }
});

test('Storage protects empty or denied targets and applies cleanup for the selected agent only', async t => {
  const item = { name: 'old-installation', version: '1.0.0', reason: 'Older verified activation', allocatedBytes: 1024 };
  let step = 0;
  const harness = await app(t, {
    storage_scan: () => step === 0 ? report({ projects: [], store: 'missing' }) : report(),
    storage_preview: ({ action }) => {
      assert.equal(action.kind, 'remove-installations');
      assert.equal(action.projectId, 'second');
      assert.equal(action.environmentId, projects[1].environmentId);
      assert.equal(action.agent, 'claude-code');
      if (step === 1) throw new Error('The guest home does not have verified ownership.');
      return {
        kind: 'remove-installations', token: step === 2 ? null : 'verified-installations',
        projectName: projects[1].name, agent: 'claude-code',
        review: { candidates: step === 2 ? [] : [item], protected: [{ ...item, reason: 'Previous verified activation' }] },
      };
    },
    storage_apply: ({ token }) => {
      assert.equal(token, 'verified-installations');
      return { kind: 'remove-installations', result: { removed: [item], skipped: [] } };
    },
  });
  const click = async id => { harness.element(id).click(); await flush(); };
  await click('storage-analyze');
  assert.match(harness.element('storage-project-list').textContent, /No registered projects/);
  assert.equal(harness.element('storage-review-compact').disabled, true);
  step = 1;
  await click('storage-analyze');
  harness.element('storage-project').value = 'second';
  harness.element('storage-agent').value = 'claude-code';
  await click('storage-review-installations');
  assert.match(harness.element('storage-status').textContent, /ownership/);
  step = 2;
  await click('storage-review-installations');
  assert.equal(harness.element('storage-apply').hidden, true);
  assert.match(harness.element('storage-protected-items').textContent, /Previous verified activation/);
  await click('storage-cancel-review');
  step = 3;
  await click('storage-review-installations');
  await click('storage-apply');
  assert.match(harness.element('storage-result-message').textContent, /Removed 1 installation using 1 KiB/);
});

const guest = {
  reference: 'tugboat-project@first', sandbox: 'brig-tugboat-project-first', projectName: 'First',
  status: 'stopped', writableBytes: 2048, blocked: null,
};
const standalone = { ...guest, reference: null, projectName: null, sandbox: 'standalone', writableBytes: 0 };

test('Storage pairs Brig and Hull, protects busy guests, and removes only the confirmed guest', async t => {
  const sibling = { ...standalone, sandbox: 'sibling', status: 'running', blocked: 'Stop this guest before removal.' };
  let guests = [guest, standalone, sibling];
  const harness = await app(t, {
    storage_scan: () => report({ store: 'attached', guests }),
    storage_preview: ({ action }) => {
      assert.deepEqual({ ...action }, { kind: 'remove-guest', sandbox: guest.sandbox, reference: guest.reference });
      return { kind: 'remove-guest', token: 'only-first', guest };
    },
    storage_apply: ({ token }) => {
      assert.equal(token, 'only-first');
      guests = [standalone, sibling];
      return { kind: 'remove-guest', sandbox: guest.sandbox };
    },
  });
  const list = harness.element('storage-guest-list');
  harness.element('storage-analyze').click();
  await flush();
  assert.equal(list.children.length, 3);
  assert.equal(list.querySelectorAll('button').length, 2);
  assert.match(list.textContent, /2 KiB/);
  assert.match(list.textContent, /0 B/);
  assert.match(list.textContent, /Stop this guest/);
  const first = list.querySelector('button');
  first.click();
  await flush();
  assert.match(harness.element('storage-review-measurement').textContent, /tugboat-project@first.*brig-tugboat-project-first/);
  assert.match(harness.element('storage-review-scope').textContent, /persistent guest home/);
  assert.equal(harness.dom.window.document.activeElement.id, 'storage-cancel-review');
  harness.element('storage-cancel-review').click();
  assert.equal(harness.dom.window.document.activeElement, first);
  assert.equal(harness.calls.some(call => call.command === 'storage_apply'), false);
  first.click();
  await flush();
  harness.element('storage-apply').click();
  harness.element('storage-apply').click();
  await flush();
  assert.equal(harness.calls.filter(call => call.command === 'storage_apply').length, 1);
  assert.match(harness.element('storage-result-message').textContent, /brig-tugboat-project-first.*compaction/);
  assert.equal(list.children.length, 2);
  assert.doesNotMatch(list.textContent, /tugboat-project/);
  assert.match(list.textContent, /sibling/);
});

test('Standalone Hull removal checks the target, reports failure and ignores a canceled review', async t => {
  const late = deferred();
  let tries = 0;
  const harness = await app(t, {
    storage_scan: () => report({ store: 'attached', projects: [], guests: [standalone] }),
    storage_preview: ({ action }) => {
      assert.deepEqual({ ...action }, { kind: 'remove-guest', sandbox: 'standalone', reference: null });
      if (++tries === 3) return late.promise;
      return { kind: 'remove-guest', token: 'reviewed', guest: tries === 1 ? guest : standalone };
    },
    storage_apply: () => { throw new Error('Guest changed during review.'); },
  });
  harness.element('storage-analyze').click();
  await flush();
  const remove = harness.element('storage-guest-list').querySelector('button');
  remove.click();
  await flush();
  assert.equal(harness.element('storage-review').hidden, true);
  assert.match(harness.element('storage-status').textContent, /guest changed/i);
  remove.click();
  await flush();
  assert.doesNotMatch(harness.element('storage-review-measurement').textContent, /Brig/);
  assert.equal(harness.element('storage-apply').textContent, 'Remove guest');
  harness.element('storage-apply').click();
  await flush();
  assert.match(harness.element('storage-status').textContent, /during review/);
  assert.equal(harness.element('storage-result').hidden, true);
  remove.click();
  assert.equal(remove.textContent, 'Checking…');
  harness.element('settings-tab-general').click();
  assert.equal(remove.textContent, 'Remove…');
  late.resolve({ kind: 'remove-guest', token: 'late', guest: standalone });
  await flush();
  assert.equal(harness.element('storage-review').hidden, true);
  assert.equal(harness.calls.filter(call => call.command === 'storage_apply').length, 1);
});

test('Storage distinguishes unavailable, unverified and empty guest inventories', async t => {
  const reports = [
    report({ guests: [{ ...guest, status: 'unknown', blocked: 'Hull instance unavailable.' }] }),
    report({ store: 'attached', guestNote: 'Unverified Brig index.' }),
    report({ store: 'attached' }),
  ];
  const harness = await app(t, { storage_scan: () => reports.shift() });
  for (const note of [/detached/, /Unverified/, /No Brig sessions/]) {
    harness.element('storage-analyze').click();
    await flush();
    assert.match(harness.element('storage-guest-note').textContent, note);
    assert.equal(harness.element('storage-guest-list').querySelector('button'), null);
  }
});
