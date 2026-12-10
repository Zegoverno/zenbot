<script lang="ts">
  // The chat's tools button: which MCP servers and tools this session may use (GET/PUT
  // /api/sessions/{id}/mcp, kernel mcp/selection.rs). A session only narrows what Settings →
  // Connectors leaves on: a tool that is off there shows disabled ("off in Settings"). Every switch is
  // one request; the answer is the new state, so the count is always the kernel's. The kernel tells
  // the model on its next turn; nothing is sent to the chat from here.
  import { mcpApi, type SessionServer, type SessionTools } from './api.ts';
  import { onTopic } from './events.svelte.ts';
  import { clean } from './chat/model.ts';

  let { session, rev = 0, disabled = false }: { session: string | null; rev?: number; disabled?: boolean } = $props();

  let view = $state<SessionTools | null>(null);
  let open = $state(false);
  let error = $state('');
  let busy = $state<string | null>(null);
  let expanded = $state<Record<string, boolean>>({});
  let root: HTMLElement | undefined = $state();

  async function load() {
    const id = session;
    if (!id) { view = null; return; }
    try {
      const v = await mcpApi.sessionTools(id);
      if (session === id) { view = v; error = ''; }
    } catch (e) { if (session === id && open) error = (e as Error).message; }
  }
  // The count is there from the start (and again when the session, another client or Settings changes it).
  $effect(() => { void session; void rev; view = null; void load(); });
  $effect(() => onTopic('mcp', load));

  const total = $derived(view?.tools_on ?? 0);
  const anyOff = $derived(!!view && (view.off.servers.length > 0 || Object.keys(view.off.tools).length > 0));

  async function send(key: string, body: Parameters<typeof mcpApi.setSessionTool>[1]) {
    const id = session;
    if (!id || busy) return;
    busy = key; error = '';
    try {
      const v = await mcpApi.setSessionTool(id, body);
      if (session === id) view = v;
    } catch (e) { error = (e as Error).message; }
    finally { busy = null; }
  }
  const flipServer = (s: SessionServer) => send(s.name, { server: s.name, on: !s.on });
  const flipTool = (s: SessionServer, t: SessionServer['tools'][number]) => send(`${s.name}/${t.name}`, { server: s.name, tool: t.name, on: !t.on });
  const reset = () => send('*', { reset: true });

  /** `/tools` in the chat opens it; false when there is nothing to choose (no session yet, no MCP servers). */
  export function show(): boolean {
    if (!session || !view || view.servers.length === 0) return false;
    open = true; error = ''; void load();
    return true;
  }

  function toggle() {
    open = !open;
    error = '';
    if (open) void load();
  }
  function onWindowClick(e: MouseEvent) {
    if (open && root && !root.contains(e.target as Node)) open = false;
  }
  function esc(e: KeyboardEvent) {
    if (e.key === 'Escape' && open) { e.stopPropagation(); e.preventDefault(); open = false; }
  }
</script>

<!-- Esc is taken in the capture phase: a focused switch that just went disabled drops focus to the page, and Esc must still close this first. -->
<svelte:window onclick={onWindowClick} onkeydowncapture={esc} />

{#if !session || view?.servers.length !== 0}
  <span class="tw" bind:this={root}>
    <button class="tb" class:on={open} class:narrowed={anyOff} title={session ? 'Choose the MCP tools this session may use' : 'Send a message first: tools are chosen per session'} aria-label="MCP tools for this session" aria-haspopup="dialog" aria-expanded={open} disabled={disabled || !session} onclick={toggle} data-tools-btn>
      <svg viewBox="0 0 24 24" class="ico" aria-hidden="true"><path d="M14.7 6.3a4 4 0 0 0-5.4 5.4L3 18l3 3 6.3-6.3a4 4 0 0 0 5.4-5.4l-2.6 2.6-2.4-.6-.6-2.4z"/></svg>
      {#if view}<span class="n" data-tools-count>{total} {total === 1 ? 'tool' : 'tools'}</span>{/if}
    </button>
    {#if open}
      <div class="pop" role="dialog" aria-label="MCP tools for this session" data-tools-pop>
        <div class="hd">
          <b>MCP tools for this session</b>
          <button class="rs" disabled={!anyOff || busy !== null} onclick={reset} data-tools-reset>Reset</button>
        </div>
        {#if error}<p class="hint err" role="alert">{error}</p>{/if}
        {#if !view && !error}<p class="hint">Asking the servers…</p>{/if}
        {#each view?.servers ?? [] as s (s.name)}
          <div class="srv" class:off={!s.on} data-server={s.name}>
            <div class="row">
              <button class="nm" aria-expanded={!!expanded[s.name]} onclick={() => (expanded[s.name] = !expanded[s.name])} data-expand={s.name}>
                <span class="car" class:dn={expanded[s.name]} aria-hidden="true">›</span>
                <span class="t"><b>{clean(s.name)}</b><small>{s.error ? 'not reachable' : s.on ? `${s.tools_on} of ${s.tools.length} on` : 'off'}</small></span>
              </button>
              <button class="sw" class:on={s.on} role="switch" aria-checked={s.on} aria-label="{s.name} {s.on ? 'on' : 'off'}" disabled={busy !== null} onclick={() => flipServer(s)} data-switch-server={s.name}><i></i></button>
            </div>
            {#if expanded[s.name]}
              {#if s.error}<p class="hint err">{clean(s.error)}</p>{/if}
              {#each s.tools as t (t.name)}
                <div class="row tool" class:off={!t.on || !s.on} data-tool={t.name}>
                  <span class="t"><b>{clean(t.title || t.name)}</b>{#if !t.global}<small>off in Settings</small>{:else if t.title && t.title !== t.name}<small>{clean(t.name)}</small>{/if}</span>
                  <button class="sw" class:on={t.on && s.on} role="switch" aria-checked={t.on && s.on} aria-label="{t.name} {t.on && s.on ? 'on' : 'off'}" disabled={!t.global || !s.on || busy !== null} title={t.global ? '' : 'Off in Settings → Connectors; a session can only turn off what is on there'} onclick={() => flipTool(s, t)} data-switch-tool={t.name}><i></i></button>
                </div>
              {:else}
                {#if !s.error}<p class="hint">No tools.</p>{/if}
              {/each}
            {/if}
          </div>
        {/each}
      </div>
    {/if}
  </span>
{/if}

<style>
  .tw { display: contents; }
  .tb { height: 32px; min-width: 32px; padding: 0 8px; border-radius: 9px; display: inline-flex; align-items: center; gap: 5px; color: var(--dim); font-size: 12.5px; white-space: nowrap; }
  .tb:hover, .tb.on { background: var(--soft); color: var(--ink); }
  .tb.narrowed { color: var(--accent); }
  .tb:disabled { opacity: 0.5; }
  .ico { width: 18px; height: 18px; fill: none; stroke: currentColor; stroke-width: 1.6; stroke-linecap: round; stroke-linejoin: round; flex: none; }
  .pop { position: absolute; left: 0; right: 0; bottom: calc(100% + 6px); z-index: 12; max-height: min(52vh, 460px); overflow-x: hidden; overflow-y: auto; overscroll-behavior: contain; background: var(--paper); border: 1px solid var(--faint); border-radius: 14px; padding: 6px; box-shadow: 0 14px 40px var(--shadow); display: flex; flex-direction: column; }
  .hd { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 6px 8px 6px 12px; font-size: 13px; }
  .rs { font-size: 12.5px; padding: 3px 10px; border-radius: 99px; border: 1px solid var(--faint); color: var(--ink); }
  .rs:disabled { opacity: 0.45; }
  .srv { border-top: 1px solid var(--faint); }
  .row { display: flex; align-items: center; justify-content: space-between; gap: 10px; min-height: 44px; padding: 2px 8px 2px 4px; }
  .row.tool { padding-left: 30px; min-height: 40px; }
  .row.off .t b { color: var(--dim); }
  .nm { display: flex; align-items: center; gap: 4px; flex: 1; min-width: 0; text-align: left; align-self: stretch; }
  .car { width: 18px; text-align: center; color: var(--dim); transition: transform 0.12s; flex: none; }
  .car.dn { transform: rotate(90deg); }
  .t { display: flex; flex-direction: column; min-width: 0; font-size: 14px; }
  .t b { font-weight: 600; overflow-wrap: anywhere; }
  .t small { font-size: 12px; color: var(--dim); overflow-wrap: anywhere; }
  .sw { width: 36px; height: 21px; border-radius: 99px; background: var(--faint); position: relative; flex: none; transition: background 0.15s; }
  .sw i { position: absolute; top: 2.5px; left: 2.5px; width: 16px; height: 16px; border-radius: 50%; background: var(--paper); box-shadow: 0 1px 2px var(--shadow); transition: transform 0.15s; }
  .sw.on { background: var(--accent); }
  .sw.on i { transform: translateX(15px); }
  .sw:disabled { opacity: 0.45; cursor: default; }
  .hint { margin: 0; padding: 6px 12px; font-size: 12.5px; color: var(--dim); }
  .hint.err { color: var(--bad, #b5543c); overflow-wrap: anywhere; }
</style>
