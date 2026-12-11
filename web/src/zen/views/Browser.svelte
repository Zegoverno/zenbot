<script lang="ts">
  // The Browser tab (side panel): the page of a Chromium that runs on this machine (the user unit
  // `zen-browser`), shown live in a canvas and driven by the owner's mouse, keys and touch. The
  // agent drives the same browser through Playwright's MCP, so both look at one page. One tab: a
  // popup or a page the agent opens takes the view.
  //
  // The page arrives as JPEG frames over `/browser/ws` (server/browser.ts), each acknowledged once
  // drawn; the server sizes the page to this panel. Input goes back as small JSON messages: a mouse
  // move (throttled), down, up and wheel; keys and pasted or typed text through a hidden textarea
  // (it also raises a phone's keyboard, only when the page has a text field focused); on a phone a
  // drag scrolls and a tap clicks. The bar has back, forward, reload (stop while loading), the
  // address (a web address, localhost or words to search), ☆ Favorite and + To read, and the lists
  // (~/.zenbot/browser/lists.json). Keys (for the focused Browser panel): r reload, l address, b/n
  // back and forward, f favorite, t to read, o the lists. Discuss adds only page metadata to the
  // current chat draft; Point adds the chosen element separately.
  //
  // Files: a download shows a strip over the top of the page ("Downloading x… 45%", then "Saved to
  // ~/Downloads/x" with an Open link into Files when the file is inside home; dismissible, gone a
  // few seconds after the end; not at the bottom, where the quick-actions ring is). When the page opens a file input the server says so and a bar asks
  // "This page wants a file"; a hidden `<input type=file>` is clicked at once (allowed while the
  // click that opened the chooser still counts as the owner's, desktop) and the bar's Choose
  // button does it again where that is refused (Safari, phones). The picked files are saved with
  // the chat's `upload` (~/inbox) and their paths sent back; the server checks them. Both sit over
  // the page, never in the flow, so the page isn't resized.
  import { onMount } from 'svelte';
  import { commands as registerCommands } from '../keys.svelte.ts';
  import { app, notice, openFile } from '../app.svelte.ts';
  import { chat, keepContext } from '../plugins.svelte.ts';
  import { browserLists, upload, type BrowserItem, type BrowserLists } from '../api.ts';
  import { addBrowserPin, savePinImage } from '../browser-pins.ts';
  import { MAX_PIN_IMAGE, readPin, type Pin } from '../preview.ts';
  import { decodeFrame, discussContext, MODIFIER_KEYS, modsOf, shown, wheelPixels } from '../browser.ts';

  let { destination = '' }: { destination?: string } = $props();
  let pendingDestination = '';
  $effect(() => { pendingDestination = destination; });

  type State = { url: string; title: string; loading: boolean; back: boolean; forward: boolean };
  let status = $state<'connecting' | 'ready' | 'offline'>('connecting');
  let page = $state<State>({ url: '', title: '', loading: false, back: false, forward: false });
  let lists = $state<BrowserLists>({ favorites: [], toread: [] });
  let address = $state('');
  let editing = false;
  let menu = $state(false);
  let boxWidth = $state(0);
  let boxHeight = $state(0);
  let canvas: HTMLCanvasElement | undefined = $state();
  let sink: HTMLTextAreaElement | undefined = $state();
  let addr: HTMLInputElement | undefined = $state();
  let frameSize = $state({ w: 0, h: 0 });
  let pointing = $state(false);
  let drawn = $state(0);
  let pointId = 0;
  let pendingPoint: { id: number; n: number; session: string | null } | null = null;
  let pointTimer: ReturnType<typeof setTimeout> | undefined;
  let gesture: { id: number; x: number; y: number } | null = null;
  let ws: WebSocket | null = null;
  /** A touch device raises the keyboard only for a focused text field in the page. */
  let touching = false;

  type Download = { guid: string; name: string; state: string; received: number; total: number; path?: string; shown?: string };
  let downloads = $state<Download[]>([]);
  const gone = new Map<string, ReturnType<typeof setTimeout>>();
  let chooser = $state<'selectSingle' | 'selectMultiple' | null>(null);
  let sending = $state<{ name: string; fraction: number } | null>(null);
  let picker: HTMLInputElement | undefined = $state();
  let cancelSend: (() => void) | null = null;

  const dismiss = (guid: string) => {
    clearTimeout(gone.get(guid));
    gone.delete(guid);
    downloads = downloads.filter((d) => d.guid !== guid);
  };
  function gotDownload(m: Record<string, any>) {
    if (typeof m.guid !== 'string') return;
    const d: Download = {
      guid: m.guid, name: String(m.name ?? ''), state: String(m.state ?? ''), received: Number(m.received) || 0, total: Number(m.total) || 0,
      ...(typeof m.path === 'string' ? { path: m.path } : {}), ...(typeof m.shown === 'string' ? { shown: m.shown } : {}),
    };
    downloads = [...downloads.filter((x) => x.guid !== d.guid), d].slice(-3);
    clearTimeout(gone.get(d.guid));
    if (d.state !== 'inProgress') gone.set(d.guid, setTimeout(() => dismiss(d.guid), 12_000));
  }
  const percent = (d: Download) => (d.total > 0 ? ` ${Math.min(100, Math.floor((d.received / d.total) * 100))}%` : '');

  function gotChooser(mode: unknown) {
    chooser = mode === 'selectSingle' || mode === 'selectMultiple' ? mode : null;
    if (!chooser || !picker) return;
    picker.multiple = chooser === 'selectMultiple';
    picker.click(); // refused without a recent click of the owner's: the bar's button is the way then
  }
  function choose() {
    if (!picker || !chooser) return;
    picker.multiple = chooser === 'selectMultiple';
    picker.click();
  }
  function cancelChooser() {
    cancelSend?.();
    chooser = null;
    sending = null;
    send({ type: 'filecancel' });
  }
  async function picked() {
    const list = [...(picker?.files ?? [])].slice(0, chooser === 'selectSingle' ? 1 : 20);
    if (picker) picker.value = '';
    if (!list.length || !chooser) return;
    let cancelled = false;
    cancelSend = () => { cancelled = true; };
    try {
      const paths: string[] = [];
      for (const [i, file] of list.entries()) {
        sending = { name: file.name, fraction: i / list.length };
        const job = upload(file, (f) => { if (sending) sending = { name: file.name, fraction: (i + f) / list.length }; });
        cancelSend = () => { cancelled = true; job.cancel(); };
        paths.push((await job.done).path);
      }
      if (!cancelled) send({ type: 'files', paths });
    } catch (e) {
      if (!cancelled) notice(`Could not send the file: ${String((e as Error).message ?? e)}`);
    } finally {
      cancelSend = null;
      sending = null;
    }
  }

  const favorite = $derived(lists.favorites.some((i) => i.url === page.url));
  const queued = $derived(lists.toread.some((i) => i.url === page.url));
  const listable = $derived(/^https?:\/\//.test(page.url));

  const pageContext = $derived(discussContext(page.url, page.title));
  const canDiscuss = $derived(!!app.session && status === 'ready' && !page.loading && !!pageContext);

  // Follow the page's address unless the owner is typing one.
  $effect(() => {
    const u = shown(page.url);
    if (!editing) address = u;
  });

  const send = (m: Record<string, unknown>) => {
    if (ws?.readyState === WebSocket.OPEN) ws.send(JSON.stringify(m));
  };
  const nav = (action: string, url?: string) => send({ type: 'nav', action, url });
  function openDestination() {
    if (!pendingDestination) return;
    nav('goto', pendingDestination);
    pendingDestination = '';
  }

  function go() {
    const t = address.trim();
    if (!t) return;
    nav('goto', t);
    editing = false;
    addr?.blur();
    sink?.focus({ preventScroll: true });
  }

  function togglePoint() {
    pointing = !pointing;
    if (pointing) sink?.blur();
  }

  function discussPage() {
    if (!canDiscuss || !pageContext) return;
    keepContext(app.session, 'Web page', pageContext);
    notice(app.narrow ? 'Page attached. Go back to the chat to write your comment.' : 'Page attached to your draft.');
    if (!app.narrow) chat.focus?.();
  }

  function inspect(e: PointerEvent) {
    if (pendingPoint) return;
    const n = drawn;
    if (!n || status !== 'ready') return;
    const id = ++pointId;
    pendingPoint = { id, n, session: app.session };
    send({ type: 'point', id, n, ...point(e) });
    pointTimer = setTimeout(() => {
      pendingPoint = null;
      notice('Point timed out. Try again.');
    }, 3000);
  }

  /** Only crop the actual drawn frame, with matching geometry. Never reload to create a substitute. */
  function crop(pin: Pin) {
    if (!canvas || pin.viewport.w !== frameSize.w || pin.viewport.h !== frameSize.h) return null;
    const kx = canvas.width / frameSize.w, ky = canvas.height / frameSize.h;
    if (!(kx > 0 && ky > 0) || Math.abs(kx - ky) > 0.02) return null;
    const { x, y, w, h } = pin.rect;
    const l = Math.max(0, Math.floor(x * kx)), t = Math.max(0, Math.floor(y * ky));
    const r = Math.min(canvas.width, Math.ceil((x + w) * kx)), b = Math.min(canvas.height, Math.ceil((y + h) * ky));
    if (r <= l || b <= t || (r - l) * (b - t) > 4_000_000) return null;
    const out = document.createElement('canvas');
    out.width = r - l;
    out.height = b - t;
    const ctx = out.getContext('2d');
    if (!ctx) return null;
    ctx.drawImage(canvas, l, t, out.width, out.height, 0, 0, out.width, out.height);
    const image = out.toDataURL('image/png');
    return image.length <= (MAX_PIN_IMAGE * 4) / 3 + 32 ? image : null;
  }

  function gotPoint(m: Record<string, any>) {
    const p = pendingPoint;
    if (!p || m.id !== p.id) return;
    pendingPoint = null;
    clearTimeout(pointTimer);
    if (p.session !== app.session) return;
    if (typeof m.error === 'string') return notice(m.error);
    const pin = readPin({ zen: 'preview', type: 'pin', pin: m.pin });
    if (!pin) return notice('No element at that point.');
    if (m.crop === true && m.n === drawn && p.n === drawn) pin.image = crop(pin);
    const image = pin.image;
    if (typeof m.origin !== 'string') return;
    addBrowserPin(pin, m.origin, image ? async () => {
      pin.saved = { path: (await savePinImage(image, `browser-${Date.now()}.png`)).path };
    } : undefined);
  }

  // ---- the lists ----

  async function loadLists() {
    try {
      lists = await browserLists.get();
    } catch (e) {
      notice(`lists: ${(e as Error).message}`);
    }
  }
  async function change(list: 'favorites' | 'toread', action: 'add' | 'remove', url: string, title = '') {
    try {
      lists = await browserLists.change(list, action, url, title);
    } catch (e) {
      notice(`lists: ${(e as Error).message}`);
    }
  }
  const toggle = (list: 'favorites' | 'toread') => {
    if (!listable) return notice('Only web pages go in the lists');
    const on = list === 'favorites' ? favorite : queued;
    void change(list, on ? 'remove' : 'add', page.url, page.title);
  };
  function open(i: BrowserItem) {
    nav('goto', i.url);
    menu = false;
  }

  // ---- the stream ----

  const ratio = () => Math.min(2, Math.max(1, window.devicePixelRatio || 1));
  let sentView = '';
  let viewTimer: ReturnType<typeof setTimeout> | undefined;
  function sendView() {
    clearTimeout(viewTimer);
    viewTimer = setTimeout(() => {
      if (boxWidth < 100 || boxHeight < 100) return;
      const m = { type: 'view', w: Math.floor(boxWidth), h: Math.floor(boxHeight), dpr: ratio() };
      const key = JSON.stringify(m);
      if (key === sentView) return;
      sentView = key;
      send(m);
    }, 120);
  }
  $effect(() => {
    void boxWidth, boxHeight;
    sendView();
  });

  async function draw(sock: WebSocket, n: number, w: number, h: number, jpeg: Uint8Array) {
    try {
      const bitmap = await createImageBitmap(new Blob([jpeg as BlobPart], { type: 'image/jpeg' }));
      if (canvas && ws === sock && n >= drawn) {
        if (canvas.width !== bitmap.width) canvas.width = bitmap.width;
        if (canvas.height !== bitmap.height) canvas.height = bitmap.height;
        canvas.getContext('2d', { alpha: false, desynchronized: true })?.drawImage(bitmap, 0, 0);
        frameSize = { w, h };
        canvas.dataset.frames = String(n);
        drawn = n;
      }
      bitmap.close();
    } finally {
      if (ws === sock) send({ type: 'ack', n });
    }
  }

  let alive = true;
  let retry: ReturnType<typeof setTimeout> | undefined;
  function connect() {
    if (!alive) return;
    const sock = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/browser/ws`);
    ws = sock;
    sock.binaryType = 'arraybuffer';
    sock.onopen = () => {
      sentView = '';
      sendView();
    };
    sock.onmessage = (e) => {
      if (typeof e.data !== 'string') {
        const f = decodeFrame(e.data as ArrayBuffer);
        if (f) {
          status = 'ready';
          openDestination();
          void draw(sock, f.head.n, f.head.w, f.head.h, f.jpeg);
        }
        return;
      }
      let m: Record<string, any>;
      try {
        m = JSON.parse(e.data);
      } catch {
        return;
      }
      if (m.type === 'state') page = { url: String(m.url ?? ''), title: String(m.title ?? ''), loading: m.loading === true, back: m.back === true, forward: m.forward === true };
      else if (m.type === 'status') {
        status = m.state === 'ready' ? 'ready' : m.state === 'offline' ? 'offline' : 'connecting';
        if (status === 'ready') openDestination();
      }
      else if (m.type === 'point') gotPoint(m);
      else if (m.type === 'download') gotDownload(m);
      else if (m.type === 'filechooser') gotChooser(m.mode);
      else if (m.type === 'editable' && touching && !pointing) {
        if (m.on) sink?.focus({ preventScroll: true });
        else sink?.blur();
      }
    };
    sock.onclose = () => {
      if (ws === sock) ws = null;
      drawn = 0;
      pendingPoint = null;
      clearTimeout(pointTimer);
      chooser = null;
      status = 'connecting';
      if (alive) retry = setTimeout(connect, 1500);
    };
  }

  // ---- the mouse, the wheel, touch ----

  const point = (e: { clientX: number; clientY: number }) => {
    const r = canvas!.getBoundingClientRect();
    return { x: ((e.clientX - r.left) * frameSize.w) / (r.width || 1), y: ((e.clientY - r.top) * frameSize.h) / (r.height || 1) };
  };
  const BUTTON = [1, 2, 3]; // DOM left, middle, right → the server's
  let lastMove = 0;
  let touch: number | null = null;

  function pdown(e: PointerEvent) {
    if (!frameSize.w) return;
    if (pointing) {
      if (e.button !== 0) return;
      e.preventDefault();
      canvas!.setPointerCapture(e.pointerId);
      gesture = { id: e.pointerId, x: e.clientX, y: e.clientY };
      return;
    }
    if (e.pointerType !== 'mouse') {
      if (touch !== null) return;
      touching = true;
      touch = e.pointerId;
      send({ type: 'touch', kind: 'start', ...point(e) });
      canvas!.setPointerCapture(e.pointerId);
      return;
    }
    touching = false;
    e.preventDefault();
    canvas!.setPointerCapture(e.pointerId);
    sink?.focus({ preventScroll: true });
    send({ type: 'mouse', kind: 'down', ...point(e), button: BUTTON[e.button] ?? 0, buttons: e.buttons, clicks: e.detail || 1, mods: modsOf(e) });
  }
  function pmove(e: PointerEvent) {
    if (pointing) return;
    if (e.pointerType !== 'mouse') {
      if (touch === e.pointerId) send({ type: 'touch', kind: 'move', ...point(e) });
      return;
    }
    const now = performance.now();
    if (now - lastMove < 30) return;
    lastMove = now;
    send({ type: 'mouse', kind: 'move', ...point(e), button: e.buttons & 1 ? 1 : e.buttons & 2 ? 3 : e.buttons & 4 ? 2 : 0, buttons: e.buttons, mods: modsOf(e) });
  }
  function pup(e: PointerEvent) {
    if (pointing) {
      if (gesture?.id === e.pointerId && Math.hypot(e.clientX - gesture.x, e.clientY - gesture.y) < 8) inspect(e);
      gesture = null;
      return;
    }
    if (e.pointerType !== 'mouse') {
      if (touch === e.pointerId) {
        send({ type: 'touch', kind: 'end' });
        touch = null;
      }
      return;
    }
    send({ type: 'mouse', kind: 'up', ...point(e), button: BUTTON[e.button] ?? 0, buttons: e.buttons, clicks: e.detail || 1, mods: modsOf(e) });
  }
  function wheel(e: WheelEvent) {
    e.preventDefault();
    if (!frameSize.w) return;
    send({ type: 'wheel', ...point(e), dx: wheelPixels(e.deltaX, e.deltaMode, boxHeight), dy: wheelPixels(e.deltaY, e.deltaMode, boxHeight), mods: modsOf(e) });
  }

  // ---- keys and text, through the hidden textarea ----

  /** Chords the page gets (editing); every other Ctrl/Cmd chord stays zen's (Ctrl+K, Ctrl+\…). */
  const EDITING = new Set(['a', 'c', 'x', 'z', 'y']);
  let composing = false;
  function key(e: KeyboardEvent, kind: 'down' | 'up') {
    if (e.isComposing || composing || MODIFIER_KEYS.has(e.key)) return;
    const chord = e.ctrlKey || e.metaKey;
    const k = e.key.toLowerCase();
    if (chord && k === 'v') return; // the paste event carries the text
    if (chord && !EDITING.has(k)) return;
    e.preventDefault();
    send({ type: 'key', kind, key: e.key, code: e.code, mods: modsOf(e) });
  }
  function typed() {
    if (composing || !sink?.value) return;
    send({ type: 'text', text: sink.value });
    sink.value = '';
  }
  function beforeInput(e: InputEvent) {
    // A phone keyboard's backspace arrives as an edit, not as a key.
    if (e.inputType === 'deleteContentBackward') {
      e.preventDefault();
      for (const kind of ['down', 'up']) send({ type: 'key', kind, key: 'Backspace', code: 'Backspace', mods: 0 });
    }
  }
  function paste(e: ClipboardEvent) {
    const text = e.clipboardData?.getData('text/plain');
    e.preventDefault();
    if (text) send({ type: 'text', text });
  }

  registerCommands('browser', () => [
    { id: 'browser-reload', title: page.loading ? 'Stop loading' : 'Reload', icon: 'reload', key: 'r', ring: 0, run: () => nav(page.loading ? 'stop' : 'reload') },
    { id: 'browser-address', title: 'Change address', icon: 'search', key: 'l', ring: 1, run: () => { addr?.focus(); addr?.select(); } },
    { id: 'browser-favorite', title: favorite ? 'Remove from Favorites' : 'Add to Favorites', icon: 'star', key: 'f', ring: 2, enabled: () => listable, run: () => toggle('favorites') },
    { id: 'browser-toread', title: queued ? 'Remove from To read' : 'Add to To read', icon: 'list', key: 't', ring: 3, enabled: () => listable, run: () => toggle('toread') },
    { id: 'browser-lists', title: 'Favorites and To read', icon: 'files', key: 'o', ring: 4, run: () => { menu = !menu; if (menu) void loadLists(); } },
    { id: 'browser-back', title: 'Back', icon: 'prev', key: 'b', ring: 5, enabled: () => page.back, run: () => nav('back') },
    { id: 'browser-point', title: pointing ? 'Stop pointing' : 'Point at an element', icon: 'hand', key: 'p', enabled: () => listable && status === 'ready' && !!drawn, run: togglePoint },
    { id: 'browser-discuss', title: 'Discuss page', icon: 'chat', enabled: () => canDiscuss, run: discussPage },
    { id: 'browser-forward', title: 'Forward', icon: 'next', key: 'n', enabled: () => page.forward, run: () => nav('forward') },
  ]);

  onMount(() => {
    void loadLists();
    connect();
    const reclaimView = () => {
      if (document.hidden) return;
      sentView = '';
      sendView();
    };
    document.addEventListener('visibilitychange', reclaimView);
    window.addEventListener('focus', reclaimView);
    return () => {
      document.removeEventListener('visibilitychange', reclaimView);
      window.removeEventListener('focus', reclaimView);
      alive = false;
      clearTimeout(retry);
      clearTimeout(viewTimer);
      clearTimeout(pointTimer);
      pendingPoint = null;
      for (const t of gone.values()) clearTimeout(t);
      ws?.close();
    };
  });
</script>

{#snippet group(title: string, key: 'favorites' | 'toread', items: BrowserItem[], empty: string)}
  <h3 class="br-h">{title}</h3>
  {#if !items.length}
    <p class="dim br-note">{empty}</p>
  {:else}
    <ul class="br-items" aria-label={title}>
      {#each items as i (i.url)}
        <li class="br-row">
          <button type="button" class="br-pick" onclick={() => open(i)} title={i.url}>
            <span class="br-name">{i.title || i.url}</span><span class="dim br-url">{i.url.replace(/^https?:\/\//, '')}</span>
          </button>
          <button type="button" class="dim br-act" onclick={() => change(key, 'remove', i.url)} title={key === 'toread' ? 'read: remove' : 'remove'} aria-label="remove {i.title || i.url}">✕</button>
        </li>
      {/each}
    </ul>
  {/if}
{/snippet}

<!-- svelte-ignore a11y_no_static_element_interactions -->
<div class="br" onkeydown={(e) => { if (e.key === 'Escape' && menu) { menu = false; e.stopPropagation(); } }}>
  <form class="br-bar" onsubmit={(e) => { e.preventDefault(); go(); }}>
    <button type="button" class="dim" onclick={() => nav('back')} disabled={!page.back} aria-label="Browser back" title="Back (b)">←</button>
    <button type="button" class="dim" onclick={() => nav('forward')} disabled={!page.forward} aria-label="Browser forward" title="Forward (n)">→</button>
    <button type="button" class="dim" onclick={() => nav(page.loading ? 'stop' : 'reload')} aria-label={page.loading ? 'stop loading' : 'reload page'} title={page.loading ? 'Stop (r)' : 'Reload (r)'}>{page.loading ? '✕' : '↻'}</button>
    <input class="br-addr" bind:this={addr} bind:value={address} onfocus={() => (editing = true)} onblur={() => { editing = false; address = shown(page.url); }} onkeydown={(e) => { if (e.key === 'Escape') (e.currentTarget as HTMLInputElement).blur(); }} placeholder="Search or type a web address" aria-label="browser address" title={page.title} spellcheck="false" autocapitalize="off" autocomplete="off" />
    <button type="submit" class="dim">Go</button>
    <button type="button" class="br-point" class:on={pointing} aria-pressed={pointing} onclick={togglePoint} disabled={!listable || status !== 'ready' || !drawn} title="Pick an element without clicking the page (p)">Point</button>
    <button type="button" class="br-discuss" onclick={discussPage} disabled={!canDiscuss} aria-label="Discuss page" title={app.session ? 'Discuss page: attach its link to the chat draft' : 'Open a chat to discuss this page'}>Discuss</button>
    <button type="button" class="br-star" class:on={favorite} onclick={() => toggle('favorites')} disabled={!listable} aria-pressed={favorite} aria-label="favorite" title={favorite ? 'In Favorites: remove (f)' : 'Add to Favorites (f)'}>{favorite ? '★' : '☆'}</button>
    <button type="button" class="br-read" class:on={queued} onclick={() => toggle('toread')} disabled={!listable} aria-pressed={queued} title={queued ? 'In To read: remove (t)' : 'Add to To read (t)'}>{queued ? '✓ To read' : '+ To read'}</button>
    <button type="button" class="br-lists" class:on={menu} onclick={() => { menu = !menu; if (menu) void loadLists(); }} aria-expanded={menu} aria-label="lists" title="Favorites and To read (o)">Lists ▾</button>
  </form>
  <div class="br-box" bind:clientWidth={boxWidth} bind:clientHeight={boxHeight}>
    {#if menu}
      <div class="br-drop" role="region" aria-label="favorites and to read">
        {@render group('Favorites', 'favorites', lists.favorites, 'No favorites yet: ☆ on a page adds it.')}
        {@render group('To read', 'toread', lists.toread, 'Nothing to read: + To read on a page saves it for later.')}
      </div>
    {/if}
    <div class="br-view" class:loading={page.loading}>
      <canvas
        bind:this={canvas}
        class="br-canvas"
        class:pointing
        aria-label="browser page"
        style:width={frameSize.w ? `${frameSize.w}px` : null}
        style:height={frameSize.h ? `${frameSize.h}px` : null}
        onpointerdown={pdown}
        onpointermove={pmove}
        onpointerup={pup}
        onpointercancel={(e) => { if (touch === e.pointerId) { send({ type: 'touch', kind: 'cancel' }); touch = null; } gesture = null; }}
        onwheel={wheel}
        oncontextmenu={(e) => e.preventDefault()}
      ></canvas>
      <textarea
        bind:this={sink}
        class="br-sink"
        aria-label="browser keyboard"
        autocapitalize="off"
        autocomplete="off"
        spellcheck="false"
        onkeydown={(e) => key(e, 'down')}
        onkeyup={(e) => key(e, 'up')}
        oninput={typed}
        onbeforeinput={beforeInput}
        oncompositionstart={() => (composing = true)}
        oncompositionend={(e) => { composing = false; if (e.data && sink) { sink.value = ''; send({ type: 'text', text: e.data }); } }}
        onpaste={paste}
      ></textarea>
    </div>
    {#if downloads.length || chooser || sending}
      <div class="br-toasts">
        {#each downloads as d (d.guid)}
          <div class="br-toast" role="status" aria-label="download">
            <span class="br-msg">{#if d.state === 'completed'}Saved to {d.shown ?? d.path ?? d.name}{:else if d.state === 'canceled'}Download of {d.name} canceled{:else}Downloading {d.name}…{percent(d)}{/if}</span>
            {#if d.state === 'completed' && d.path && d.shown?.startsWith('~/')}
              <button type="button" class="br-link" onclick={() => openFile(d.path!)}>Open</button>
            {/if}
            <button type="button" class="dim br-act" onclick={() => dismiss(d.guid)} aria-label="dismiss download" title="Dismiss">✕</button>
          </div>
        {/each}
        {#if sending}
          <div class="br-toast" role="status" aria-label="upload">
            <span class="br-msg">Uploading {sending.name}… {Math.floor(sending.fraction * 100)}%</span>
            <button type="button" class="br-link" onclick={cancelChooser}>Cancel</button>
          </div>
        {:else if chooser}
          <div class="br-toast" role="region" aria-label="file chooser">
            <span class="br-msg">This page wants {chooser === 'selectMultiple' ? 'files' : 'a file'}</span>
            <button type="button" class="br-link" onclick={choose}>{chooser === 'selectMultiple' ? 'Choose files' : 'Choose file'}</button>
            <button type="button" class="br-link" onclick={cancelChooser}>Cancel</button>
          </div>
        {/if}
      </div>
    {/if}
    <input bind:this={picker} type="file" class="br-picker" aria-label="file to send to the page" tabindex="-1" onchange={picked} />
    {#if status !== 'ready'}
      <div class="br-status" role="status">
        {#if status === 'offline'}
          <p>The VM browser isn't running.</p>
          <p class="dim">It is the user unit <code>zen-browser</code> (<code>journalctl --user -u zen-browser</code>); this view reconnects by itself.</p>
        {:else}
          <p class="dim">Connecting to the browser…</p>
        {/if}
      </div>
    {/if}
  </div>
</div>

<style>
  .br { height: 100%; display: flex; flex-direction: column; min-height: 0; }
  .br-bar { display: flex; gap: 6px; align-items: center; padding: 8px 10px; border-bottom: 1px solid var(--faint); flex: none; font-size: 13px; }
  @media (max-width: 600px) { .br-bar { flex-wrap: wrap; } }
  .br-canvas.pointing { cursor: crosshair; }
  .br-bar button:disabled { opacity: 0.4; cursor: default; }
  .br-addr { flex: 1; min-width: 6em; font: inherit; font-family: var(--mono); font-size: 12.5px; padding: 3px 8px; border: 1px solid var(--faint); border-radius: 6px; background: var(--paper); color: var(--ink); }
  .br-star { font-size: 16px; line-height: 1; padding: 0 4px; color: var(--dim); }
  .br-star.on { color: var(--accent); }
  .br-read, .br-lists, .br-point, .br-discuss { padding: 2px 10px; border-radius: 6px; border: 1px solid var(--faint); color: var(--dim); white-space: nowrap; flex: none; }
  .br-read.on, .br-point.on { color: var(--paper); background: var(--accent); border-color: var(--accent); }
  .br-lists.on { background: color-mix(in srgb, var(--faint) 45%, transparent); }
  .br-box { position: relative; flex: 1; min-height: 0; overflow: hidden; background: color-mix(in srgb, var(--faint) 25%, transparent); }
  .br-view { position: absolute; inset: 0; overflow: hidden; }
  .br-canvas { display: block; background: white; touch-action: none; user-select: none; outline: 0; }
  /* The key sink sits inside the view, invisible: focusing it never scrolls or shows a caret. */
  .br-sink { position: absolute; left: 0; top: 0; width: 1px; height: 1px; opacity: 0; padding: 0; border: 0; resize: none; pointer-events: none; font-size: 16px; }
  .br-status { position: absolute; inset: 0; display: grid; place-content: center; text-align: center; padding: 16px; background: color-mix(in srgb, var(--paper) 80%, transparent); font-size: 13.5px; }
  .br-status p { margin: 4px 0; }
  .br-toasts { position: absolute; z-index: 4; left: 8px; right: 8px; top: 8px; display: flex; flex-direction: column; gap: 4px; pointer-events: none; }
  .br-toast { pointer-events: auto; display: flex; align-items: center; gap: 8px; padding: 4px 6px 4px 10px; background: var(--paper); border: 1px solid var(--faint); border-radius: 8px; box-shadow: 0 4px 16px rgba(0, 0, 0, 0.12); font-size: 13px; }
  .br-msg { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .br-link { flex: none; padding: 2px 8px; border-radius: 6px; border: 1px solid var(--faint); color: var(--ink); }
  .br-picker { position: absolute; left: 0; top: 0; width: 1px; height: 1px; opacity: 0; pointer-events: none; }
  .br-drop { position: absolute; z-index: 5; left: 8px; right: 8px; top: 0; max-height: 75%; overflow: auto; background: var(--paper); border: 1px solid var(--faint); border-radius: 8px; box-shadow: 0 6px 24px rgba(0, 0, 0, 0.12); padding: 4px; }
  .br-h { margin: 6px 8px 2px; font-size: 11px; font-weight: 650; letter-spacing: 0.04em; text-transform: uppercase; color: var(--dim); }
  .br-note { margin: 0; padding: 6px 8px; font-size: 13px; }
  .br-items { list-style: none; margin: 0; padding: 0; }
  .br-row { display: flex; align-items: center; gap: 2px; border-radius: 6px; }
  .br-row:hover { background: color-mix(in srgb, var(--faint) 45%, transparent); }
  .br-pick { flex: 1; min-width: 0; display: flex; align-items: baseline; gap: 8px; padding: 6px 8px; text-align: left; font-size: 13px; }
  .br-name { font-weight: 600; flex: none; max-width: 55%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .br-url { font-family: var(--mono); font-size: 11.5px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; min-width: 0; }
  .br-act { padding: 4px 8px; border-radius: 6px; }
  .br-act:hover { color: var(--ink); }
</style>
