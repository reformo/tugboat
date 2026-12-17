import assert from 'node:assert/strict';
import test from 'node:test';
import { deferred, flush, interfaceHarness, project } from './frontend-harness.mjs';

test('reviews repository targets as text and discards a late plan after settings close', async t => {
  const late = deferred();
  const harness = await interfaceHarness({
    recent_projects: () => [project],
    review_brigfile: ({ target }) => target === 'test' ? late.promise : {
      targets: ['dev', 'test'], selected: 'dev', refused: true, text: 'Refused · <img src="fixture">',
    },
  });
  t.after(() => harness.dom.window.close());
  await harness.ready;
  harness.element('sidebar-project-list').querySelector('[data-project-id]').click();
  await flush();
  harness.element('project-settings-button').click();
  await flush();
  harness.element('review-brigfile').click();
  await flush();
  const view = harness.element('brigfile-plan');
  assert.match(view.textContent, /Refused.*<img/);
  assert.equal(view.children.length, 0);
  const select = harness.element('brigfile-target');
  assert.equal(select.options.length, 2);
  select.value = 'test';
  select.dispatchEvent(new harness.dom.window.Event('change'));
  harness.element('close-project-settings').click();
  late.resolve({ targets: ['test'], selected: 'test', text: 'stale', refused: false });
  await flush();
  assert.equal(view.textContent, '');
  assert.equal(view.hidden, true);
  assert.deepEqual(harness.calls.filter(call => call.command === 'review_brigfile').map(call => call.args.target), [null, 'test']);
});
