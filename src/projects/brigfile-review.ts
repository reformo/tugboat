import { invoke } from '@tauri-apps/api/core';
import { RequestState } from '../ui/request-state';
import { sameProjectView, type ProjectContext } from './projects';
import { dialogOpen } from '../ui/dialogs';

interface Review { targets: string[]; selected: string; text: string; refused: boolean }

export function initializeBrigfileReview(current: () => ProjectContext | null): () => void {
  const requests = new RequestState();
  const dialog = document.getElementById('project-settings-dialog')!;
  const read = document.querySelector<HTMLButtonElement>('#review-brigfile')!;
  const select = document.querySelector<HTMLSelectElement>('#brigfile-target')!;
  const status = document.getElementById('brigfile-status')!;
  const plan = document.getElementById('brigfile-plan')!;

  function reset(): void {
    requests.invalidate();
    select.replaceChildren();
    select.hidden = true;
    read.disabled = false;
    plan.textContent = status.textContent = '';
    plan.hidden = true;
  }

  async function review(target: string | null): Promise<void> {
    const context = current();
    if (!context || !dialogOpen(dialog)) return;
    const revision = requests.begin();
    const active = () => requests.accepts(revision) && sameProjectView(current(), context) && dialogOpen(dialog);
    read.disabled = select.disabled = true;
    plan.hidden = true;
    plan.textContent = '';
    status.textContent = 'Reading the repository target…';
    try {
      const result = await invoke<Review>('review_brigfile', { identifier: context.id, environmentId: context.environmentId, target });
      if (!active()) return;
      select.replaceChildren(...result.targets.map(name => {
        const option = document.createElement('option');
        option.value = option.textContent = name;
        return option;
      }));
      select.value = result.selected;
      select.hidden = result.targets.length < 2;
      plan.textContent = result.text;
      plan.hidden = false;
      status.textContent = result.refused ? 'Brig refused this target.' : 'Repository target · Read-only preview';
    } catch (error) {
      if (active()) status.textContent = String(error);
    } finally {
      if (active()) {
        requests.finish(revision);
        read.disabled = select.disabled = false;
      }
    }
  }
  read.addEventListener('click', () => void review(null));
  select.addEventListener('change', () => void review(select.value));
  return reset;
}
