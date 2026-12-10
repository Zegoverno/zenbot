<script lang="ts">
  // The chat's connector button: lists what the connectors offer (GET /api/mcp/catalog) and puts it
  // in the message box as text, to edit before sending. A prompt fills its arguments first (a
  // connector that completes them suggests values as the owner types: POST …/complete) and is
  // expanded by the connector (POST …/prompts/get); a resource, or a template with its variables,
  // is read (POST …/resources/read) as a block that says it is external content, not the owner's
  // words. Nothing is sent until the owner sends it.
  import { mcpApi, type CatalogPrompt, type CatalogResource, type CatalogServer, type CatalogTemplate } from './api.ts';
  import { clean } from './chat/model.ts';

  let { onInsert, disabled = false, session = null }: { onInsert: (text: string) => void; disabled?: boolean; session?: string | null } = $props();

  type Target =
    | { server: string; completions: boolean; kind: 'prompt'; item: CatalogPrompt; names: { name: string; description?: string | null; required: boolean }[] }
    | { server: string; completions: boolean; kind: 'template'; item: CatalogTemplate; names: { name: string; description?: string | null; required: boolean }[] };

  let open = $state(false);
  let servers = $state<CatalogServer[] | null>(null);
  let loading = $state(false);
  let error = $state('');
  let target = $state<Target | null>(null);
  let args = $state<Record<string, string>>({});
  let hints = $state<Record<string, string[]>>({});
  let busy = $state(false);
  let timers: Record<string, ReturnType<typeof setTimeout>> = {};

  const offers = $derived((servers ?? []).filter((s) => !s.error && (s.prompts.length || s.resources.length || s.templates.length)));

  async function toggle() {
    open = !open;
    target = null; error = '';
    if (!open) return;
    loading = true;
    try { servers = (await mcpApi.catalog(session)).servers; }
    catch (e) { error = (e as Error).message; }
    finally { loading = false; }
  }
  const close = () => { open = false; target = null; error = ''; };

  function put(text: string) {
    onInsert(text);
    close();
  }
  async function guard(run: () => Promise<string>) {
    if (busy) return;
    busy = true; error = '';
    try { put(await run()); } catch (e) { error = (e as Error).message; }
    finally { busy = false; }
  }
  function pickPrompt(s: CatalogServer, p: CatalogPrompt) {
    if (!p.arguments.length) return void guard(async () => (await mcpApi.prompt(s.name, p.name, {}, session)).text);
    args = {}; hints = {};
    target = { server: s.name, completions: s.completions, kind: 'prompt', item: p, names: p.arguments };
  }
  function pickResource(s: CatalogServer, r: CatalogResource) {
    void guard(async () => (await mcpApi.readResource(s.name, { uri: r.uri }, session)).text);
  }
  function pickTemplate(s: CatalogServer, t: CatalogTemplate) {
    args = {}; hints = {};
    target = { server: s.name, completions: s.completions, kind: 'template', item: t, names: t.variables.map((v) => ({ name: v, required: true })) };
  }
  function submit(ev: Event) {
    ev.preventDefault();
    const t = target;
    if (!t) return;
    const given = Object.fromEntries(Object.entries(args).filter(([, v]) => v !== ''));
    if (t.names.some((a) => a.required && !given[a.name])) { error = 'Fill the starred fields.'; return; }
    void guard(async () => t.kind === 'prompt'
      ? (await mcpApi.prompt(t.server, t.item.name, given, session)).text
      : (await mcpApi.readResource(t.server, { template: t.item.uriTemplate, arguments: given }, session)).text);
  }
  /** Suggestions for one argument, a moment after the owner stops typing. */
  function suggest(name: string) {
    const t = target;
    if (!t?.completions) return;
    clearTimeout(timers[name]);
    timers[name] = setTimeout(async () => {
      const context = Object.fromEntries(Object.entries(args).filter(([k, v]) => k !== name && v !== ''));
      const ref = t.kind === 'prompt' ? ({ type: 'ref/prompt', name: t.item.name } as const) : ({ type: 'ref/resource', uri: t.item.uriTemplate } as const);
      try {
        const r = await mcpApi.complete(t.server, ref, { name, value: args[name] ?? '' }, context, session);
        if (target === t) hints[name] = r.values.map(clean);
      } catch { /* suggestions are a courtesy */ }
    }, 250);
  }
  const label = (x: { title?: string | null; name?: string | null }, fallback: string) => clean(x.title || x.name || fallback);
  function esc(e: KeyboardEvent) {
    if (e.key === 'Escape') { e.stopPropagation(); e.preventDefault(); if (target) target = null; else close(); }
  }
</script>

<button class="icon" class:on={open} title="Insert a prompt or resource from a connector" aria-label="connector prompts and resources" aria-haspopup="dialog" aria-expanded={open} {disabled} onclick={toggle} data-mcp-picker>
  <svg viewBox="0 0 24 24" class="ico" aria-hidden="true"><path d="M9 3v5M15 3v5M6 8h12v3a6 6 0 0 1-12 0V8zM12 17v4"/></svg>
</button>

{#if open}
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div class="pop" role="dialog" aria-label="Connector prompts and resources" tabindex="-1" onkeydown={esc} data-mcp-pop>
    {#if loading}<p class="hint">Asking the connectors…</p>{/if}
    {#if error}<p class="hint err" role="alert">{error}</p>{/if}
    {#if target}
      <form class="args" onsubmit={submit} data-mcp-args>
        <div class="mg"><button type="button" class="back" onclick={() => (target = null)} aria-label="Back">‹</button> {target.server} · {target.kind === 'prompt' ? target.item.name : label(target.item, target.item.uriTemplate)}</div>
        {#each target.names as a (a.name)}
          <label class="fld">
            <span>{a.name}{a.required ? ' *' : ''}</span>
            <input bind:value={args[a.name]} oninput={() => suggest(a.name)} list={target.completions ? `mcp-hint-${a.name}` : undefined} placeholder={a.description ?? ''} autocomplete="off" spellcheck="false" data-arg={a.name} />
            {#if target.completions}<datalist id="mcp-hint-{a.name}">{#each hints[a.name] ?? [] as v (v)}<option value={v}></option>{/each}</datalist>{/if}
          </label>
        {/each}
        <div class="pb"><button class="go" disabled={busy}>{busy ? 'Getting…' : 'Insert'}</button></div>
      </form>
    {:else}
      {#each offers as s (s.name)}
        <div class="mg">{s.name}</div>
        {#each s.prompts as p (p.name)}
          <button class="mopt" onclick={() => pickPrompt(s, p)} data-pick-prompt={p.name}><b>{label(p, p.name)}<em>prompt</em></b>{#if p.description}<span>{clean(p.description)}</span>{/if}</button>
        {/each}
        {#each s.resources as r (r.uri)}
          <button class="mopt" onclick={() => pickResource(s, r)} data-pick-resource={r.uri}><b>{label(r, r.uri)}<em>resource</em></b><span>{clean(r.description || r.uri)}</span></button>
        {/each}
        {#each s.templates as t (t.uriTemplate)}
          <button class="mopt" onclick={() => pickTemplate(s, t)} data-pick-template={t.uriTemplate}><b>{label(t, t.uriTemplate)}<em>template</em></b><span>{clean(t.description || t.uriTemplate)}</span></button>
        {/each}
      {:else}
        {#if !loading && !error}<p class="hint">No connector offers prompts or resources. Add one under Settings → Connectors.</p>{/if}
      {/each}
    {/if}
  </div>
{/if}

<style>
  .icon { width: 32px; height: 32px; border-radius: 9px; display: grid; place-items: center; color: var(--dim); font-size: 16px; }
  .icon:hover, .icon.on { background: var(--soft); color: var(--ink); }
  .icon:disabled { opacity: 0.5; }
  .ico { width: 18px; height: 18px; fill: none; stroke: currentColor; stroke-width: 1.6; stroke-linecap: round; stroke-linejoin: round; flex: none; }
  .pop { position: absolute; left: 0; right: 0; bottom: calc(100% + 6px); z-index: 12; max-height: min(48vh, 420px); overflow-x: hidden; overflow-y: auto; overscroll-behavior: contain; background: var(--paper); border: 1px solid var(--faint); border-radius: 14px; padding: 6px; box-shadow: 0 14px 40px var(--shadow); display: flex; flex-direction: column; }
  .mg { font-size: 11px; letter-spacing: 0.08em; text-transform: uppercase; color: var(--dim); font-weight: 650; padding: 8px 12px 4px; overflow-wrap: anywhere; }
  .mopt { display: flex; flex-direction: column; align-items: flex-start; gap: 1px; text-align: left; padding: 7px 10px; border-radius: 8px; font-size: 14px; }
  .mopt:hover { background: var(--soft); }
  .mopt b { display: flex; align-items: center; gap: 6px; font-weight: 600; overflow-wrap: anywhere; }
  .mopt span { font-size: 12px; color: var(--dim); overflow-wrap: anywhere; }
  .mopt em { font-style: normal; font-size: 10.5px; font-weight: 600; color: var(--dim); border: 1px solid var(--faint); border-radius: 99px; padding: 0 6px; }
  .hint { margin: 0; padding: 8px 12px; font-size: 12.5px; color: var(--dim); }
  .hint.err { color: var(--bad, #b5543c); overflow-wrap: anywhere; }
  .args { display: flex; flex-direction: column; gap: 8px; padding: 0 6px 6px; }
  .args .mg { padding-left: 0; }
  .back { font-size: 16px; padding: 0 6px; color: var(--dim); }
  .fld { display: flex; flex-direction: column; gap: 3px; font-size: 12.5px; }
  .fld input { font: inherit; font-size: 14px; padding: 6px 10px; border: 1px solid var(--faint); border-radius: 9px; background: var(--paper); color: var(--ink); outline: none; min-width: 0; }
  .fld input:focus { border-color: var(--accent); }
  .go { padding: 4px 12px; border-radius: 8px; font-size: 13px; font-weight: 600; color: var(--on-accent); background: var(--accent); }
  .go:disabled { opacity: 0.5; }
</style>
