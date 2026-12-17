import { invoke } from '@tauri-apps/api/core';
import { RequestState } from '../ui/request-state';
import { dialogOpen } from '../ui/dialogs';
import { sameProjectView, type ProjectContext } from './projects';

interface Preview { text: string; fingerprint: string }

export function initializeDiagnostics(current: () => ProjectContext | null): () => void {
  const dialog = document.getElementById('project-settings-dialog')!;
  const read = document.querySelector<HTMLButtonElement>('#read-diagnostics')!;
  const save = document.querySelector<HTMLButtonElement>('#save-diagnostics')!;
  const status = document.getElementById('diagnostics-status')!;
  const preview = document.getElementById('diagnostics-preview')!;
  const requests = new RequestState();

  function clear(): void {
    requests.invalidate();
    save.onclick = null;
    save.disabled = true;
    read.disabled = false;
    status.textContent = '';
    preview.textContent = '';
    preview.hidden = true;
  }

  read.addEventListener('click', async () => {
    const context = current();
    if (!context || !dialogOpen(dialog) || requests.pending()) return;
    clear();
    const revision = requests.begin();
    const active = () => requests.accepts(revision) && sameProjectView(current(), context) && dialogOpen(dialog);
    const target = { identifier: context.id, environmentId: context.environmentId };
    read.disabled = true;
    status.textContent = 'Reading project diagnostics…';
    try {
      const result = await invoke<Preview>('project_diagnostics', target);
      if (!active()) return;
      preview.textContent = result.text;
      preview.hidden = false;
      status.textContent = 'Review this text before saving.';
      save.disabled = false;
      save.onclick = async () => {
        if (!active()) return;
        read.disabled = save.disabled = true;
        try {
          const saved = await invoke<boolean>('save_support_report', { ...target, fingerprint: result.fingerprint });
          if (active()) status.textContent = saved ? 'Support report saved.' : 'Save cancelled.';
        } catch {
          if (active()) status.textContent = 'Could not save the report. Review the last boot again.';
        } finally {
          if (active()) read.disabled = save.disabled = false;
        }
      };
    } catch {
      if (active()) status.textContent = 'Could not verify project diagnostics. Check the environment and retry.';
    } finally {
      requests.finish(revision);
      if (active()) read.disabled = false;
    }
  });
  return clear;
}
