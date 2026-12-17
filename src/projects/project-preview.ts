import { invoke } from '@tauri-apps/api/core';
import { sameProjectView, type Project, type ProjectContext } from './projects';
import { RequestState } from '../ui/request-state';

type Mapping = NonNullable<Project['preview']>[number]['mapping'];
type Action = 'read' | 'publish' | 'close' | 'open';
type Preview = { status: keyof typeof messages; mapping: Mapping };
type View = { projectId: string; previews: Preview[] };

const messages = {
  publishing: 'Brig has not confirmed publication. Retry or close the preview.',
  'guest-stopped': 'Start the project environment to open this preview.',
  'mapping-unavailable': 'The approved port is unavailable. Check the environment or publish it again.',
  'waiting-for-server': 'The guest web server has not responded.',
  ready: 'The guest web server is ready.',
  closing: 'Brig has not confirmed closure. Retry closing the preview.',
};

function validPort(value: number): boolean {
  return Number.isInteger(value) && value >= 1 && value <= 65535;
}

function sameMapping(left: Mapping, right: Mapping): boolean {
  return left.hostPort === right.hostPort && left.guestPort === right.guestPort;
}

export function initializeProjectPreview(current: () => ProjectContext | null): () => void {
  const section = document.querySelector<HTMLDetailsElement>('#project-preview-section')!;
  const form = document.querySelector<HTMLFormElement>('#publish-project-preview')!;
  const host = document.querySelector<HTMLInputElement>('#preview-host-port')!;
  const guest = document.querySelector<HTMLInputElement>('#preview-guest-port')!;
  const check = document.querySelector<HTMLButtonElement>('#check-preview-port')!;
  const status = document.getElementById('project-preview-status')!;
  const list = document.getElementById('preview-mappings')!;
  const requests = new RequestState();

  function setPending(pending: boolean): void {
    for (const control of section.querySelectorAll<HTMLInputElement | HTMLButtonElement>('input,button')) {
      control.disabled = pending;
    }
  }

  function row({ mapping, status }: Preview): HTMLElement {
    const content = document.createElement('div');
    const label = document.createElement('p');
    label.className = 'support-text';
    label.textContent = '127.0.0.1:' + mapping.hostPort + ' → Guest ' + mapping.guestPort + ' · ' + messages[status];
    const actions = document.createElement('div');
    actions.className = 'action-row';
    function button(action: Action, title: string): void {
      const button = document.createElement('button');
      button.type = 'button';
      button.className = 'secondary-button';
      button.textContent = title;
      button.setAttribute('aria-label', title + ' on Mac port ' + mapping.hostPort);
      button.dataset.action = action;
      button.addEventListener('click', () => void request(action, mapping));
      actions.append(button);
    }
    if (status === 'publishing' || status === 'mapping-unavailable') button('publish', 'Retry publication');
    if (status === 'ready' || status === 'waiting-for-server') button('open', 'Open in browser');
    button('close', 'Close preview');
    content.append(label, actions);
    return content;
  }

  async function request(action: Action, mapping: Mapping | null = null): Promise<void> {
    const context = current();
    if (!context || requests.pending() || !section.open) return;
    if (mapping && (!validPort(mapping.hostPort) || !validPort(mapping.guestPort))) {
      status.textContent = 'Use a Mac port and guest port from 1 to 65535.';
      return;
    }
    const revision = requests.begin();
    const active = () => requests.accepts(revision) && section.open && sameProjectView(current(), context);
    const target = { identifier: context.id, environmentId: context.environmentId };
    setPending(true);
    status.textContent = 'Checking local previews…';
    try {
      const result = await invoke<View>('project_preview', { ...target, action: action === 'open' ? 'read' : action, mapping });
      if (!active()) return;
      if (result.projectId !== context.id || !Array.isArray(result.previews) || result.previews.some(item =>
        !Object.hasOwn(messages, item.status) || !validPort(item.mapping.hostPort) || !validPort(item.mapping.guestPort))) {
        throw new Error('The preview result does not match the selected project.');
      }
      list.replaceChildren(...result.previews.map(row));
      status.textContent = result.previews.length ? '' : 'No local preview is published.';
      if (action === 'publish') form.reset();
      if (action !== 'open' || !mapping) return;
      const selected = result.previews.find(item => sameMapping(item.mapping, mapping));
      if (!selected) {
        status.textContent = 'The approved preview has changed. Check the port and select Open in browser again.';
        return;
      }
      if (selected.status === 'ready') await invoke('open_project_preview', { ...target, mapping });
    } catch (error) {
      if (active()) status.textContent = String(error);
    } finally {
      if (requests.accepts(revision)) {
        requests.finish(revision);
        setPending(false);
      }
    }
  }

  section.addEventListener('toggle', () => {
    if (section.open) { void request('read'); return; }
    requests.invalidate();
    setPending(false);
  });
  form.addEventListener('submit', event => {
    event.preventDefault();
    void request('publish', { hostPort: host.valueAsNumber, guestPort: guest.valueAsNumber });
  });
  check.addEventListener('click', () => void request('read'));
  return () => {
    requests.invalidate();
    section.open = false;
    form.reset();
    list.replaceChildren();
    status.textContent = '';
    setPending(false);
  };
}
