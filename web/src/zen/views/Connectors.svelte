<script lang="ts">
  // Settings → Connectors (ADR 0004): the remote MCP servers of `~/.zenbot/mcp.json`. Add one by its
  // address; open one to sign in (the server's own login, then paste the address the browser ends on:
  // the kernel is usually not on this machine) and to switch its tools on and off. A connector added
  // here starts with the tools that change things off (the kernel decides: read-only ones start on).
  // A switch is for agents and for the connector's apps alike. A local program (stdio) is added in
  // mcp.json by hand, never from the page. All of it is the kernel's: /api/mcp/servers…
  import { onMount } from 'svelte';
  import { onTopic } from '../events.svelte.ts';
  import { mcpApi, zen, type CatalogServer, type CatalogSkill, type Connector, type ConnectorDetail } from '../api.ts';
  import { notice } from '../app.svelte.ts';

  let list = $state<Connector[] | null>(null);
  let damaged = $state(false);
  let listError = $state('');
  let url = $state('');
  let adding = $state(false);
  let addError = $state('');
  let open = $state<string | null>(null);
  let detail = $state<ConnectorDetail | null>(null);
  let loading = $state(false);
  /** What the open connector offers besides tools (GET /api/mcp/catalog: prompts, resources, skills). */
  let catalog = $state<CatalogServer | null>(null);
  let cataloging = $state(false);
  let confirmRemove = $state<string | null>(null);
  let flow = $state<{ server: string; id: string; link: string; redirect: string; callback: string; busy: boolean; error: string } | null>(null);

  async function load() {
    try {
      const r = await mcpApi.list();
      list = r.servers;
      damaged = r.switches_damaged;
      listError = '';
    } catch (e) { listError = (e as Error).message; }
  }
  async function show(name: string | null) {
    open = name; detail = null; flow = null; confirmRemove = null; catalog = null;
    if (!name) return;
    void loadCatalog(name);
    loading = true;
    try { const d = await mcpApi.detail(name); if (open === name) detail = d; }
    catch (e) { if (open === name) detail = { name, tools: [], login: null, error: (e as Error).message }; }
    finally { loading = false; }
    void load();
  }
  async function loadCatalog(name: string) {
    cataloging = true;
    try { const r = await mcpApi.catalog(); if (open === name) catalog = r.servers.find((x) => x.name === name) ?? null; }
    catch (e) { if (open === name) catalog = { name, error: (e as Error).message, prompts: [], resources: [], templates: [], skills: [], completions: false }; }
    finally { if (open === name) cataloging = false; }
  }
  /** A skill's switch is the owner's approval: an agent loads only an approved skill whose files are the ones shown. */
  async function approve(sk: CatalogSkill, approved: boolean) {
    if (!open || !catalog) return;
    const name = open;
    try {
      await mcpApi.approveSkill(name, sk.uri, approved, approved ? sk.set : null);
      if (catalog?.name === name) catalog.skills = catalog.skills.map((x) => (x.uri === sk.uri ? { ...x, approval: approved ? 'approved' : 'none' } : x));
    } catch (e) {
      notice(`couldn't ${approved ? 'approve' : 'revoke'} ${sk.name}: ${(e as Error).message}`);
      void loadCatalog(name);
    }
  }
  const size = (n: number | null) => (n === null ? '' : n < 1024 ? `${n} B` : n < 1024 ** 2 ? `${(n / 1024).toFixed(0)} KB` : `${(n / 1024 ** 2).toFixed(1)} MB`);
  async function add(ev: Event) {
    ev.preventDefault();
    if (!url.trim() || adding) return;
    adding = true; addError = '';
    try {
      const r = await mcpApi.add(url.trim());
      url = '';
      await load();
      await show(r.name);
    } catch (e) { addError = (e as Error).message; }
    finally { adding = false; }
  }
  async function remove(name: string) {
    try { await mcpApi.remove(name); notice(`${name} removed`, 3000); if (open === name) open = null; confirmRemove = null; await load(); }
    catch (e) { notice(`couldn't remove ${name}: ${(e as Error).message}`); }
  }
  async function flip(tool: string, on: boolean) {
    if (!detail) return;
    const d = detail;
    try {
      await mcpApi.setTool(d.name, tool, on);
      d.tools = d.tools.map((t) => (t.name === tool ? { ...t, on, set: true } : t));
    } catch (e) { notice(`couldn't switch ${tool}: ${(e as Error).message}`); }
    void load();
  }
  async function signIn(name: string) {
    try {
      const r = await zen.mcpLogin(name);
      flow = { server: name, id: r.flow, link: r.authorize_url, redirect: r.redirect ?? '127.0.0.1', callback: '', busy: false, error: '' };
      window.open(r.authorize_url, '_blank', 'noopener,noreferrer');
    } catch (e) { flow = { server: name, id: '', link: '', redirect: '', callback: '', busy: false, error: (e as Error).message }; }
  }
  async function finish(ev: Event) {
    ev.preventDefault();
    if (!flow || !flow.callback.trim() || flow.busy) return;
    flow.busy = true; flow.error = '';
    const name = flow.server;
    try { await zen.mcpCallback(flow.id, flow.callback.trim()); notice(`Signed in to ${name}`, 3000); await show(name); }
    catch (e) { if (flow) { flow.error = (e as Error).message; flow.busy = false; } }
  }

  const host = (u: string | null) => { try { return u ? new URL(u).host : ''; } catch { return u ?? ''; } };
  const needsLogin = (c: ConnectorDetail) => c.login !== 'signed in' && /sign in|401|unauthori[sz]ed/i.test(c.error ?? '');
  const writes = (c: ConnectorDetail) => c.tools.filter((t) => !t.read_only).length;

  onMount(() => { void load(); return onTopic('mcp', load); });
</script>

<div class="conn">
  <form class="addrow" onsubmit={add}>
    <input type="url" bind:value={url} placeholder="https://mcp.example.com/mcp" aria-label="Connector address" autocomplete="off" spellcheck="false" />
    <button class="pill on" disabled={adding || !url.trim()}>{adding ? 'Adding…' : 'Add connector'}</button>
  </form>
  {#if addError}<p class="hint err" role="alert">{addError}</p>{/if}
  {#if listError}<p class="hint err">{listError}</p>{/if}
  {#if damaged}<p class="hint err">mcp-tools.json is damaged: only read-only tools are on until you fix or remove it.</p>{/if}

  <div class="rows" data-connectors>
    {#each list ?? [] as c (c.name)}
      <div class="item" data-connector={c.name}>
        <button class="li" onclick={() => show(open === c.name ? null : c.name)} aria-expanded={open === c.name}>
          <span class="dot" class:ok={!c.error && c.tools !== null} class:error={!!c.error}></span>
          <div class="cm"><b>{c.name}</b>
            <span>{c.kind === 'url' ? host(c.url) : 'Local program'}{c.tools !== null ? ` · ${c.tools_on} of ${c.tools} tools on` : ''}{c.login ? ` · ${c.login}` : ''}{c.protocol ? ` · ${c.protocol}` : ''}</span>
          </div>
          <span class="chev">{open === c.name ? '▾' : '▸'}</span>
        </button>
        {#if open === c.name}
          <div class="body">
            {#if loading}<p class="hint">Connecting…</p>{/if}
            {#if detail?.error}
              <p class="hint err" data-connector-error>{detail.error}</p>
              {#if needsLogin(detail) || c.kind === 'url'}
                <div class="acts"><button class="pill" onclick={() => signIn(c.name)}>Sign in</button></div>
              {/if}
            {:else if detail && c.kind === 'url' && detail.login !== 'signed in'}
              <div class="acts"><button class="pill" onclick={() => signIn(c.name)}>Sign in</button><span class="hint">Only if the server asks for it.</span></div>
            {/if}
            {#if flow && flow.server === c.name}
              {#if flow.link}
                <form class="paste" onsubmit={finish}>
                  <p class="hint">Approve in the page that opened (<a href={flow.link} target="_blank" rel="noopener noreferrer">open it again</a>). Your browser then fails to load {flow.redirect}: that is expected. Paste that page's whole address here.</p>
                  <input bind:value={flow.callback} placeholder="{flow.redirect}?code=…" aria-label="Address the browser ended on" autocomplete="off" spellcheck="false" />
                  <button class="pill on" disabled={flow.busy || !flow.callback.trim()}>{flow.busy ? 'Signing in…' : 'Finish sign-in'}</button>
                </form>
              {/if}
              {#if flow.error}<p class="hint err">{flow.error}</p>{/if}
            {/if}
            {#if detail && !detail.error}
              {#if detail.tools.length}
                {#if c.managed && writes(detail)}<p class="hint">New connector: tools that change things start off. Turn on only what you want agents and its apps to use.</p>{/if}
                <ul class="tools">
                  {#each detail.tools as t (t.name)}
                    <li data-tool={t.name} class:off={!t.on}>
                      <div class="cm"><b>{t.title || t.name}{#if t.title && t.title !== t.name}<small>{t.name}</small>{/if}
                        <i class="b" class:w={!t.read_only}>{t.read_only ? 'reads' : t.destructive ? 'changes things' : 'may change things'}</i>
                        {#if t.app}<i class="b app">app</i>{/if}</b>
                        {#if t.description}<span>{t.description}</span>{/if}
                      </div>
                      <button class="sw" class:on={t.on} role="switch" aria-checked={t.on} aria-label="{t.name} {t.on ? 'on' : 'off'}" onclick={() => flip(t.name, !t.on)}><i></i></button>
                    </li>
                  {/each}
                </ul>
              {:else if !loading}<p class="hint">This server lists no tools.</p>{/if}
              {#if cataloging}<p class="hint">Looking for prompts, resources and skills…</p>{/if}
              {#if catalog}
                <div class="cat" data-catalog={catalog.name}>
                  {#if catalog.error}<p class="hint err">{catalog.error}</p>{/if}
                  {#each catalog.problems ?? [] as p (p)}<p class="hint err">{p}</p>{/each}
                  {#if catalog.prompts.length}
                    <h4>Prompts <small>{catalog.prompts.length} · pick one from the chat's connector button</small></h4>
                    <ul class="tools" data-catalog-prompts>
                      {#each catalog.prompts as p (p.name)}
                        <li data-prompt={p.name}><div class="cm"><b>{p.title || p.name}{#if p.title && p.title !== p.name}<small>{p.name}</small>{/if}
                          {#each p.arguments as a (a.name)}<i class="b" title={a.description ?? ''}>{a.name}{a.required ? ' *' : ''}</i>{/each}</b>
                          {#if p.description}<span>{p.description}</span>{/if}</div></li>
                      {/each}
                    </ul>
                  {/if}
                  {#if catalog.resources.length || catalog.templates.length}
                    <h4>Resources <small>{catalog.resources.length + catalog.templates.length}{catalog.completions ? ' · arguments complete as you type' : ''}</small></h4>
                    <ul class="tools" data-catalog-resources>
                      {#each catalog.resources as r (r.uri)}
                        <li data-resource={r.uri}><div class="cm"><b>{r.title || r.name || r.uri}{#if r.mimeType}<i class="b">{r.mimeType}</i>{/if}{#if r.size}<i class="b">{size(r.size)}</i>{/if}</b>
                          <span class="mono">{r.uri}</span>{#if r.description}<span>{r.description}</span>{/if}</div></li>
                      {/each}
                      {#each catalog.templates as t (t.uriTemplate)}
                        <li data-template={t.uriTemplate}><div class="cm"><b>{t.title || t.name || t.uriTemplate}<i class="b">template</i>{#each t.variables as v (v)}<i class="b">{v}</i>{/each}</b>
                          <span class="mono">{t.uriTemplate}</span>{#if t.description}<span>{t.description}</span>{/if}</div></li>
                      {/each}
                    </ul>
                  {/if}
                  {#if catalog.skills.length}
                    <h4>Skills <small>{catalog.skills.length} · agents load only the ones you approve</small></h4>
                    <ul class="tools" data-catalog-skills>
                      {#each catalog.skills as sk (sk.uri)}
                        <li data-skill={sk.name} data-approval={sk.approval} class:off={sk.approval !== 'approved'}>
                          <div class="cm"><b>{sk.name}
                            {#if sk.files !== null}<i class="b">{sk.files} file{sk.files === 1 ? '' : 's'}{sk.bytes !== null ? `, ${size(sk.bytes)}` : ''}</i>{/if}
                            {#if sk.approval === 'changed'}<i class="b w">files changed: approve again</i>{/if}
                            {#if sk.asks_allowed_tools}<i class="b" title="The skill asks to use tools without asking you. zenbot ignores that.">asks for tools: ignored</i>{/if}</b>
                            <span>{sk.description}</span></div>
                          {#if sk.approval === 'dynamic'}<i class="b w" title="Its files are made on request, so there is nothing to approve">can't be approved</i>
                          {:else}<button class="sw" class:on={sk.approval === 'approved'} role="switch" aria-checked={sk.approval === 'approved'} aria-label="{sk.name} {sk.approval === 'approved' ? 'approved' : 'not approved'}" onclick={() => approve(sk, sk.approval !== 'approved')}><i></i></button>{/if}
                        </li>
                      {/each}
                    </ul>
                  {/if}
                </div>
              {/if}
            {/if}
            <div class="acts rm">
              {#if confirmRemove === c.name}
                <span class="hint">Remove {c.name} and its sign-in?</span>
                <button class="pill warn" onclick={() => remove(c.name)}>Remove</button>
                <button class="pill" onclick={() => (confirmRemove = null)}>Keep</button>
              {:else}
                <button class="pill rmb" onclick={() => (confirmRemove = c.name)}>Remove</button>
              {/if}
            </div>
          </div>
        {/if}
      </div>
    {:else}
      {#if list}<p class="empty">No connectors yet. Add a server's address above.</p>{/if}
    {/each}
  </div>
  <p class="hint">A local program (stdio) is added in <code>~/.zenbot/mcp.json</code> by hand. Plugins bring their own tools; they're under Plugins.</p>
</div>

<style>
  .conn { display: flex; flex-direction: column; gap: 10px; }
  .addrow { display: flex; gap: 8px; flex-wrap: wrap; }
  .addrow input, .paste input { flex: 1 1 16rem; min-width: 0; font: inherit; font-size: 14px; padding: 7px 11px; border: 1px solid var(--faint); border-radius: 9px; background: var(--paper); color: var(--ink); outline: none; }
  .addrow input:focus, .paste input:focus { border-color: var(--accent); }
  .rows { border: 1px solid var(--faint); border-radius: 14px; background: var(--paper); overflow: hidden; }
  .item + .item { border-top: 1px solid var(--faint); }
  .li { display: flex; align-items: center; gap: 12px; padding: 11px 14px; width: 100%; text-align: left; }
  .li:hover { background: var(--soft); }
  .cm { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 2px; }
  .cm b { font-size: 14px; font-weight: 600; display: flex; align-items: baseline; gap: 6px; flex-wrap: wrap; }
  .cm b small { font-weight: 400; color: var(--dim); font-size: 12px; }
  .cm > span { font-size: 12.5px; color: var(--dim); overflow-wrap: anywhere; }
  .dot { width: 10px; height: 10px; border-radius: 50%; flex: none; background: var(--faint); }
  .dot.ok { background: var(--accent); }
  .dot.error { background: var(--bad, #b5543c); }
  .chev { color: var(--dim); font-size: 12px; }
  .body { padding: 4px 14px 12px 36px; display: flex; flex-direction: column; gap: 10px; }
  .tools { list-style: none; margin: 0; padding: 0; border: 1px solid var(--faint); border-radius: 12px; overflow: hidden; }
  .tools li { display: flex; align-items: center; gap: 12px; padding: 9px 12px; }
  .tools li + li { border-top: 1px solid var(--faint); }
  .tools li.off .cm { opacity: 0.55; }
  .tools .cm > span { display: -webkit-box; -webkit-line-clamp: 2; line-clamp: 2; -webkit-box-orient: vertical; overflow: hidden; }
  .b { font-style: normal; font-size: 11px; font-weight: 500; padding: 0 7px; border-radius: 99px; border: 1px solid var(--faint); color: var(--dim); }
  .b.w { color: var(--bad, #b5543c); border-color: color-mix(in srgb, var(--bad, #b5543c) 40%, var(--faint)); }
  .b.app { color: var(--accent); }
  .sw { width: 36px; height: 21px; border-radius: 99px; background: var(--faint); position: relative; flex: none; transition: background 0.15s; }
  .sw i { position: absolute; top: 2.5px; left: 2.5px; width: 16px; height: 16px; border-radius: 50%; background: var(--paper); box-shadow: 0 1px 2px var(--shadow); transition: transform 0.15s; }
  .sw.on { background: var(--accent); }
  .sw.on i { transform: translateX(15px); }
  .cat { display: flex; flex-direction: column; gap: 8px; }
  .cat h4 { margin: 4px 0 0; font-size: 12.5px; font-weight: 600; }
  .cat h4 small { font-weight: 400; color: var(--dim); font-size: 12px; margin-left: 4px; }
  .mono { font-family: var(--mono); font-size: 11.5px !important; }
  .acts { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .paste { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; }
  .paste .hint { flex-basis: 100%; margin: 0; }
  .pill { display: inline-flex; align-items: center; padding: 4px 12px; border-radius: 99px; border: 1px solid var(--faint); font-size: 12.5px; background: var(--paper); color: var(--ink); white-space: nowrap; }
  .pill:hover { border-color: var(--dim); }
  .pill.on { background: var(--accent); border-color: var(--accent); color: var(--on-accent); font-weight: 600; }
  .pill.warn { border-color: var(--bad, #b5543c); color: var(--bad, #b5543c); font-weight: 600; }
  .pill:disabled { opacity: 0.6; }
  .rmb { color: var(--dim); }
  .hint { margin: 0; font-size: 12.5px; color: var(--dim); }
  .hint.err { color: var(--bad, #b5543c); overflow-wrap: anywhere; }
  .hint a { color: var(--accent); font-weight: 600; }
  .empty { margin: 0; padding: 14px; font-size: 13px; color: var(--dim); }
  code { font-size: 12px; background: var(--soft); padding: 1px 5px; border-radius: 5px; }
</style>
