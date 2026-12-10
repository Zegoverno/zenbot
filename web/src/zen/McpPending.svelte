<script lang="ts">
  // The connector requests waiting for the owner in this session (kernel mcp_interaction.rs,
  // GET /api/mcp/pending): a form (the server asks for a few fields) or an address (`mode: "url"`, a
  // login or payment page). An address is shown whole, as a link the owner opens themselves; zenbot
  // never opens, fetches or passes it on, and Accept only says "I'll go there". Answers are the
  // owner's alone: POST /api/mcp/pending/{id}. The kernel checks a form's answer against its schema.
  import { onMount } from 'svelte';
  import { mcpApi, type McpPending } from './api.ts';
  import { onTopic } from './events.svelte.ts';
  import { clean } from './chat/model.ts';

  let { sid, busy }: { sid: string | null; busy: boolean } = $props();

  let rows = $state<McpPending[]>([]);
  let sending = $state<string | null>(null);
  let errors = $state<Record<string, string>>({});
  let values = $state<Record<string, Record<string, string | boolean>>>({});

  const mine = $derived(rows.filter((r) => r.session === sid));

  async function load() {
    try { rows = (await mcpApi.pending()).requests; } catch { /* the kernel is away: keep what is shown */ }
  }
  async function answer(r: McpPending, action: 'accept' | 'decline') {
    if (sending) return;
    sending = r.id;
    errors[r.id] = '';
    try {
      await mcpApi.respond(r.id, action, r.mode === 'form' && action === 'accept' ? content(r) : undefined);
      rows = rows.filter((x) => x.id !== r.id);
    } catch (e) { errors[r.id] = (e as Error).message; }
    finally { sending = null; }
  }

  type Field = { name: string; type: string; title: string; description: string; required: boolean; options: string[] };
  function fields(r: McpPending): Field[] {
    const props = (r.schema.properties ?? {}) as Record<string, Record<string, unknown>>;
    const req = Array.isArray(r.schema.required) ? (r.schema.required as string[]) : [];
    return Object.entries(props).map(([name, f]) => ({
      name, type: String(f.type ?? 'string'), title: clean(String(f.title ?? name)), description: clean(String(f.description ?? '')), required: req.includes(name),
      options: Array.isArray(f.enum) ? f.enum.map((o) => clean(String(o))) : [],
    }));
  }
  function content(r: McpPending): Record<string, unknown> {
    const out: Record<string, unknown> = {};
    for (const f of fields(r)) {
      const v = values[r.id]?.[f.name];
      if (f.type === 'boolean') out[f.name] = v === true;
      else if (v === undefined || v === '') continue;
      else if (f.type === 'number' || f.type === 'integer') out[f.name] = Number(v);
      else out[f.name] = String(v);
    }
    return out;
  }
  const set = (id: string, name: string, v: string | boolean) => { values[id] = { ...values[id], [name]: v }; };
  /** Only an address a browser can open is made a link (the kernel already allows https, or http to this machine). */
  const safe = (u: string | null | undefined) => (u && /^https?:\/\//i.test(u) ? u : null);

  onMount(() => {
    void load();
    const t = setInterval(() => { if (busy || rows.length) void load(); }, 2500);
    const off = onTopic('mcp', load);
    return () => { clearInterval(t); off(); };
  });
</script>

{#each mine as r (r.id)}
  <section class="pend" data-mcp-pending={r.id} data-mode={r.mode} aria-label="{r.server} asks for your answer">
    <div class="pk">{r.server} {r.mode === 'url' ? 'asks you to open an address' : 'asks you'}</div>
    <p class="msg">{clean(r.message)}</p>
    {#if r.mode === 'url'}
      {@const href = safe(r.url)}
      {#if href}
        <a class="addr" data-mcp-url {href} target="_blank" rel="noopener noreferrer">{href}</a>
      {:else}
        <p class="err">The address can't be shown safely. Decline it.</p>
      {/if}
      <p class="note">zenbot hasn't opened it and won't. Check the address, open it yourself if you trust it, then accept to say you went there. Decline to refuse.</p>
    {:else}
      <div class="form">
        {#each fields(r) as f (f.name)}
          <label class="fld" class:chk={f.type === 'boolean'}>
            <span>{f.title}{f.required ? ' *' : ''}</span>
            {#if f.type === 'boolean'}
              <input type="checkbox" checked={values[r.id]?.[f.name] === true} onchange={(e) => set(r.id, f.name, e.currentTarget.checked)} />
            {:else if f.options.length}
              <select value={values[r.id]?.[f.name] ?? ''} onchange={(e) => set(r.id, f.name, e.currentTarget.value)}>
                <option value="">Choose…</option>
                {#each f.options as o (o)}<option value={o}>{o}</option>{/each}
              </select>
            {:else}
              <input type={f.type === 'number' || f.type === 'integer' ? 'number' : 'text'} value={values[r.id]?.[f.name] ?? ''} oninput={(e) => set(r.id, f.name, e.currentTarget.value)} autocomplete="off" />
            {/if}
            {#if f.description}<small>{f.description}</small>{/if}
          </label>
        {/each}
      </div>
    {/if}
    {#if errors[r.id]}<p class="err" role="alert">{errors[r.id]}</p>{/if}
    <div class="pb">
      <button class="go" disabled={sending === r.id || (r.mode === 'url' && !safe(r.url))} onclick={() => answer(r, 'accept')}>{r.mode === 'url' ? 'I opened it · Accept' : 'Send'}</button>
      <button class="oc" disabled={sending === r.id} onclick={() => answer(r, 'decline')}>Decline</button>
    </div>
  </section>
{/each}

<style>
  .pend { max-width: 44rem; margin: 0 auto 8px; border: 1px solid var(--faint); border-radius: 14px; padding: 10px 12px; font-size: 13px; background: var(--paper); min-width: 0; }
  .pk { font-size: 11.5px; color: var(--dim); text-transform: uppercase; letter-spacing: 0.04em; }
  .msg { margin: 6px 0; overflow-wrap: anywhere; white-space: pre-wrap; }
  .addr { display: block; margin: 6px 0; padding: 6px 9px; border-radius: 9px; background: var(--soft); color: var(--accent); font-family: var(--mono); font-size: 12px; overflow-wrap: anywhere; word-break: break-all; }
  .note { margin: 0 0 8px; font-size: 12px; color: var(--dim); }
  .err { margin: 6px 0; color: var(--bad, #b5543c); overflow-wrap: anywhere; }
  .form { display: flex; flex-direction: column; gap: 8px; margin: 6px 0 8px; }
  .fld { display: flex; flex-direction: column; gap: 3px; font-size: 12.5px; }
  .fld.chk { flex-direction: row; align-items: center; gap: 8px; flex-wrap: wrap; }
  .fld small { color: var(--dim); font-size: 12px; }
  .fld input:not([type='checkbox']), .fld select { font: inherit; font-size: 14px; padding: 6px 10px; border: 1px solid var(--faint); border-radius: 9px; background: var(--paper); color: var(--ink); outline: none; min-width: 0; }
  .fld input:focus, .fld select:focus { border-color: var(--accent); }
  .pb { display: flex; gap: 6px; flex-wrap: wrap; }
  .go { padding: 4px 12px; border-radius: 8px; font-size: 13px; font-weight: 600; color: var(--on-accent); background: var(--accent); }
  .oc { padding: 4px 10px; border-radius: 8px; border: 1px solid var(--faint); font-size: 13px; background: var(--paper); }
  .oc:hover { border-color: var(--dim); }
  button:disabled { opacity: 0.5; }
</style>
