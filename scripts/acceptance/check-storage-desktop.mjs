import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { randomUUID } from 'node:crypto';
import { createServer } from 'vite';

const checkout = fileURLToPath(new URL('../../', import.meta.url));
const root = process.argv[2];
assert.ok(root?.startsWith('/private/tmp/tbs-ui.'));
assert.equal(fs.realpathSync(root), root);
assert.equal(path.dirname(root), '/private/tmp');
assert.equal(fs.statSync(root).mode & 0o777, 0o700);
const fixture = JSON.parse(fs.readFileSync(path.join(root, 'fixture.json')));
assert.equal(fixture.records, path.join(root, 'home/Library/Application Support/Tugboat Dev'));
assert.equal(fixture.runtimeHome, path.join(root, 'home/.tugboat-dev'));
const executable = path.join(root, 'Tugboat Storage Proof.app/Contents/MacOS/tugboat');
assert.equal(fixture.executable, executable);
assert.equal(fs.realpathSync(executable), executable);

const route = '/storage-acceptance-' + randomUUID();
const completion = Promise.withResolvers();
const report = [];
const reopened = process.argv[3] === '--reopened';
let phase = reopened ? 'reopened' : 'first';

// This function runs in the isolated test app's real webview. The Vite
// middleware below serves it only for this acceptance run.
async function exercise(records, beforeAllocatedBytes, route) {
  const bridge = window.__TAURI_INTERNALS__;
  if (!bridge) return;
  const element = id => document.getElementById(id);
  const ensure = (condition, detail) => { if (!condition) throw new Error(detail); };
  async function until(predicate, detail) {
    const deadline = performance.now() + 40_000;
    while (performance.now() < deadline) {
      if (predicate()) return;
      await new Promise(resolve => setTimeout(resolve, 75));
    }
    throw new Error(detail + ' Current status: ' + element('storage-status')?.textContent);
  }
  function click(id) {
    const target = element(id);
    ensure(target && !target.disabled && !target.closest('[hidden]'), id + ' is unavailable');
    target.click();
  }
  function key(name) {
    document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: name, bubbles: true, cancelable: true }));
  }
  const text = id => element(id).textContent;
  const note = (detail, next = '') => fetch(route + '/note', {
    method: 'POST', body: JSON.stringify({ detail, next }),
  });
  try {
    const location = await bridge.invoke('storage_location');
    ensure(location.directory === records, 'Records belong to a different dataset');
    const phase = await (await fetch(route + '/phase')).text();
    await until(() => text('records-folder') === records, 'The fixture records did not finish loading');
    await until(() => {
      if (!element('settings-view').hidden) return true;
      if (!element('settings-navigation').hidden) click('settings-navigation');
      return !element('settings-view').hidden;
    }, 'Settings did not load');
    click('settings-tab-storage');
    click('storage-analyze');
    await until(() => text('storage-status').includes('Scan finished'), 'Initial scan failed');
    ensure(text('storage-summary').startsWith('Tugboat Dev'), 'Unexpected runtime identity');
    ensure(element('storage-project').options.length === 2, 'Expected two project homes');
    ensure(element('storage-project').options[1].text.length > 100, 'Expected a long project name');
    const layout = [];
    const panel = element('settings-view');
    const viewport = panel.getBoundingClientRect().width;
    for (const appearance of ['light', 'dark']) {
      panel.style.colorScheme = appearance;
      panel.style.width = '440px';
      const panes = panel.querySelector('.settings-dialog-panes');
      layout.push({ appearance, width: panes.clientWidth, scrollWidth: panes.scrollWidth });
      ensure(panes.scrollWidth <= panes.clientWidth + 1, 'Storage panel overflows horizontally');
    }
    panel.style.width = '';
    panel.style.colorScheme = '';
    ensure(panel.getBoundingClientRect().width === viewport, 'Could not restore the normal dialog width');
    await note({ phase, layout, summary: text('storage-summary') });
    if (phase === 'restarted') {
      const scanned = await bridge.invoke('storage_scan', { request: crypto.randomUUID() });
      ensure(scanned.storeAllocation.bytes < beforeAllocatedBytes, 'The restarted scan did not show the compacted image');
      await note('The normal app restart reloaded the same records and measured the compacted image.', 'done');
      return;
    }
    if (phase === 'reopened') {
      for (const agent of ['codex', 'claude-code']) {
        element('storage-agent').value = agent;
        element('storage-agent').dispatchEvent(new Event('change'));
        click('storage-review-installations');
        await until(() => !element('storage-review').hidden, 'Review after restart failed');
        ensure(element('storage-apply').hidden, 'A completed cleanup was offered again');
        key('Escape');
      }
      await note('A fresh app launch verified the same records and found no obsolete installations to remove.', 'done');
      return;
    }
    ensure(phase === 'first', 'Unexpected application phase');
    click('storage-review-compact');
    await until(() => text('storage-status').includes('active or its activity is unknown'), 'Busy refusal missing');
    await note(text('storage-status'));
    const stop = await fetch(route + '/stop-foreign', { method: 'POST' });
    ensure(stop.ok, 'Could not stop the synthetic foreign record');
    click('storage-review-compact');
    await until(() => !element('storage-review').hidden, 'Compaction review missing');
    ensure(document.activeElement.id === 'storage-cancel-review', 'Review did not focus Cancel');
    key('Tab');
    ensure(document.activeElement.id === 'storage-apply', 'Tab did not reach the confirm button');
    key('Escape');
    ensure(document.activeElement.id === 'storage-review-compact' && element('storage-review').hidden, 'Cancel did not return focus');
    await note('Keyboard review canceled before any change');
    click('storage-review-compact');
    await until(() => !element('storage-review').hidden, 'Compaction retry review missing');
    click('storage-apply');
    await until(() => text('storage-result-message').includes('Released') &&
      text('storage-status').includes('Scan finished'), 'Compaction or the follow-up scan failed');
    await note(text('storage-result-message'));
    for (const agent of ['codex', 'claude-code']) {
      element('storage-agent').value = agent;
      element('storage-agent').dispatchEvent(new Event('change'));
      click('storage-review-installations');
      await until(() => !element('storage-review').hidden, 'Installation review missing for ' + agent);
      ensure(element('storage-candidates').children.length === 1, 'Expected exactly one reviewed installation');
      ensure(element('storage-protected-items').children.length === 2, 'Expected the two retained installations');
      const previous = text('storage-result-message');
      click('storage-apply');
      await until(() => text('storage-result-message').includes('Removed 1 installation') &&
        text('storage-status').includes('Scan finished') && element('storage-review').hidden,
      'Cleanup did not complete for ' + agent + ', previous result: ' + previous);
      await note(agent + ': ' + text('storage-result-message'));
    }
    await note('Requesting the normal app restart.', 'restarted');
    await bridge.invoke('restart_for_storage_change');
  } catch (error) {
    await note(String(error), 'failed');
  }
}

const python = '/usr/bin/python3';
const harness = path.join(checkout, 'scripts/acceptance/storage-desktop.py');
const command = action => new Promise((resolve, reject) => {
  const child = spawn(python, [harness, action, root], { stdio: 'inherit', cwd: checkout });
  child.once('error', reject);
  child.once('exit', (code, signal) => code === 0 ? resolve() : reject(new Error(action + ' exited ' + code + ' ' + (signal ?? ''))));
});

const server = await createServer({
  root: checkout, server: { host: '127.0.0.1', port: 1420, strictPort: true },
  plugins: [{
    name: 'isolated-storage-acceptance',
    transformIndexHtml: {
      order: 'post',
      handler: () => [{ tag: 'script', attrs: { type: 'module', src: route + '/test.js' }, injectTo: 'body' }],
    },
    configureServer(vite) {
      vite.middlewares.use(async (request, response, next) => {
        if (!request.url?.startsWith(route + '/')) return next();
        try {
          if (request.method === 'GET' && request.url === route + '/test.js') {
            response.setHeader('Content-Type', 'text/javascript');
            const args = [fixture.records, fixture.beforeAllocatedBytes, route].map(value => JSON.stringify(value));
            return response.end('(' + exercise.toString() + ')(' + args.join(', ') + ');');
          }
          if (request.method === 'GET' && request.url === route + '/phase') return response.end(phase);
          if (request.method === 'POST' && request.url === route + '/stop-foreign' && phase === 'first') {
            await command('stop-foreign-fixture');
            return response.end('stopped');
          }
          if (request.method === 'POST' && request.url === route + '/note') {
            let body = '';
            for await (const chunk of request) {
              body += chunk;
              if (body.length > 8192) throw new Error('Acceptance message too long');
            }
            const { detail, next } = JSON.parse(body);
            report.push(detail);
            const evidence = reopened ? 'webview-reopened-evidence.json' : 'webview-evidence.json';
            fs.writeFileSync(path.join(root, evidence), JSON.stringify(report, null, 2));
            console.log(JSON.stringify(detail));
            response.end('recorded');
            if (next === 'restarted') phase = next;
            if (next === 'failed') completion.reject(new Error(String(detail)));
            if (next === 'done') completion.resolve();
            return;
          }
          response.statusCode = 404;
          response.end();
        } catch (error) {
          response.statusCode = 500;
          response.end();
          completion.reject(error);
        }
      });
    },
  }],
});
let timer;
try {
  await server.listen();
  command('start').catch(error => completion.reject(error));
  timer = setTimeout(() => completion.reject(new Error('The isolated webview did not finish within 210 seconds.')), 210_000);
  await completion.promise;
  await command('verify');
} finally {
  clearTimeout(timer);
  try {
    await command('end');
    await command('detach');
  } finally {
    await server.close();
  }
}
