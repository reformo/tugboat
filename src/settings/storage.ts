import { invoke } from '@tauri-apps/api/core';
import { agentName, type AgentKind } from '../projects/projects';

interface Amount { status: 'complete' | 'partial' | 'unknown'; bytes: number | null }
interface ProjectStorage {
  projectId: string;
  environmentId: string;
  name: string;
  home: Amount;
  breakdown: [string, Amount][];
  writableLayer: Amount;
}
interface Guest {
  sandbox: string;
  reference: string | null;
  projectName: string | null;
  status: 'running' | 'stopped' | 'unknown';
  writableBytes: number | null;
  blocked: string | null;
}
interface Inventory {
  runtime: string;
  volume: string | null;
  hostFree: Amount;
  scannedAt: string;
  store: 'missing' | 'detached' | 'attached' | 'unsupported' | 'unknown';
  storeNote: string | null;
  storeAllocation: Amount;
  storeInternal: Amount;
  homes: Amount;
  packageCache: Amount;
  guests: Guest[];
  guestNote: string | null;
  projects: ProjectStorage[];
}
interface Measurement { allocatedBytes: number; internalBytes: number | null; hostFreeBytes: number | null }
interface Item { name: string; version?: string; reason: string; allocatedBytes: number }
type Action = { kind: 'compact-store' } | { kind: 'remove-guest'; sandbox: string; reference: string | null } | {
  kind: 'remove-installations'; projectId: string; environmentId: string; agent: AgentKind;
};
type Preview = { kind: 'compact-store'; token: string; before: Measurement } | { kind: 'remove-guest'; token: string; guest: Guest } | {
  kind: 'remove-installations'; token: string | null; projectName: string; agent: AgentKind;
  review: { candidates: Item[]; protected: Item[] };
};
type Outcome = { kind: 'compact-store'; before: Measurement; after: Measurement } | { kind: 'remove-guest'; sandbox: string } | {
  kind: 'remove-installations'; result: { removed: Item[]; skipped: Item[] };
};
type State =
  | { phase: 'idle' }
  | { phase: 'scanning'; request: string }
  | { phase: 'preparing'; request: string; source: HTMLButtonElement }
  | { phase: 'reviewing'; request: string; source: HTMLButtonElement; preview: Preview }
  | { phase: 'applying' };

const sizes = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 });
const date = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' });
const categories: Record<string, string> = {
  codex: 'Codex installations', claude: 'Claude Code installations', goBuild: 'Go build cache',
  npm: 'npm download cache', playwright: 'Playwright downloads',
};
const storeHints: Record<Inventory['store'], string> = {
  missing: 'No Hull backing image exists for this runtime.',
  unsupported: 'This Hull store has no supported backing image.',
  detached: 'The Hull image is detached. Internal usage is unknown.',
  attached: 'Stop the guests that use this store before compaction.',
  unknown: 'Tugboat could not verify the Hull store.',
};

function element<T extends HTMLElement = HTMLElement>(name: string): T {
  return document.getElementById(name) as T;
}

function bytes(value: number | null): string {
  if (value === null) return 'Unknown';
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
  const index = value < 1024 ? 0 : Math.min(units.length - 1, Math.floor(Math.log2(value) / 10));
  return sizes.format(value / (1024 ** index)) + ' ' + units[index];
}

function amount(value: Amount): string {
  if (value.status === 'partial') return value.bytes === null ? 'Partial' : bytes(value.bytes) + ' measured (partial)';
  return bytes(value.bytes);
}

function dataRows(list: HTMLElement, rows: [string, string][]): void {
  list.replaceChildren();
  for (const [label, value] of rows) {
    const title = document.createElement('dt');
    const content = document.createElement('dd');
    title.textContent = label;
    content.textContent = value;
    list.append(title, content);
  }
}

function listItems(id: string, items: Item[]): void {
  const list = element(id);
  list.hidden = items.length === 0;
  list.replaceChildren(...items.map(item => {
    const row = document.createElement('li');
    const name = document.createElement('strong');
    name.textContent = item.version ? item.version + ' · ' + item.name : item.name;
    const allocation = item.allocatedBytes ? ' · ' + bytes(item.allocatedBytes) : '';
    row.append(name, document.createTextNode(' · ' + item.reason + allocation));
    return row;
  }));
}

function guestNote(inventory: Inventory): string {
  if (inventory.guestNote) return inventory.guestNote;
  if (inventory.store === 'detached') return 'The Hull image is detached. Start and stop a guest, then analyze again to see Hull instances.';
  if (inventory.store !== 'attached') return storeHints[inventory.store];
  if (!inventory.guests.length) return 'No Brig sessions or Hull instances.';
  return 'Each row shows one guest and its writable disk inside Hull.';
}

function renderGuests(inventory: Inventory, review: (action: Action, source: HTMLButtonElement) => void): void {
  const statuses = { running: 'Running', stopped: 'Stopped', unknown: 'Unknown' };
  element('storage-guest-note').textContent = guestNote(inventory);
  element('storage-guest-list').replaceChildren(...inventory.guests.map(guest => {
    const row = document.createElement('div');
    row.className = 'settings-row';
    const text = document.createElement('div');
    text.className = 'row-text';
    const name = document.createElement('strong');
    name.className = 'row-label';
    name.textContent = guest.projectName ?? (guest.reference ? 'Brig ' + guest.reference : guest.sandbox);
    text.append(name);
    const lines = guest.reference || guest.projectName ? ['Hull ' + guest.sandbox] : ['Hull instance'];
    if (guest.projectName && guest.reference) lines.unshift('Brig ' + guest.reference);
    if (guest.blocked) lines.push(guest.blocked);
    for (const line of lines) {
      const details = document.createElement('div');
      details.className = 'row-hint';
      details.textContent = line;
      text.append(details);
    }
    const usage = document.createElement('div');
    usage.className = 'storage-guest-usage';
    usage.append(statuses[guest.status]);
    const size = document.createElement('div');
    size.className = 'row-hint';
    size.textContent = bytes(guest.writableBytes);
    usage.append(size);
    row.append(text, usage);
    if (inventory.store !== 'attached' || guest.blocked || guest.status !== 'stopped') return row;
    const remove = document.createElement('button');
    remove.type = 'button';
    remove.className = 'secondary-button';
    remove.textContent = 'Remove…';
    remove.setAttribute('aria-label', 'Remove guest ' + guest.sandbox);
    remove.addEventListener('click', () => review({
      kind: 'remove-guest', sandbox: guest.sandbox, reference: guest.reference,
    }, remove));
    row.append(remove);
    return row;
  }));
}

function renderInventory(inventory: Inventory, project: HTMLSelectElement): void {
  element('storage-summary').textContent = [
    inventory.runtime, inventory.volume ?? 'Unknown volume', date.format(new Date(inventory.scannedAt)),
  ].join(' · ');
  dataRows(element('storage-totals'), [
    ['Free on host volume', amount(inventory.hostFree)],
    ['Hull backing image allocation', amount(inventory.storeAllocation)],
    ['Used inside Hull', amount(inventory.storeInternal)],
    ['Registered guest homes', amount(inventory.homes)],
    ['Host agent package cache', amount(inventory.packageCache)],
  ]);
  element('storage-compact-hint').textContent = inventory.storeNote ?? storeHints[inventory.store];
  const selected = project.value;
  project.replaceChildren(...inventory.projects.map(entry => {
    const option = document.createElement('option');
    option.value = entry.projectId;
    option.textContent = entry.name;
    return option;
  }));
  if (inventory.projects.some(entry => entry.projectId === selected)) project.value = selected;
  const list = element('storage-project-list');
  list.replaceChildren(...inventory.projects.map(entry => {
    const details = document.createElement('details');
    const summary = document.createElement('summary');
    const rows = document.createElement('dl');
    summary.textContent = entry.name + ' · ' + amount(entry.home);
    rows.className = 'storage-values';
    dataRows(rows, [
      ['Hull writable layer', amount(entry.writableLayer)],
      ...entry.breakdown.map(([key, value]): [string, string] => [categories[key] ?? key, amount(value)]),
    ]);
    details.append(summary, rows);
    return details;
  }));
  if (inventory.projects.length === 0) list.textContent = 'No registered projects.';
}

function renderPreview(preview: Preview): void {
  const compact = preview.kind === 'compact-store';
  const apply = element<HTMLButtonElement>('storage-apply');
  apply.hidden = !preview.token;
  apply.classList.toggle('destructive-button', preview.kind === 'remove-guest');
  const protectedItems = element<HTMLDetailsElement>('storage-protected');
  protectedItems.open = false;
  protectedItems.hidden = preview.kind !== 'remove-installations' || preview.review.protected.length === 0;
  element('storage-review-measurement').hidden = preview.kind === 'remove-installations';
  if (preview.kind === 'remove-guest') {
    const guest = preview.guest;
    element('storage-review-heading').textContent = 'Remove guest “' + (guest.projectName ?? guest.reference ?? guest.sandbox) + '”?';
    element('storage-review-scope').textContent = 'This permanently deletes the Hull instance and all changes on its writable disk. '
      + (guest.reference ? 'Brig also removes the session and its published ports. The persistent guest home stays on disk. ' : '')
      + 'Project files on the Mac stay in place.';
    const rows: [string, string][] = [['Hull instance', guest.sandbox], ['Writable disk', bytes(guest.writableBytes)]];
    if (guest.reference) rows.unshift(['Brig session', guest.reference]);
    dataRows(element('storage-review-measurement'), rows);
    listItems('storage-candidates', []);
    apply.textContent = 'Remove guest';
    return;
  }
  element('storage-review-heading').textContent = compact ? 'Review Hull compaction' : 'Review obsolete installations';
  element('storage-review-scope').textContent = compact
    ? 'Compact the entire Hull backing image for this runtime. Every guest must be stopped. Images and guest files stay available. Hull may leave the image detached until the next use.'
    : preview.projectName + ' · ' + agentName(preview.agent) + '. Remove only the listed older installations. Keep the active and previous verified installations.';
  if (compact) {
    const { allocatedBytes, internalBytes, hostFreeBytes } = preview.before;
    const rows: [string, string][] = [
      ['Current backing allocation', bytes(allocatedBytes)],
      ['Used inside Hull', bytes(internalBytes)],
      ['Free on host volume', bytes(hostFreeBytes)],
    ];
    if (internalBytes !== null) {
      rows.push(['Allocation difference (estimate)', bytes(Math.max(0, allocatedBytes - internalBytes))]);
      element('storage-review-scope').textContent += ' The amount released depends on the disk layout.';
    }
    dataRows(element('storage-review-measurement'), rows);
    listItems('storage-candidates', []);
  } else {
    listItems('storage-candidates', preview.review.candidates);
    listItems('storage-protected-items', preview.review.protected);
    if (!preview.token) element('storage-review-scope').textContent += ' No verified obsolete installations are available.';
  }
  apply.textContent = compact ? 'Compact Hull store' : 'Remove installations';
}

function renderOutcome(outcome: Outcome): void {
  element('storage-result').hidden = false;
  const status = element('storage-result-message');
  if (outcome.kind === 'remove-guest') {
    status.textContent = 'Removed ' + outcome.sandbox + '. To return unused space to the Mac, stop all guests and select Review compaction…';
    listItems('storage-result-items', []);
    return;
  }
  if (outcome.kind === 'compact-store') {
    const delta = outcome.before.allocatedBytes - outcome.after.allocatedBytes;
    const change = delta === 0 ? 'No change in backing allocation.' :
      delta > 0 ? 'Released ' + bytes(delta) + ' from the backing image.' : 'Backing allocation grew by ' + bytes(-delta) + '.';
    status.textContent = change + ' Allocation went from ' + bytes(outcome.before.allocatedBytes) + ' to ' + bytes(outcome.after.allocatedBytes) + '.';
    listItems('storage-result-items', []);
    return;
  }
  const { removed, skipped } = outcome.result;
  const total = removed.reduce((sum, item) => sum + item.allocatedBytes, 0);
  const noun = removed.length === 1 ? ' installation' : ' installations';
  status.textContent = 'Removed ' + removed.length + noun + ' using ' + bytes(total) + ' before removal.'
    + (skipped.length ? ' ' + skipped.length + ' need another review.' : '');
  listItems('storage-result-items', [...removed.map(item => ({ ...item, reason: 'Removed' })), ...skipped]);
}

export function initializeStorage(): { setVisible(value: boolean): void } {
  const settings = element('settings-view');
  const status = element('storage-status');
  const analyze = element<HTMLButtonElement>('storage-analyze');
  const compact = element<HTMLButtonElement>('storage-review-compact');
  const cleanup = element<HTMLButtonElement>('storage-review-installations');
  const apply = element<HTMLButtonElement>('storage-apply');
  const cancel = element<HTMLButtonElement>('storage-cancel-review');
  const cancelScan = element<HTMLButtonElement>('storage-cancel-scan');
  const project = element<HTMLSelectElement>('storage-project');
  const agent = element<HTMLSelectElement>('storage-agent');
  let state: State = { phase: 'idle' };
  let inventory: Inventory | null = null;
  let visible = false;
  let refresh = false;

  function current(request: State): boolean { return state === request; }

  function transition(next: State): void {
    if (state.phase === 'preparing' && state.source.closest('#storage-guest-list')) state.source.textContent = 'Remove…';
    state = next;
    const busy = next.phase !== 'idle';
    analyze.disabled = busy;
    cancelScan.hidden = next.phase !== 'scanning';
    element('storage-inventory').hidden = !inventory;
    element('storage-guests').hidden = !inventory;
    for (const button of element('storage-guest-list').querySelectorAll('button')) button.disabled = busy;
    element('storage-actions').hidden = !inventory;
    element('storage-projects').hidden = !inventory;
    project.disabled = !inventory?.projects.length || next.phase === 'applying';
    agent.disabled = project.disabled;
    cleanup.disabled = busy || !inventory?.projects.length;
    compact.disabled = busy || !inventory || !['attached', 'detached'].includes(inventory.store);
    element('storage-review').hidden = next.phase !== 'reviewing' && next.phase !== 'applying';
    apply.disabled = next.phase !== 'reviewing';
    cancel.hidden = next.phase === 'applying';
  }

  function cancelPending(restoreFocus: boolean): boolean {
    const pending = state;
    if (pending.phase === 'idle' || pending.phase === 'applying') return false;
    const canceled = { phase: 'idle' } as const;
    transition(canceled);
    const command = pending.phase === 'scanning' ? 'cancel_storage_scan' : 'cancel_storage_preview';
    void invoke(command, { request: pending.request }).catch(() => {
      if (current(canceled) && visible) status.textContent = 'The canceled request may still finish in the background.';
    });
    status.textContent = pending.phase === 'scanning' ? 'Scan canceled.' : 'Review canceled.';
    if (restoreFocus) (pending.phase === 'scanning' ? analyze : pending.source).focus();
    return true;
  }

  async function scan(): Promise<void> {
    if (state.phase !== 'idle') return;
    const pending = { phase: 'scanning', request: crypto.randomUUID() } as const;
    transition(pending);
    status.textContent = 'Measuring storage…';
    try {
      const result = await invoke<Inventory>('storage_scan', { request: pending.request });
      if (!current(pending)) return;
      inventory = result;
      renderInventory(result, project);
      renderGuests(result, preview);
      const partial = result.homes.status === 'partial' || result.packageCache.status === 'partial';
      status.textContent = partial ? 'Scan finished with partial measurements.' : 'Scan finished.';
    } catch (error) {
      if (current(pending)) status.textContent = String(error);
    } finally {
      if (current(pending)) {
        const returnFocus = document.activeElement === cancelScan;
        transition({ phase: 'idle' });
        if (returnFocus && visible) analyze.focus();
      }
    }
  }

  async function preview(action: Action, source: HTMLButtonElement): Promise<void> {
    if (state.phase !== 'idle') return;
    const pending = { phase: 'preparing', request: crypto.randomUUID(), source } as const;
    transition(pending);
    if (action.kind === 'remove-guest') source.textContent = 'Checking…';
    status.textContent = 'Checking the reviewed target…';
    element('storage-result').hidden = true;
    try {
      const result = await invoke<Preview>('storage_preview', { request: pending.request, action });
      if (!current(pending)) return;
      if (result.kind !== action.kind) throw new Error('The storage review did not match the selected action.');
      if (result.kind === 'remove-guest' && (action.kind !== 'remove-guest' || result.guest.sandbox !== action.sandbox
        || result.guest.reference !== action.reference || result.guest.status !== 'stopped' || result.guest.blocked)) {
        throw new Error('The guest changed. Analyze storage again.');
      }
      renderPreview(result);
      transition({ ...pending, phase: 'reviewing', preview: result });
      status.textContent = '';
      cancel.focus();
    } catch (error) {
      if (!current(pending)) return;
      transition({ phase: 'idle' });
      status.textContent = String(error);
      if (visible) (action.kind === 'remove-guest' ? status : source).focus();
    }
  }

  async function applyReview(): Promise<void> {
    if (state.phase !== 'reviewing' || !state.preview.token) return;
    const { preview, source } = state;
    transition({ phase: 'applying' });
    status.textContent = preview.kind === 'compact-store' ? 'Compacting the Hull store…' :
      preview.kind === 'remove-guest' ? 'Removing ' + preview.guest.sandbox + '…' : 'Removing verified obsolete installations…';
    status.focus();
    try {
      const outcome = await invoke<Outcome>('storage_apply', { token: preview.token });
      if (outcome.kind !== preview.kind) throw new Error('The maintenance result did not match the reviewed action.');
      if (outcome.kind === 'remove-guest' && (preview.kind !== 'remove-guest' || outcome.sandbox !== preview.guest.sandbox)) {
        throw new Error('The guest removal result did not match the review. Analyze storage again.');
      }
      if (preview.kind === 'remove-guest') inventory = null;
      renderOutcome(outcome);
      status.textContent = '';
      refresh = true;
    } catch (error) {
      status.textContent = String(error);
    } finally {
      transition({ phase: 'idle' });
      if (visible) {
        if (refresh) element('storage-result-heading').focus();
        else (preview.kind === 'remove-guest' ? status : source).focus();
        refreshAfterApply();
      }
    }
  }

  function refreshAfterApply(): void {
    if (!refresh) return;
    refresh = false;
    void scan();
  }

  function setVisible(value: boolean): void {
    visible = value;
    if (!visible) cancelPending(false);
    if (visible) refreshAfterApply();
  }

  analyze.addEventListener('click', () => { void scan(); });
  cancelScan.addEventListener('click', () => { cancelPending(true); });
  compact.addEventListener('click', () => { void preview({ kind: 'compact-store' }, compact); });
  cleanup.addEventListener('click', () => {
    const selected = inventory?.projects.find(entry => entry.projectId === project.value);
    if (!selected) return;
    void preview({ kind: 'remove-installations', projectId: selected.projectId,
      environmentId: selected.environmentId, agent: agent.value as AgentKind }, cleanup);
  });
  for (const field of [project, agent]) field.addEventListener('change', () => { cancelPending(false); });
  cancel.addEventListener('click', () => { cancelPending(true); });
  apply.addEventListener('click', () => { void applyReview(); });
  settings.addEventListener('close', () => { setVisible(false); });
  settings.addEventListener('cancel', event => {
    if (visible && cancelPending(true)) event.preventDefault();
  });
  return { setVisible };
}
