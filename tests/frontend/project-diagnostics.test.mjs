import assert from 'node:assert/strict';
import test from 'node:test';
import { deferred, flush, interfaceHarness, project } from './frontend-harness.mjs';

test('report review rejects late results, exports a fingerprint, and handles cancellation', async t => {
  const late = deferred();
  const sibling = { ...project, id: 'second', name: 'Second', environmentId: 'b'.repeat(32), label: 'second', path: '/fixture/second' };
  const projects = [project, sibling];
  const harness = await interfaceHarness({
    recent_projects: () => projects,
    open_project: ({ identifier }) => projects.find(item => item.id === identifier),
    read_project_preferences: ({ identifier }) => ({ project: projects.find(item => item.id === identifier), options: { cpus: 4, memoryMb: 4096, network: 'isolated', verification: 'require' } }),
    project_diagnostics: ({ identifier }) => identifier === project.id ? late.promise : { text: 'Partial report', fingerprint: 'reviewed' },
    save_support_report: () => false,
  });
  t.after(() => harness.dom.window.close());
  await harness.ready;
  for (const selected of projects) {
    harness.element('sidebar-project-list').querySelector('[data-project-id="' + selected.id + '"]').click();
    await flush();
    harness.element('project-settings-button').click();
    await flush();
    harness.element('read-diagnostics').click();
    await flush();
    if (selected === project) harness.element('close-project-settings').click();
  }
  late.resolve({ text: 'first project', fingerprint: 'old' });
  await flush();
  assert.equal(harness.element('diagnostics-preview').textContent, 'Partial report');
  harness.element('save-diagnostics').click();
  await flush();
  assert.deepEqual({ ...harness.calls.find(call => call.command === 'save_support_report').args },
    { identifier: sibling.id, environmentId: sibling.environmentId, fingerprint: 'reviewed' });
  assert.match(harness.element('diagnostics-status').textContent, /cancelled/);
});
