// The version watch: on load, every few minutes and when the tab comes back, ask the kernel which
// version runs (GET /api/version, its last check of origin/main; no fetch here) and say what changed
// in the bottom notice:
// - "zenbot updated to <sha>" once, after a restart onto a new version (What's new opens Settings ›
//   Updates);
// - "Update available: N new changes" once per running version and latest commit, so it comes back
//   after every restart while main is still ahead (Update starts it, like Settings' Update now).
// What it has said is kept in localStorage (zen.version.seen, zen.version.told).
import { zen } from './api.ts';
import { notice, settings } from './app.svelte.ts';

const SEEN = 'zen.version.seen', TOLD = 'zen.version.told', EVERY = 5 * 60_000;

export async function checkVersion(store: Storage = localStorage): Promise<void> {
  let v: Awaited<ReturnType<typeof zen.version>>;
  try { v = await zen.version(); } catch { return; }
  if (!v?.running) return;
  const seen = store.getItem(SEEN);
  store.setItem(SEEN, v.running);
  if (seen && seen !== v.running) {
    notice(`zenbot updated to ${v.running}`, 12000, () => settings('updates'), "What's new");
    return;
  }
  const told = `${v.running}>${v.latest}`;
  if (v.available && v.latest && store.getItem(TOLD) !== told) {
    store.setItem(TOLD, told);
    const n = v.behind ?? 0;
    notice(`zenbot update available: ${n} new change${n === 1 ? '' : 's'}`, 15000, () => {
      zen.upgrade().then(
        () => notice('Updating: zenbot restarts once no session is working', 8000),
        (e) => notice(`couldn't start the update: ${(e as Error).message}`),
      );
    }, 'Update');
  }
}

/** Checks now, every few minutes, and when the tab is shown again. */
export function watchVersion(): () => void {
  void checkVersion();
  const t = setInterval(() => void checkVersion(), EVERY);
  const shown = () => { if (!document.hidden) void checkVersion(); };
  document.addEventListener('visibilitychange', shown);
  return () => { clearInterval(t); document.removeEventListener('visibilitychange', shown); };
}
