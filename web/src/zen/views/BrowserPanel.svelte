<script lang="ts">
  // Local servers keep the direct preview iframe. Web alone connects to the shared VM Chromium.
  import { app, setBrowserMode } from '../app.svelte.ts';
  import Browser from './Browser.svelte';
  import Preview from './Preview.svelte';

  let destination = $state('');
  let visitedLocal = $state(false);
  const local = $derived(app.browserMode === 'local');
  $effect(() => { if (local) visitedLocal = true; });
  function share(url: string) {
    destination = url;
    setBrowserMode('web');
  }
  function select(mode: 'web' | 'local') {
    destination = '';
    setBrowserMode(mode);
  }
</script>

<div class="modes" role="group" aria-label="Browser mode">
  <button aria-pressed={app.browserMode === 'web'} onclick={() => select('web')}>Web</button>
  <button aria-pressed={app.browserMode === 'local'} onclick={() => select('local')}>Local servers</button>
</div>
<div class="body">
  {#if local || visitedLocal}
    <div class="local" hidden={!local}><Preview onshare={share} active={local} /></div>
  {/if}
  {#if !local}<Browser {destination} />{/if}
</div>

<style>
  .modes { display: flex; gap: 4px; padding: 5px 10px; border-bottom: 1px solid var(--faint); }
  button { padding: 4px 10px; font-size: 13px; color: var(--dim); border-radius: 6px; }
  button[aria-pressed='true'] { color: var(--ink); background: color-mix(in srgb, var(--faint) 60%, transparent); font-weight: 600; }
  .body { min-height: 0; flex: 1; }
  .local { height: 100%; }
</style>
