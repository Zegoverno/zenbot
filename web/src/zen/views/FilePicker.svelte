<script lang="ts">
  // The Browser's file picker: when a page opens a file input, this lists a folder of the machine zen
  // runs on (the Files view's `/api/fs/list`, so the same secrets stay hidden) over the page, and the
  // owner picks what the page receives. One file (`selectSingle`) or several with checkboxes
  // (`selectMultiple`, at most 20). It starts in the folder used last (localStorage), else
  // ~/Downloads, else ~; quick links ~, ~/Downloads and ~/inbox; the crumbs and ↑ walk up, a click on a folder
  // walks in. Attach (or Enter) hands the chosen paths to the parent, Cancel (or Esc) closes; "From this
  // device…" is the parent's: the owner's own file, uploaded to ~/inbox. The server checks every path again.
  import { onMount } from 'svelte';
  import { files, type Entry } from '../api.ts';
  import { app } from '../app.svelte.ts';
  import { crumbsOf, LAST_DIR, parentOf, sizeText } from '../file-picker.ts';

  let { mode, onattach, oncancel, ondevice }: {
    mode: 'selectSingle' | 'selectMultiple';
    onattach: (paths: string[]) => void;
    oncancel: () => void;
    ondevice: () => void;
  } = $props();

  const MAX = 20;
  const multiple = $derived(mode === 'selectMultiple');
  let home = $state(app.home);
  let dir = $state('');
  let entries = $state<Entry[]>([]);
  let error = $state('');
  let busy = $state(true);
  let chosen = $state<{ path: string; name: string }[]>([]);
  let card: HTMLElement | undefined = $state();
  let token = 0;

  const shown = $derived(entries.filter((e) => !e.hidden));
  const crumbs = $derived(crumbsOf(dir, home));
  const isOn = (p: string) => chosen.some((c) => c.path === p);

  /** Open `p`; false when it can't be listed (then the caller tries another). */
  async function open(p: string): Promise<boolean> {
    const mine = ++token;
    busy = true;
    try {
      const r = await files.list(p);
      if (mine !== token) return true;
      dir = r.path;
      entries = r.entries;
      error = '';
      try { localStorage.setItem(LAST_DIR, r.path); } catch { /* private mode */ }
      return true;
    } catch (e) {
      if (mine === token) error = `Couldn't open ${p}: ${(e as Error).message}`;
      return false;
    } finally {
      if (mine === token) busy = false;
    }
  }

  function toggle(e: Entry) {
    if (!multiple) return void (chosen = isOn(e.path) ? [] : [{ path: e.path, name: e.name }]);
    if (isOn(e.path)) chosen = chosen.filter((c) => c.path !== e.path);
    else if (chosen.length < MAX) chosen = [...chosen, { path: e.path, name: e.name }];
  }
  const attach = () => { if (chosen.length) onattach(chosen.map((c) => c.path)); };

  function keys(e: KeyboardEvent) {
    e.stopPropagation(); // the panel's own keys (r, l, b…) are not for this
    if (e.key === 'Escape') { e.preventDefault(); oncancel(); }
    else if (e.key === 'Enter' && !e.isComposing) {
      const t = e.target as HTMLElement;
      if (t.closest('[data-dir]')) return; // Enter on a folder opens it
      e.preventDefault();
      attach();
    }
  }

  onMount(() => {
    void (async () => {
      if (!home) home = (await files.home().catch(() => ({ home: '' }))).home;
      let last = '';
      try { last = localStorage.getItem(LAST_DIR) ?? ''; } catch { /* private mode */ }
      for (const p of [last, `${home}/Downloads`, home]) {
        if (p && (await open(p))) break;
      }
      card?.focus();
    })();
  });
</script>

{#snippet glyph(d: string)}<svg class="fi" viewBox="0 0 24 24" aria-hidden="true">{@html d}</svg>{/snippet}

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<div class="fp" role="dialog" aria-label="VM file picker" tabindex="-1" bind:this={card} onkeydown={keys}>
  <div class="fp-head">
    <b>{multiple ? 'This page wants files' : 'This page wants a file'}</b>
    <span class="dim">from this machine</span>
  </div>
  <div class="fp-bar">
    <button type="button" class="fp-ib" title="Up one folder" aria-label="Up one folder" disabled={dir === '/' || !dir} onclick={() => void open(parentOf(dir))}>{@render glyph('<path d="M12 19V5M6 11l6-6 6 6"/>')}</button>
    <nav class="fp-crumbs" aria-label="Folder">
      {#each crumbs as c, i}
        {#if i > 0}<span class="fp-sep">›</span>{/if}
        <button type="button" class="fp-cr" class:last={i === crumbs.length - 1} onclick={() => void open(c.path)} title={c.path}>{c.label}</button>
      {/each}
    </nav>
  </div>
  <div class="fp-quick" role="group" aria-label="Quick folders">
    <button type="button" onclick={() => void open(home)}>~ Home</button>
    <button type="button" onclick={() => void open(`${home}/Downloads`)}>Downloads</button>
    <button type="button" onclick={() => void open(`${home}/inbox`)}>Inbox</button>
  </div>
  <ul class="fp-list" aria-label="Files" aria-busy={busy}>
    {#if error}
      <li class="fp-note err" role="alert">{error}</li>
    {:else if !busy && !shown.length}
      <li class="fp-note dim">Nothing here.</li>
    {/if}
    {#each shown as e (e.path)}
      <li>
      {#if e.dir}
        <button type="button" class="fp-row" data-dir onclick={() => void open(e.path)} title={e.path}>
          <span class="fp-k dir">{@render glyph('<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>')}</span>
          <span class="fp-nm">{e.name}</span>
        </button>
      {:else if multiple}
        <label class="fp-row" class:on={isOn(e.path)} title={e.path}>
          <input type="checkbox" checked={isOn(e.path)} disabled={!isOn(e.path) && chosen.length >= MAX} onchange={() => toggle(e)} aria-label={e.name} />
          <span class="fp-nm">{e.name}</span>
          <span class="fp-sz dim">{sizeText(e.size)}</span>
        </label>
      {:else}
        <button type="button" class="fp-row" class:on={isOn(e.path)} aria-pressed={isOn(e.path)} onclick={() => toggle(e)} ondblclick={attach} title={e.path}>
          <span class="fp-k">{@render glyph('<path d="M6 3h9l4 4v14H6z"/>')}</span>
          <span class="fp-nm">{e.name}</span>
          <span class="fp-sz dim">{sizeText(e.size)}</span>
        </button>
      {/if}
      </li>
    {/each}
  </ul>
  <div class="fp-foot">
    <button type="button" class="fp-dev dim" onclick={ondevice} title="Pick a file on the device you are using; it is uploaded to ~/inbox">From this device…</button>
    <span class="fp-sel dim" aria-live="polite">{#if multiple && chosen.length}{chosen.length} selected{:else if chosen.length}{chosen[0].name}{/if}</span>
    <button type="button" class="fp-btn" onclick={oncancel}>Cancel</button>
    <button type="button" class="fp-btn primary" disabled={!chosen.length} onclick={attach}>Attach{multiple && chosen.length ? ` (${chosen.length})` : ''}</button>
  </div>
</div>

<style>
  .fp { position: absolute; z-index: 6; inset: 8px; margin: 0 auto; max-width: 560px; display: flex; flex-direction: column; min-height: 0; background: var(--paper); border: 1px solid var(--faint); border-radius: 12px; box-shadow: 0 10px 40px rgba(0, 0, 0, 0.22); outline: 0; font-size: 13.5px; }
  .fp-head { display: flex; align-items: baseline; gap: 8px; padding: 10px 14px 4px; flex: none; }
  .fp-bar { display: flex; align-items: center; gap: 4px; padding: 2px 8px; flex: none; }
  .fp-ib { width: 28px; height: 28px; border-radius: 8px; display: grid; place-items: center; color: var(--dim); flex: none; }
  .fp-ib:hover:not(:disabled) { background: var(--soft); color: var(--ink); }
  .fp-ib:disabled { opacity: 0.35; cursor: default; }
  .fi { width: 18px; height: 18px; fill: none; stroke: currentColor; stroke-width: 1.7; stroke-linecap: round; stroke-linejoin: round; }
  .fp-crumbs { flex: 1; min-width: 0; display: flex; align-items: center; gap: 1px; overflow-x: auto; scrollbar-width: none; white-space: nowrap; }
  .fp-cr { padding: 3px 6px; border-radius: 7px; color: var(--dim); }
  .fp-cr:hover { background: var(--soft); color: var(--ink); }
  .fp-cr.last { color: var(--ink); font-weight: 600; }
  .fp-sep { color: var(--faint); }
  .fp-quick { display: flex; gap: 6px; padding: 2px 12px 6px; flex: none; flex-wrap: wrap; }
  .fp-quick button { padding: 2px 10px; border-radius: 99px; border: 1px solid var(--faint); color: var(--dim); font-size: 12.5px; }
  .fp-quick button:hover { color: var(--ink); background: var(--soft); }
  .fp-list { list-style: none; margin: 0; flex: 1; min-height: 0; overflow-y: auto; padding: 2px 6px; border-top: 1px solid var(--faint); border-bottom: 1px solid var(--faint); }
  .fp-row { display: flex; align-items: center; gap: 10px; width: 100%; text-align: left; padding: 8px 10px; border-radius: 10px; cursor: pointer; box-sizing: border-box; }
  .fp-row:hover { background: var(--soft); }
  .fp-row.on { background: color-mix(in srgb, var(--accent) 14%, var(--paper)); }
  .fp-row input { flex: none; margin: 0; }
  .fp-k { color: var(--dim); display: grid; flex: none; }
  .fp-k.dir { color: var(--accent); }
  .fp-nm { flex: 1; min-width: 0; overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
  .fp-sz { flex: none; font-size: 12px; white-space: nowrap; }
  .fp-note { padding: 10px; }
  .fp-note.err { color: var(--err); }
  .fp-foot { display: flex; align-items: center; gap: 8px; padding: 8px 10px; flex: none; }
  .fp-dev { padding: 2px 4px; font-size: 12.5px; text-decoration: underline; text-underline-offset: 2px; white-space: nowrap; }
  .fp-dev:hover { color: var(--ink); }
  .fp-sel { flex: 1; min-width: 0; overflow: hidden; white-space: nowrap; text-overflow: ellipsis; font-size: 12.5px; text-align: right; }
  .fp-btn { padding: 4px 12px; border-radius: 8px; border: 1px solid var(--faint); flex: none; }
  .fp-btn.primary { background: var(--accent); border-color: var(--accent); color: var(--on-accent); font-weight: 600; }
  .fp-btn:disabled { opacity: 0.4; cursor: default; }
  @media (max-width: 600px) { .fp { inset: 4px; } .fp-foot { flex-wrap: wrap; } .fp-sel { order: -1; flex-basis: 100%; text-align: left; } .fp-dev { margin-right: auto; } }
</style>
