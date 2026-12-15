// The Browser tab's server side: the page of the VM browser (`browser-launch.ts`, Chromium on
// 127.0.0.1:`CDP_PORT`) streamed to the owner's panel, and the owner's input sent back, plus the
// Favorites and To-read lists.
//
// - `/browser/ws` (a WebSocket, `websocket.ts`): attaches over the DevTools protocol (Node's own
//   WebSocket, as shot.ts does) to the one page the view shows, starts `Page.startScreencast` and
//   sends each JPEG as a binary message (4-byte header length, JSON header, JPEG). Chromium is acknowledged locally; each
//   viewer has a bounded window of unacknowledged frames and resumes with only the newest frame.
//   The viewport follows the panel (`Emulation.setDeviceMetricsOverride`, the CSS size of the last active panel; the fast motion
//   stream is refined with a device-resolution viewport capture when the page settles). State (url, title, loading, back/forward) is sent as it changes.
// - One tab: the view shows one page. A new page (a popup, `target=_blank`, the agent opening one)
//   takes the view and the other pages are closed; with none left, a blank one opens. A popup that
//   can reach its opener (`window.open`: the sign-in windows of Google, GitHub…, which post back to
//   `window.opener`) keeps the opener open, only not shown; when the popup closes the view returns to it.
// - Agent pages: a page created with exactly the URL `about:blank#zen-agent` (`isAgentUrl`: the whole URL, never
//   a fragment on some site, which a site or the owner could make) and no opener is the agent's own, hidden one, for long or bulk automation that shares the
//   profile and logins. The Hub never shows, closes or counts it (not in `pick`, `show` or `openers`) and keeps
//   ignoring it after it navigates away, until it is destroyed. Chromium reports the marker URL in
//   `Target.targetCreated` and `getTargets` (the title fills in later), so it is seen at creation; a page that
//   changes to the marker before it was ever shown (and opened no page) is moved to the agent set. A popup
//   opened from an agent page (`openerId` is an agent id: a sign-in, `target=_blank`) is an agent page too, so it
//   never takes the view or closes the owner's page; it is registered like the others. The ids are kept in
//   `DIR/agent-pages.json` so a reconnect (the page has navigated, no marker left) still knows them. The Hub is
//   connected only while a panel is open (it lets go 10 s after the last), so a page the agent makes and
//   navigates while nobody is looking can't be marked by the Hub: **the agent registers its own page**, adding the
//   `targetId` that `/json/new` (or `Target.createTarget`) returns to that file right after creating it, and
//   connect() restores it. Every Hub write merges with what is on disk (`changeAgentIds`: read-modify-write
//   under a lock, atomic rename), so an id the agent added is never lost; ids are dropped only when the page is
//   destroyed while connected, or at connect for ids that are no longer targets. Only registered ids and the exact
//   marker (or a popup of an agent page) are hidden at connect: a page that merely has the fragment `#zen-agent`
//   is the owner's. The agent makes one with `curl -X PUT 'http://127.0.0.1:19222/json/new?about:blank%23zen-agent'`
//   and takes it with `browser_tabs` select, or inside `browser_run_code_unsafe` with a CDP
//   `Target.createTarget {url: 'about:blank#zen-agent', background: true}` (README.md, skill web/cobrowse).
// - Input: mouse, wheel, keys (`keyParams`), pasted or typed text (`Input.insertText`), and the
//   address bar (`resolveUrl`: a web address, localhost, or a DuckDuckGo search; never `file:`,
//   `javascript:` or other schemes). Every field from the page is checked and bounded.
// - The agent drives the same browser through Playwright's MCP on the DevTools port (README.md), so
//   it sees what the owner sees. The port is loopback only and never passed through the gateway.
// - Downloads land in `~/Downloads`. While a panel is connected the Hub sets
//   `Browser.setDownloadBehavior {allowAndName}`: Chromium writes each download as `<guid>` into a private
//   staging folder (`DIR/downloads`), and on completion the Hub moves it to `~/Downloads` under its
//   cleaned name, `name (1).ext` on a clash, never overwriting (`placeDownload`). Chromium's own path
//   (`behavior: default`) can't be trusted: a signed-in profile syncs "Ask where to save each file",
//   which a headless browser can't show, so every download was canceled. Every panel hears
//   `{type:'download', guid, name, state, received, total, path?, shown?}` (progress about 4 a second,
//   the end always).
// - Files for a page: a page's `<input type=file>` click would hang headless, so each page session turns on
//   `Page.setInterceptFileChooserDialog`. The chooser (session, input node, single or multiple) is
//   remembered as pending and the panels hear `{type:'filechooser', mode}`; the owner's panel then shows a
//   picker of this machine's files (the Files view's listing) and answers `{type:'files', paths}`; "From this
//   device…" instead uploads the owner's own file to `~/inbox` (POST /api/upload, uploads.ts) and sends that path.
//   Only a pending chooser of the shown page takes them, and each path must be a regular file inside the real
//   home folder that the Files view may read (`attachPaths`: home.ts `resolve`, symlinks followed, secrets
//   denied; at most 20, one for a single input), then `DOM.setFileInputFiles` fills the
//   input. Cancel, use, navigation or another page clear the chooser (`mode: null` to the panels).
// - Lists: `lists.json` in `DIR` (`~/.zenbot/browser`, not the vault): favorites and to-read, each
//   `{url, title, added}`, changed by small JSON routes (writes need `X-Zen-Web: 1`, main.ts).
//
// Security: the socket needs the proxy's login header and the page's own `Origin` (a page on another
// site can't open it); the DevTools port itself is never reachable from the page.

import { constants as fsConstants, promises as fs } from 'node:fs';
import type { IncomingMessage } from 'node:http';
import path from 'node:path';
import type { Duplex } from 'node:stream';
import { HttpError, locked, readText, writeAtomic } from './files.ts';
import { denied, HOME, resolve } from './home.ts';
import { cleanName } from './uploads.ts';
import { sameOrigin } from './zen.ts';
import { accept, type Conn } from './websocket.ts';

export { CDP_PORT, DIR, DOWNLOADS } from './browser-config.ts';
import { CDP_PORT, DIR, DOWNLOADS } from './browser-config.ts';
export const SOCKET = '/browser/ws';
const SEARCH = 'https://duckduckgo.com/?q=';

// ---- addresses ----

/** What the address bar sends: a web address, `localhost:3000`, or words to search; null for anything else (`file:`, `javascript:`…). */
export function resolveUrl(input: unknown): string | null {
  if (typeof input !== 'string') return null;
  const t = input.trim();
  if (!t || t.length > 2000 || /[\u0000-\u001f]/.test(t)) return null;
  if (/^about:blank$/i.test(t)) return 'about:blank';
  if (/^https?:\/\//i.test(t)) {
    try {
      return new URL(t).href;
    } catch {
      return null;
    }
  }
  // Another scheme (`javascript:x`, `file:///`, `data:`…) is refused; `host:port` is not one.
  if (/^[a-z][a-z0-9+.-]*:/i.test(t) && !/^[^\s/?#:]+:\d+([/?#]|$)/.test(t)) return null;
  const host = /^(\[[0-9a-f:.]+\]|[^\s/?#:]+)(:\d+)?([/?#]\S*)?$/i.exec(t);
  const name = host?.[1] ?? '';
  const local = /^(localhost|\[[0-9a-f:.]+\]|\d{1,3}(\.\d{1,3}){3}|[^.]+\.(local|localhost|internal))$/i.test(name);
  if (host && (local || /^[^.\s]+(\.[^.\s]+)+$/.test(name) || (host[2] && /^[\w-]+$/.test(name)))) {
    const href = `${local || host[2] && !name.includes('.') ? 'http' : 'https'}://${t}`;
    try {
      return new URL(href).href;
    } catch {
      return null;
    }
  }
  return SEARCH + encodeURIComponent(t).replace(/%20/g, '+');
}

/** A list entry's address: http(s) only, bounded. */
const listUrl = (v: unknown): string | null => {
  if (typeof v !== 'string' || v.length > 2000 || !/^https?:\/\//i.test(v)) return null;
  try {
    return new URL(v).href;
  } catch {
    return null;
  }
};

// ---- downloads and uploads ----

/** Where Chromium writes downloads (named by guid) before they are moved into `DOWNLOADS`; private. */
export const STAGING = path.join(DIR, 'downloads');

/**
 * Moves a finished download from staging into `dir` as `name` (cleaned like an upload), or `name (1).ext`,
 * `name (2).ext`… when taken: a hard link never replaces a file, then the staged one is removed
 * (a copy when the two folders are on different disks). Returns the final path.
 */
export async function placeDownload(staged: string, rawName: unknown, dir = DOWNLOADS): Promise<string> {
  const name = cleanName(rawName) ?? 'download';
  const ext = path.extname(name);
  const stem = name.slice(0, name.length - ext.length) || 'download';
  await fs.mkdir(dir, { recursive: true });
  for (let i = 0; i < 1000; i++) {
    const full = path.join(dir, i ? `${stem} (${i})${ext}` : name);
    try {
      await fs.link(staged, full);
    } catch (e) {
      const code = (e as NodeJS.ErrnoException).code;
      if (code === 'EEXIST') continue;
      if (code !== 'EXDEV' && code !== 'EPERM') throw e;
      try {
        await fs.copyFile(staged, full, fsConstants.COPYFILE_EXCL);
      } catch (e2) {
        if ((e2 as NodeJS.ErrnoException).code === 'EEXIST') continue;
        throw e2;
      }
    }
    await fs.rm(staged, { force: true });
    return full;
  }
  throw new Error('too many downloads with that name');
}

/** `~/Downloads/x` for a path inside home, the full path otherwise. */
export const shownPath = (full: string, home = HOME) => (full.startsWith(home + path.sep) ? `~/${path.relative(home, full)}` : full);

export const MAX_ATTACH_FILES = 20;

/**
 * The real paths of files the panel's VM picker offers to a page's file input, or null when any is wrong:
 * not a list of 1..`max` absolute strings, or a path that is not a regular file inside the real home folder
 * and readable by the Files view's rules (`resolve` in home.ts: symlinks followed and checked again,
 * zen's token and database, the browser profile, ssh/gpg/cloud credentials denied).
 */
export async function attachPaths(raw: unknown, max = MAX_ATTACH_FILES): Promise<string[] | null> {
  if (!Array.isArray(raw) || !raw.length || raw.length > max) return null;
  try {
    const root = await fs.realpath(HOME);
    const out: string[] = [];
    for (const p of raw) {
      if (typeof p !== 'string' || !path.isAbsolute(p) || p.includes('\0')) return null;
      const real = await resolve(p);
      if (!real.startsWith(root + path.sep) || denied(real) || !(await fs.stat(real)).isFile()) return null;
      out.push(real);
    }
    return out;
  } catch {
    return null;
  }
}

// ---- the agent's hidden pages ----

/** The marker: a page opened at exactly `about:blank#zen-agent` is the agent's own, never shown. No other URL counts. */
export const isAgentUrl = (url: unknown): boolean => url === 'about:blank#zen-agent';

/**
 * A page of the agent's: the marker URL with no opener (a site's `window.open` can't hide a popup this way), or a
 * popup whose opener is one of `agents` (a sign-in or `target=_blank` from an agent page must not take the view).
 */
const isAgentTarget = (t: any, agents: { has(id: string): boolean }) =>
  typeof t?.openerId === 'string' ? agents.has(t.openerId) : isAgentUrl(t?.url);

const agentFile = (dir: string) => path.join(dir, 'agent-pages.json');
/** A target id is hex (32 chars today); anything else in the file is ignored. */
const AGENT_ID = /^[A-F0-9]{16,64}$/i;
const MAX_AGENT_IDS = 200;
const MAX_AGENT_FILE = 64 * 1024; // 200 ids are about 8 KB; a bigger file is not ours

/** The agent page ids last saved; a missing or broken file reads as none. */
export async function readAgentIds(dir = DIR): Promise<string[]> {
  try {
    if ((await fs.stat(agentFile(dir))).size > MAX_AGENT_FILE) return [];
    const v = JSON.parse((await readText(agentFile(dir))) ?? '[]');
    return Array.isArray(v) ? v.filter((i): i is string => typeof i === 'string' && AGENT_ID.test(i)).slice(-MAX_AGENT_IDS) : [];
  } catch {
    return [];
  }
}

/** The ids after a change: what is on disk, plus `add`, minus `drop`, in order, without repeats, the newest 200 (ids that aren't target ids are ignored). Pure. */
export function mergeAgentIds(onDisk: Iterable<string>, add: Iterable<string> = [], drop: Iterable<string> = []): string[] {
  const out = new Set<string>();
  for (const id of onDisk) if (AGENT_ID.test(id)) out.add(id);
  for (const id of add) if (AGENT_ID.test(id)) out.add(id);
  for (const id of drop) out.delete(id);
  return [...out].slice(-MAX_AGENT_IDS);
}

/**
 * Changes the saved ids by read-modify-write (the agent adds its own id to the same file, so the Hub never writes
 * back a stale copy): `add` ids join what is on disk, `drop` ids leave it, everything else stays.
 */
export const changeAgentIds = (change: { add?: Iterable<string>; drop?: Iterable<string> }, dir = DIR) =>
  locked(agentFile(dir), async () => {
    const next = mergeAgentIds(await readAgentIds(dir), change.add, change.drop);
    await writeAtomic(agentFile(dir), JSON.stringify(next) + '\n');
    return next;
  });

/**
 * Splits the browser's targets into the pages the view may show and the agent's: an id saved before, the exact
 * marker URL with no opener, or a popup (at any depth) of an agent page. Any other URL, `#zen-agent` fragments
 * included, is the owner's.
 */
export function splitTargets(targetInfos: any[], known: Iterable<string> = []): { pages: any[]; agents: string[] } {
  const agents = new Set<string>();
  let rest = targetInfos.filter(isPage);
  const saved = new Set(known);
  // Repeated until nothing moves: a popup of a popup of an agent page is listed in any order.
  for (let moved = true; moved; ) {
    moved = false;
    rest = rest.filter((t) => {
      if (!saved.has(t.targetId) && !isAgentTarget(t, agents)) return true;
      agents.add(t.targetId);
      moved = true;
      return false;
    });
  }
  return { pages: rest, agents: [...agents] };
}

// ---- the lists ----

export type Item = { url: string; title: string; added: string };
export type Lists = { favorites: Item[]; toread: Item[] };
const MAX_ITEMS = 500;
const file = (dir: string) => path.join(dir, 'lists.json');

const clean = (v: unknown): Item[] =>
  (Array.isArray(v) ? v : []).flatMap((i: unknown) => {
    const o = i as Record<string, unknown> | null;
    const url = listUrl(o?.url);
    return url ? [{ url, title: typeof o!.title === 'string' ? o!.title.slice(0, 300) : '', added: typeof o!.added === 'string' ? o!.added.slice(0, 40) : '' }] : [];
  }).slice(0, MAX_ITEMS);

export async function readLists(dir = DIR): Promise<Lists> {
  const text = await readText(file(dir));
  let v: Record<string, unknown> = {};
  try {
    v = text ? JSON.parse(text) : {};
  } catch {} // a broken file reads as empty; the next change rewrites it
  return { favorites: clean(v.favorites), toread: clean(v.toread) };
}

/** `{list: 'favorites' | 'toread', action: 'add' | 'remove', url, title?}`: the changed lists. */
export function changeLists(body: unknown, dir = DIR): Promise<Lists> {
  const b = (body ?? {}) as Record<string, unknown>;
  const list = b.list === 'favorites' || b.list === 'toread' ? b.list : null;
  const url = listUrl(b.url);
  if (!list || !url || (b.action !== 'add' && b.action !== 'remove')) throw new HttpError(400, 'bad list change');
  const title = typeof b.title === 'string' ? b.title.replace(/\s+/g, ' ').trim().slice(0, 300) : '';
  return locked(file(dir), async () => {
    const lists = await readLists(dir);
    const items = lists[list];
    const at = items.findIndex((i) => i.url === url);
    if (b.action === 'remove') {
      if (at >= 0) items.splice(at, 1);
    } else if (at >= 0) {
      if (title) items[at].title = title;
    } else {
      if (items.length >= MAX_ITEMS) throw new HttpError(400, `${MAX_ITEMS} at most in a list`);
      items.unshift({ url, title, added: new Date().toISOString() });
    }
    await writeAtomic(file(dir), JSON.stringify(lists, null, 2) + '\n');
    return lists;
  });
}

// ---- keys ----

/** Modifier bits as the DevTools protocol has them: Alt 1, Ctrl 2, Meta 4, Shift 8. */
const NAMED: Record<string, number> = {
  Backspace: 8, Tab: 9, Enter: 13, Escape: 27, ' ': 32, PageUp: 33, PageDown: 34, End: 35, Home: 36,
  ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40, Insert: 45, Delete: 46,
};
const OEM: Record<string, number> = {
  Semicolon: 186, Equal: 187, Comma: 188, Minus: 189, Period: 190, Slash: 191, Backquote: 192,
  BracketLeft: 219, Backslash: 220, BracketRight: 221, Quote: 222,
};
const EDIT: Record<string, string> = { a: 'selectAll', c: 'copy', x: 'cut', z: 'undo', y: 'redo' };

function virtualKey(key: string, code: string): number {
  const k = /^Key([A-Z])$/.exec(code);
  if (k) return k[1].charCodeAt(0);
  const d = /^Digit(\d)$/.exec(code);
  if (d) return 48 + Number(d[1]);
  const f = /^F(\d{1,2})$/.exec(key);
  if (f && Number(f[1]) >= 1 && Number(f[1]) <= 12) return 111 + Number(f[1]);
  return NAMED[key] ?? OEM[code] ?? (key.length === 1 ? key.toUpperCase().charCodeAt(0) : 0);
}

/** The `Input.dispatchKeyEvent` calls for one key event from the page (a printable key types its text). */
export function keyParams(m: Record<string, unknown>): Record<string, unknown>[] {
  const key = typeof m.key === 'string' ? m.key.slice(0, 20) : '';
  const code = typeof m.code === 'string' ? m.code.slice(0, 20) : '';
  const mods = typeof m.mods === 'number' ? m.mods & 15 : 0;
  if (!key || (m.kind !== 'down' && m.kind !== 'up')) return [];
  const base = { key, code, windowsVirtualKeyCode: virtualKey(key, code), modifiers: mods };
  if (m.kind === 'up') return [{ type: 'keyUp', ...base }];
  const chord = (mods & 6) !== 0; // Ctrl or Meta
  const text = key === 'Enter' ? '\r' : [...key].length === 1 && !chord ? key : '';
  if (text) return [{ type: 'keyDown', ...base, text, unmodifiedText: text }];
  const command = chord && key.length === 1 ? EDIT[key.toLowerCase()] : undefined;
  const commands = command === 'undo' && mods & 8 ? ['redo'] : command ? [command] : undefined;
  return [{ type: 'rawKeyDown', ...base, ...(commands ? { commands } : {}) }];
}

const num = (v: unknown, lo: number, hi: number, d = 0) => (typeof v === 'number' && Number.isFinite(v) ? Math.min(hi, Math.max(lo, v)) : d);
const BUTTONS = ['none', 'left', 'middle', 'right', 'back', 'forward'];

/** The `Input.dispatchMouseEvent` for a mouse or wheel message, or null. */
export function mouseParams(m: Record<string, unknown>): Record<string, unknown> | null {
  const x = num(m.x, -1, 20000, NaN), y = num(m.y, -1, 20000, NaN);
  if (Number.isNaN(x) || Number.isNaN(y)) return null;
  const base = { x, y, modifiers: num(m.mods, 0, 15) & 15 };
  if (m.type === 'wheel') return { type: 'mouseWheel', ...base, deltaX: num(m.dx, -5000, 5000), deltaY: num(m.dy, -5000, 5000) };
  const type = m.kind === 'down' ? 'mousePressed' : m.kind === 'up' ? 'mouseReleased' : m.kind === 'move' ? 'mouseMoved' : null;
  if (!type) return null;
  const button = BUTTONS[num(m.button, 0, 5)] ?? 'none';
  return { type, ...base, button: type === 'mouseMoved' ? (m.buttons ? button : 'none') : button, buttons: num(m.buttons, 0, 31) | 0, clickCount: type === 'mouseMoved' ? 0 : Math.round(num(m.clicks, 1, 3, 1)) };
}

// ---- the DevTools connection ----

type Listener = (params: any, sessionId?: string) => void;

class Cdp {
  private ws: WebSocket;
  private id = 0;
  private waiting = new Map<number, { ok: (v: any) => void; fail: (e: Error) => void }>();
  private listeners = new Map<string, Listener[]>();
  onclose: () => void = () => {};

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.onmessage = (m) => {
      let msg: any;
      try {
        msg = JSON.parse(String(m.data));
      } catch {
        return;
      }
      if (msg.id && this.waiting.has(msg.id)) {
        const w = this.waiting.get(msg.id)!;
        this.waiting.delete(msg.id);
        if (msg.error) w.fail(new Error(msg.error.message));
        else w.ok(msg.result);
      } else if (msg.method) {
        for (const l of this.listeners.get(msg.method) ?? []) l(msg.params, msg.sessionId);
      }
    };
    ws.onclose = () => {
      for (const w of this.waiting.values()) w.fail(new Error('browser connection closed'));
      this.waiting.clear();
      this.onclose();
    };
  }

  static async connect(port: number): Promise<Cdp> {
    const res = await fetch(`http://127.0.0.1:${port}/json/version`, { signal: AbortSignal.timeout(3000) });
    const url = String(((await res.json()) as { webSocketDebuggerUrl?: unknown }).webSocketDebuggerUrl ?? '');
    if (!/^ws:\/\/(127\.0\.0\.1|localhost)(:\d+)?\//.test(url)) throw new Error('no DevTools endpoint');
    const ws = new WebSocket(url);
    const timeout = AbortSignal.timeout(5000);
    await new Promise<void>((ok, fail) => {
      const abort = () => { ws.close(); fail(timeout.reason); };
      timeout.addEventListener('abort', abort, { once: true });
      ws.onopen = () => { timeout.removeEventListener('abort', abort); ok(); };
      ws.onerror = () => { timeout.removeEventListener('abort', abort); fail(new Error('could not reach the browser')); };
    });
    return new Cdp(ws);
  }

  on(method: string, l: Listener) {
    this.listeners.set(method, [...(this.listeners.get(method) ?? []), l]);
  }

  send(method: string, params: object = {}, sessionId?: string): Promise<any> {
    return new Promise((ok, fail) => {
      const n = ++this.id;
      this.waiting.set(n, { ok, fail });
      try {
        this.ws.send(JSON.stringify({ id: n, method, params, ...(sessionId ? { sessionId } : {}) }));
      } catch (e) {
        this.waiting.delete(n);
        fail(e as Error);
      }
    });
  }

  close() {
    this.ws.onclose = null;
    try {
      this.ws.close();
    } catch {}
  }
}

// ---- the shared view ----

type View = { w: number; h: number; dpr: number };
type Client = { conn: Conn; view: View | null; inflight: Map<number, number>; sent: number; pointing?: boolean };
type State = { url: string; title: string; loading: boolean; back: boolean; forward: boolean };
type Page = { id: string; url: string; title: string; opener?: string };
type Chooser = { sid: string; backendNodeId: number; mode: 'selectSingle' | 'selectMultiple' };

// Pipeline small frames across the network RTT, but do not build a video queue on slow links.
const FRAME_WINDOW = 4;
const WINDOW_BYTES = 256 * 1024;
type Frame = { seq: number; message: Buffer; epoch: number; sid: string; w: number; h: number; top: number; scale: number; sx: number; sy: number };
// Run in a separate world: a site cannot replace the DOM methods, and no page-supplied code runs.
const POINT_DETAILS = `function () {
  if (!(this instanceof Element) || !this.isConnected || /^(HTML|BODY|IFRAME|FRAME|OBJECT|EMBED|SCRIPT|STYLE)$/.test(this.tagName)) return null;
  const {x, y, width: w, height: h} = this.getBoundingClientRect();
  const tag = this.localName.slice(0, 40);
  const id = (this.getAttribute('id') || '').slice(0, 80);
  let text = '';
  if (!this.isContentEditable && !this.matches('input,textarea,select,option') && !this.closest('[contenteditable]')) {
    // Only direct text, with bounded work; no form values, hidden descendants or subtree dumps.
    for (let n = this.firstChild, i = 0; n && i < 24 && text.length < 200; n = n.nextSibling, i++) {
      if (n.nodeType === Node.TEXT_NODE) text += n.substringData(0, 200 - text.length);
    }
  }
  return { tag, selector: id ? '#' + CSS.escape(id) : tag, text, rect: {x, y, w, h},
    viewport: { w: innerWidth, h: innerHeight }, sx: scrollX, sy: scrollY };
}`;
const EDITABLE = `(() => { const a = document.activeElement; return !!a && (a.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(a.tagName)); })()`;

/** One browser, one shown page, any number of panels looking at it. */
class Hub {
  private clients = new Set<Client>();
  private finger: { client: Client; sid: string } | null = null;
  private cdp: Cdp | null = null;
  private connecting = false;
  private retry: ReturnType<typeof setTimeout> | undefined;
  private idle: ReturnType<typeof setTimeout> | undefined;
  private pages = new Map<string, Page>();
  /** The agent's hidden pages (see the header): never in `pages`, so never shown, closed or picked. */
  private agents = new Set<string>();
  /** The pages that have been on view; one of those is never turned into an agent page. */
  private seen = new Set<string>();
  private shown: string | null = null;
  private session: string | null = null;
  private state: State = { url: '', title: '', loading: false, back: false, forward: false };
  private seq = 0;
  private last: Frame | null = null;
  private pointEpoch = 0;
  private motion?: { data: string; meta: string; epoch: number; sid: string };
  private settleTimer?: ReturnType<typeof setTimeout>;
  private stateTimer: ReturnType<typeof setTimeout> | undefined;
  private titles: ReturnType<typeof setInterval> | undefined;
  private applied = '';
  /** The CSS size and device scale the page was last given, to read frame sizes by. */
  private sized: { w: number; h: number; dsf: number } | null = null;
  private ready = false;
  private shownStatus = '';
  private port: number;
  /** The file input the page is waiting on (see Uploads in the header). */
  private chooser: Chooser | null = null;
  /** Downloads in progress: the name they began with and when their progress was last sent. */
  private downloads = new Map<string, { name: string; sent: number }>();

  constructor(port: number) {
    this.port = port;
  }

  join(conn: Conn) {
    const c: Client = { conn, view: null, inflight: new Map(), sent: 0 };
    clearTimeout(this.idle);
    this.clients.add(c);
    conn.onmessage = (data) => {
      if (typeof data !== 'string') return;
      try {
        this.message(c, JSON.parse(data));
      } catch {} // a malformed message is ignored
    };
    conn.onclose = () => {
      if (this.finger?.client === c) {
        void this.cdp?.send('Input.dispatchTouchEvent', { type: 'touchCancel', touchPoints: [] }, this.finger.sid).catch(() => {});
        this.finger = null;
      }
      this.clients.delete(c);
      if (!this.clients.size) this.idle = setTimeout(() => this.disconnect(), 10_000);
      else void this.applyView();
    };
    this.json(c, { type: 'status', state: this.session ? 'ready' : this.shownStatus === 'offline' ? 'offline' : 'connecting' });
    if (this.session) {
      this.json(c, { type: 'state', ...this.state });
      if (this.chooser) this.json(c, { type: 'filechooser', mode: this.chooser.mode });
      if (this.last) this.push(c);
    } else void this.connect();
  }

  private status(state: 'ready' | 'offline') {
    if (state === this.shownStatus) return;
    this.shownStatus = state;
    this.broadcast({ type: 'status', state });
  }
  private json(c: Client, m: object) {
    c.conn.send(JSON.stringify(m));
  }
  private broadcast(m: object) {
    for (const c of this.clients) this.json(c, m);
  }

  // -- connection --

  private async connect() {
    if (this.cdp || this.connecting || !this.clients.size) return;
    this.connecting = true;
    clearTimeout(this.retry);
    try {
      const cdp = await Cdp.connect(this.port);
      cdp.onclose = () => {
        if (this.cdp !== cdp) return;
        this.reset();
        this.status('offline');
        this.again();
      };
      this.cdp = cdp;
      cdp.on('Target.targetCreated', (p) => this.created(p.targetInfo));
      cdp.on('Target.targetInfoChanged', (p) => this.changed(p.targetInfo));
      cdp.on('Target.targetDestroyed', (p) => this.destroyed(p.targetId));
      cdp.on('Target.detachedFromTarget', (p) => { if (p.sessionId === this.session) { this.session = null; this.clearChooser(); void this.pick(); } });
      cdp.on('Page.screencastFrame', (p, sid) => this.onFrame(p, sid));
      cdp.on('Page.frameStartedLoading', (p, sid) => { if (sid === this.session && p.frameId === this.shown) this.patch({ loading: true }); });
      cdp.on('Page.frameStoppedLoading', (p, sid) => { if (sid === this.session && p.frameId === this.shown) { this.patch({ loading: false }); this.refresh(); } });
      cdp.on('Page.frameNavigated', (p, sid) => { if (sid === this.session && !p.frame.parentId) { this.pointEpoch++; this.clearChooser(); this.refresh(); } });
      cdp.on('Page.fileChooserOpened', (p, sid) => {
        if (sid !== this.session || !sid || !Number.isSafeInteger(p.backendNodeId) || (p.mode !== 'selectSingle' && p.mode !== 'selectMultiple')) return;
        this.chooser = { sid, backendNodeId: p.backendNodeId, mode: p.mode };
        this.broadcast({ type: 'filechooser', mode: p.mode });
      });
      cdp.on('Browser.downloadWillBegin', (p) => this.downloadBegan(p));
      cdp.on('Browser.downloadProgress', (p) => this.downloadProgress(p));
      // 'default' keeps Chromium's own folder and never-overwrite naming (not 'allow', which overwrites).
      void fs.mkdir(STAGING, { recursive: true, mode: 0o700 })
        .then(() => cdp.send('Browser.setDownloadBehavior', { behavior: 'allowAndName', downloadPath: STAGING, eventsEnabled: true }))
        .catch(() => {});
      cdp.on('Page.navigatedWithinDocument', (_p, sid) => { if (sid === this.session) this.refresh(); });
      let dialog: ReturnType<typeof setTimeout> | undefined;
      cdp.on('Page.javascriptDialogClosed', (_p, sid) => { if (sid === this.session) clearTimeout(dialog); });
      cdp.on('Page.javascriptDialogOpening', (p, sid) => {
        if (sid !== this.session) return;
        clearTimeout(dialog);
        // Give the other CDP client a chance to handle the dialog before unfreezing the panel.
        dialog = setTimeout(() => {
          if (this.cdp === cdp && this.session === sid) void cdp.send('Page.handleJavaScriptDialog', {
            accept: p.type === 'alert' || p.type === 'beforeunload',
          }, sid).catch(() => {});
        }, 1500);
      });
      await cdp.send('Target.setDiscoverTargets', { discover: true });
      // A page's title changes after it loads (a script, a single-page app) without Chromium telling
      // the browser connection, so it is read now and then.
      this.titles = setInterval(async () => {
        const id = this.shown;
        if (!id || !this.cdp) return;
        try {
          const { targetInfo } = await this.cdp.send('Target.getTargetInfo', { targetId: id });
          if (id === this.shown) this.changed(targetInfo);
        } catch {}
      }, 1000);
      // The saved ids are read before the targets: a page the agent makes and registers after this point is
      // not in `known`, so the prune below can't drop it. The small race that remains: a page registered between
      // this read and `getTargets` that has already navigated away from the marker is listed as a plain page
      // (it shows up, and the view closes it, until the next connect); it needs the agent to register in a window
      // of a few milliseconds and the owner to open a panel at that moment, so it is not guarded.
      const known = await readAgentIds();
      const { targetInfos } = await cdp.send('Target.getTargets');
      const split = splitTargets(targetInfos, known);
      this.pages.clear();
      this.agents = new Set(split.agents);
      for (const t of split.pages) this.pages.set(t.targetId, page(t));
      // Merge into the file (never overwrite it) and prune only here, only ids that no longer exist as targets.
      const alive = new Set<string>(targetInfos.map((t: any) => t.targetId));
      void changeAgentIds({ add: split.agents, drop: known.filter((id) => !alive.has(id)) }).catch(() => {});
      await this.pick(undefined, false);
      this.ready = true;
      this.status('ready');
    } catch {
      this.reset();
      this.status('offline');
      this.again();
    } finally {
      this.connecting = false;
    }
  }

  private again() {
    clearTimeout(this.retry);
    if (this.clients.size) this.retry = setTimeout(() => void this.connect(), 2000);
  }

  private reset() {
    clearInterval(this.titles);
    this.cdp?.close();
    this.cdp = null;
    this.pages.clear();
    this.agents.clear();
    this.seen.clear();
    this.shown = null;
    this.session = null;
    // Forgotten with the connection: kept, the next show() found the same url, sent no state and a panel that
    // joined while connecting showed an empty address bar.
    this.state = { url: '', title: '', loading: false, back: false, forward: false };
    this.clearChooser();
    this.downloads.clear();
    this.applied = '';
    this.ready = false;
    for (const c of this.clients) c.inflight.clear();
  }

  private disconnect() {
    if (this.clients.size) return;
    if (this.cdp && this.session) this.cdp.send('Page.stopScreencast', {}, this.session).catch(() => {});
    this.reset();
    this.last = null;
  }

  // -- pages: one at a time --

  private created(t: any) {
    if (!this.ready || !isPage(t) || this.pages.has(t.targetId) || this.agents.has(t.targetId)) return;
    if (isAgentTarget(t, this.agents)) return this.markAgent(t.targetId);
    this.pages.set(t.targetId, page(t));
    void this.show(t.targetId);
  }
  private changed(t: any) {
    const p = this.pages.get(t.targetId);
    if (!p || !isPage(t)) return;
    // The marker arrived after creation, on a page nobody has seen and that opened no other page (a kept-open opener).
    if (!this.seen.has(t.targetId) && isAgentTarget(t, this.agents) && ![...this.pages.values()].some((q) => q.opener === t.targetId)) return this.markAgent(t.targetId);
    p.url = t.url;
    p.title = t.title;
    if (t.targetId === this.shown) this.patch({ url: t.url, title: t.title });
  }
  /** `id` is the agent's page: out of `pages` (never shown, closed or picked) and remembered across reconnects. */
  private markAgent(id: string) {
    this.pages.delete(id);
    this.agents.add(id);
    void changeAgentIds({ add: [id] }).catch(() => {}); // only a reconnect needs it
  }
  private destroyed(id: string) {
    this.seen.delete(id);
    if (this.agents.delete(id)) return void changeAgentIds({ drop: [id] }).catch(() => {});
    const gone = this.pages.get(id);
    if (!gone) return;
    const back = this.openers(gone); // before it leaves the map: the pages that opened it, nearest first
    this.pages.delete(id);
    if (id === this.shown) {
      this.shown = null;
      this.session = null;
      this.clearChooser();
      void this.pick(back[0]);
    }
  }

  /** The open pages that (transitively) opened `p`, nearest first. */
  private openers(p: Page): string[] {
    const out: string[] = [];
    for (let o = p.opener; o && this.pages.has(o) && !out.includes(o); o = this.pages.get(o)!.opener) out.push(o);
    return out;
  }

  /** The shown page after a start or a close: the opener of the page that closed, else the first one left, or a new blank one. */
  private async pick(prefer?: string, closeOthers = true) {
    const pages = [...this.pages.values()].reverse();
    const first = prefer && this.pages.has(prefer) ? prefer :
      (pages.find((p) => p.opener) ?? pages.find((p) => p.url !== 'about:blank') ?? pages[0])?.id;
    if (first) return this.show(first, closeOthers);
    try {
      const { targetId } = await this.cdp!.send('Target.createTarget', { url: 'about:blank' });
      if (!this.pages.has(targetId)) this.pages.set(targetId, { id: targetId, url: 'about:blank', title: '' });
      await this.show(targetId);
    } catch {}
  }

  /** Makes `id` the page on view and closes the others, except the pages that opened it (a popup's login posts back to its opener). */
  private async show(id: string, closeOthers = true) {
    const cdp = this.cdp;
    if (!cdp) return;
    const keep = new Set(this.openers(this.pages.get(id) ?? { id, url: '', title: '' }));
    for (const other of closeOthers ? [...this.pages.keys()] : []) {
      if (other === id || keep.has(other)) continue;
      this.pages.delete(other);
      cdp.send('Target.closeTarget', { targetId: other }).catch(() => {});
    }
    if (this.shown === id && this.session) return;
    const old = this.session;
    this.shown = id;
    this.seen.add(id);
    this.session = null;
    this.clearChooser();
    if (old) {
      // The page that was shown (an opener kept alive) stops streaming; it stays open for the agent.
      cdp.send('Page.stopScreencast', {}, old).catch(() => {});
      cdp.send('Target.detachFromTarget', { sessionId: old }).catch(() => {});
    }
    try {
      const { sessionId } = await cdp.send('Target.attachToTarget', { targetId: id, flatten: true });
      if (this.shown !== id || this.cdp !== cdp || this.session) {
        void cdp.send('Target.detachFromTarget', { sessionId }).catch(() => {});
        return;
      }
      this.session = sessionId;
      this.applied = '';
      this.last = null;
      await cdp.send('Page.enable', {}, sessionId);
      // Without this a file input's dialog has nobody to answer it (headless): we ask the owner's panel.
      await cdp.send('Page.setInterceptFileChooserDialog', { enabled: true }, sessionId).catch(() => {});
      cdp.send('Target.activateTarget', { targetId: id }).catch(() => {});
      const p = this.pages.get(id);
      this.patch({ url: p?.url ?? '', title: p?.title ?? '', loading: false });
      this.refresh();
      await this.applyView(true);
    } catch {}
  }

  // -- state --

  private patch(s: Partial<State>) {
    const next = { ...this.state, ...s };
    if (JSON.stringify(next) === JSON.stringify(this.state)) return;
    if (next.url !== this.state.url) this.pointEpoch++;
    this.state = next;
    this.broadcast({ type: 'state', ...next });
  }
  /** Back/forward and the address, from the page's history; soon after the last navigation event. */
  private refresh() {
    clearTimeout(this.stateTimer);
    this.stateTimer = setTimeout(async () => {
      const sid = this.session;
      if (!this.cdp || !sid) return;
      try {
        const h = await this.cdp.send('Page.getNavigationHistory', {}, sid);
        const e = h.entries[h.currentIndex];
        if (sid === this.session) this.patch({ back: h.currentIndex > 0, forward: h.currentIndex < h.entries.length - 1, ...(e ? { url: e.url, title: this.pages.get(this.shown!)?.title ?? e.title } : {}) });
      } catch {}
    }, 60);
  }

  // -- the picture --

  private viewFrom(): View {
    const views = [...this.clients].map((c) => c.view).filter((v): v is View => !!v);
    return views.at(-1) ?? { w: 1280, h: 800, dpr: 1 };
  }

  /** Sizes the page to the panel that spoke last and (re)starts the stream; `force` restarts it even if nothing changed. */
  private async applyView(force = false) {
    const sid = this.session, cdp = this.cdp;
    if (!sid || !cdp) return;
    const v = this.viewFrom();
    const key = `${sid} ${v.w}x${v.h}@${v.dpr}`;
    if (!force && key === this.applied) return;
    this.applied = key;
    this.pointEpoch++;
    try {
      const density = Math.min(v.dpr, Math.sqrt(1920 * 1080 / (v.w * v.h)));
      this.sized = { w: v.w, h: v.h, dsf: Math.max(1, density) };
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: v.w, height: v.h, deviceScaleFactor: this.sized.dsf, mobile: false }, sid);
      await cdp.send('Page.stopScreencast', {}, sid).catch(() => {});
      // Keep the CSS viewport unchanged; limit encoded pixels rather than enlarging low-res frames.
      const scale = Math.min(v.dpr, 2, Math.sqrt(1920 * 1080 / (v.w * v.h)));
      await cdp.send('Page.startScreencast', { format: 'jpeg', quality: 70, maxWidth: Math.round(v.w * scale), maxHeight: Math.round(v.h * scale), everyNthFrame: 1 }, sid);
    } catch {}
  }

  private onFrame(p: any, sid?: string) {
    if (sid !== this.session || !this.cdp) return;
    void this.cdp.send('Page.screencastFrameAck', { sessionId: p.sessionId }, sid).catch(() => {});
    const m = { ...(p.metadata ?? {}) };
    // On a high-density view a capture makes Chromium send a full-resolution frame whose size is in
    // device pixels, then the last motion frame again. Drawn as is, the first doubled the zoom, and
    // the repeat looked like new motion and asked for another capture: a loop that flickered for as
    // long as the page was open. Read the size in CSS pixels and take the frame as a detailed one.
    const z = this.sized;
    const detailed = !!z && z.dsf > 1 && Math.abs(m.deviceWidth - z.w * z.dsf) <= 1 && Math.abs(m.deviceHeight - z.h * z.dsf) <= 1;
    if (detailed) {
      m.deviceWidth = z.w;
      m.deviceHeight = z.h; // the scroll offsets are already CSS pixels
    }
    // A screenshot or compositor heartbeat can produce the same motion frame again.
    // Keep the sharper picture rather than replacing it with identical low-res pixels.
    const meta = JSON.stringify([m.deviceWidth, m.deviceHeight, m.offsetTop, m.pageScaleFactor, m.scrollOffsetX, m.scrollOffsetY]);
    if (this.last && this.motion?.sid === sid && this.motion?.epoch === this.pointEpoch && this.motion.meta === meta && this.motion.data === p.data) return;
    if (!detailed) this.motion = { data: p.data, meta, epoch: this.pointEpoch, sid: sid! };
    const n = ++this.seq;
    const header = Buffer.from(JSON.stringify({ n, w: m.deviceWidth, h: m.deviceHeight, top: m.offsetTop, sx: m.scrollOffsetX, sy: m.scrollOffsetY }));
    const len = Buffer.alloc(4);
    len.writeUInt32BE(header.length);
    const message = Buffer.concat([len, header, Buffer.from(p.data, 'base64')]);
    this.last = { seq: n, message, epoch: this.pointEpoch, sid: sid!, w: m.deviceWidth, h: m.deviceHeight, top: m.offsetTop, scale: m.pageScaleFactor, sx: m.scrollOffsetX, sy: m.scrollOffsetY };
    for (const c of this.clients) this.push(c);
    if (detailed) return; // already sharp: no capture needed
    clearTimeout(this.settleTimer);
    const f = this.last;
    if (f.w * f.h <= 1920 * 1080 && f.scale === 1 && f.top === 0) {
      this.settleTimer = setTimeout(() => void this.refine(f), 220);
    }
  }

  /** Send one detailed viewport, never queue expensive captures during motion. */
  private async refine(f: Frame) {
    const current = () => this.clients.size && this.last === f && this.session === f.sid && this.pointEpoch === f.epoch;
    if (!current() || !this.cdp) return;
    try {
      // Chromium puts back the viewport a capture started with when it ends (seen with Retina sizes),
      // so a panel resized meanwhile would leave the page at its old size: size it again.
      const sized = this.applied;
      const shot = this.cdp.send('Page.captureScreenshot', { format: 'jpeg', quality: 94, captureBeyondViewport: false }, f.sid);
      void shot.finally(() => { if (this.applied !== sized) void this.applyView(true); }).catch(() => {});
      const { data } = await shot;
      if (!current() || typeof data !== 'string' || data.length > 2_000_000) return;
      const n = ++this.seq;
      const head = Buffer.from(JSON.stringify({ n, w: f.w, h: f.h }));
      const len = Buffer.alloc(4);
      len.writeUInt32BE(head.length);
      this.last = { ...f, seq: n, message: Buffer.concat([len, head, Buffer.from(data, 'base64')]) };
      for (const c of this.clients) this.push(c);
    } catch {} // The normal stream stays usable if Chrome is busy or the tab changed.
  }

  private push(c: Client) {
    const f = this.last;
    if (!f || f.seq <= c.sent || c.inflight.size >= (f.message.length <= 32 * 1024 ? 2 * FRAME_WINDOW : FRAME_WINDOW)) return;
    if (c.inflight.size && [...c.inflight.values()].reduce((a, b) => a + b, f.message.length) > WINDOW_BYTES) return;
    c.sent = f.seq;
    c.inflight.set(f.seq, f.message.length);
    c.conn.send(f.message);
  }

  private acked(c: Client, n: number) {
    if (c.inflight.delete(n)) this.push(c); // resume at the newest frame, never replay a backlog
  }

  // -- downloads and uploads --

  private downloadBegan(p: any) {
    if (typeof p?.guid !== 'string' || this.downloads.size >= 100) return;
    const name = path.basename(String(p.suggestedFilename ?? '')).slice(0, 200) || 'download';
    this.downloads.set(p.guid, { name, sent: 0 });
    this.broadcast({ type: 'download', guid: p.guid, name, state: 'inProgress', received: 0, total: 0 });
  }

  private downloadProgress(p: any) {
    const d = typeof p?.guid === 'string' ? this.downloads.get(p.guid) : undefined;
    if (!d) return;
    const state = p.state === 'completed' || p.state === 'canceled' ? p.state : 'inProgress';
    const now = Date.now();
    if (state === 'inProgress' && now - d.sent < 250) return;
    d.sent = now;
    const m: Record<string, unknown> = { type: 'download', guid: p.guid, name: d.name, state, received: num(p.receivedBytes, 0, Number.MAX_SAFE_INTEGER), total: num(p.totalBytes, 0, Number.MAX_SAFE_INTEGER) };
    if (state !== 'inProgress') this.downloads.delete(p.guid);
    if (state === 'inProgress') return this.broadcast(m);
    const staged = /^[\w-]{1,100}$/.test(p.guid) ? path.join(STAGING, p.guid) : null;
    if (!staged) return this.broadcast(m);
    if (state === 'canceled') {
      void fs.rm(staged, { force: true }).catch(() => {});
      return this.broadcast(m);
    }
    void placeDownload(staged, d.name).then((file) => {
      m.name = path.basename(file).slice(0, 200); // `report (1).pdf` when `report.pdf` was there
      m.path = file;
      m.shown = shownPath(file);
    }, () => { m.state = 'canceled'; }).then(() => this.broadcast(m));
  }

  private clearChooser() {
    if (!this.chooser) return;
    this.chooser = null;
    this.broadcast({ type: 'filechooser', mode: null });
  }

  /** The panel's answer to a pending chooser: the VM files picked, checked, then put in the page's input. */
  private async files(raw: unknown) {
    const cdp = this.cdp, ch = this.chooser;
    if (!cdp || !ch || ch.sid !== this.session) return;
    const files = await attachPaths(raw, ch.mode === 'selectSingle' ? 1 : MAX_ATTACH_FILES);
    if (!files || this.chooser !== ch || ch.sid !== this.session) return;
    this.clearChooser();
    await cdp.send('DOM.setFileInputFiles', { files, backendNodeId: ch.backendNodeId }, ch.sid).catch(() => {});
  }

  // -- messages from a panel --

  private message(c: Client, m: Record<string, any>) {
    const cdp = this.cdp, sid = this.session;
    switch (m.type) {
      case 'view': {
        const w = Math.round(num(m.w, 100, 4000)), h = Math.round(num(m.h, 100, 4000));
        if (w < 100 || h < 100) return;
        c.view = { w, h, dpr: Math.round(num(m.dpr, 1, 3, 1) * 4) / 4 };
        // The panel that spoke last is the one the page is sized to.
        this.clients.delete(c);
        this.clients.add(c);
        void this.applyView();
        return;
      }
      case 'ack':
        return this.acked(c, num(m.n, 0, Number.MAX_SAFE_INTEGER));
      case 'point':
        return void this.point(c, m);
      case 'nav':
        return void this.navigate(m);
      case 'files':
        return void this.files(m.paths);
      case 'filecancel':
        return this.clearChooser();
    }
    if (!cdp || !sid) return;
    const run = (method: string, params: object) => cdp.send(method, params, sid).catch(() => {});
    if ((m.type === 'wheel' || m.type === 'key' || (m.type === 'touch' && m.kind === 'start') || (m.type === 'mouse' && m.kind === 'down'))
      && c.view && [...this.clients].at(-1) !== c) {
      this.clients.delete(c);
      this.clients.add(c);
      void this.applyView();
    }
    if (m.type === 'touch') {
      // Let Chromium do hit testing, touch-action, scroll latching and fling physics.
      const kind = m.kind;
      if (!['start','move','end','cancel'].includes(kind)) return;
      const contact = kind === 'start' || kind === 'move';
      if (contact && (![m.x, m.y].every((v) => Number.isFinite(v) && v >= 0 && v < 20000))) return;
      if (this.finger?.sid !== sid) this.finger = null;
      if (kind === 'start') {
        if (this.finger) return;
        this.finger = { client: c, sid };
      } else if (this.finger?.client !== c) return;
      if (!contact) this.finger = null;
      void run('Input.dispatchTouchEvent', {
        type: kind === 'start' ? 'touchStart' : kind === 'move' ? 'touchMove' : kind === 'end' ? 'touchEnd' : 'touchCancel',
        touchPoints: contact ? [{ x: m.x, y: m.y, id: 0 }] : [],
      }).then(() => { if (kind === 'end' && this.session === sid) void this.editable(); });
      return;
    }
    if (m.type === 'mouse' || m.type === 'wheel') {
      const p = mouseParams(m);
      if (!p) return;
      void run('Input.dispatchMouseEvent', p).then(() => {
        if (p.type === 'mouseReleased') void this.editable();
      });
    } else if (m.type === 'key') {
      for (const p of keyParams(m)) void run('Input.dispatchKeyEvent', p);
      if (m.kind === 'down' && m.key === 'Tab') void this.editable();
    } else if (m.type === 'text' && typeof m.text === 'string' && m.text) {
      void run('Input.insertText', { text: m.text.slice(0, 100_000) });
    }
  }

  /** Hit-test the visible top-level document. Never send input or navigate to manufacture a shot. */
  private async point(c: Client, m: Record<string, unknown>) {
    const { id, n, x, y } = m;
    if (typeof id !== 'number' || !Number.isSafeInteger(id) || id < 1 || typeof n !== 'number' || !Number.isSafeInteger(n) ||
      typeof x !== 'number' || !Number.isFinite(x) || typeof y !== 'number' || !Number.isFinite(y) || c.pointing) return;
    const cdp = this.cdp, sid = this.session, f = this.last, url = this.state.url;
    const reply = (result: object) => this.json(c, { type: 'point', id, ...result });
    const samePage = () => this.cdp === cdp && this.session === sid && f?.epoch === this.pointEpoch && !this.state.loading;
    if (!cdp || !sid || !f || f.sid !== sid || n !== c.sent || n !== f.seq || !samePage() || !/^https?:\/\//.test(url) ||
      f.top !== 0 || f.scale !== 1 || x < 0 || y < 0 || x >= f.w || y >= f.h) {
      return reply({ error: 'Point needs a current, unzoomed web page. Try again once the page settles.' });
    }
    c.pointing = true;
    let objectId: string | undefined;
    try {
      const { frameTree } = await cdp.send('Page.getFrameTree', {}, sid);
      const frameId = frameTree.frame.id;
      const hit = await cdp.send('DOM.getNodeForLocation', { x: Math.floor(x), y: Math.floor(y) }, sid);
      if (hit.frameId !== frameId || !hit.backendNodeId) return reply({ error: 'Point cannot inspect embedded frames.' });
      const { executionContextId } = await cdp.send('Page.createIsolatedWorld', { frameId, worldName: 'zen-browser-point' }, sid);
      const { object } = await cdp.send('DOM.resolveNode', { backendNodeId: hit.backendNodeId, executionContextId }, sid);
      objectId = object.objectId;
      if (!objectId) throw new Error();
      const { result } = await cdp.send('Runtime.callFunctionOn', { objectId, functionDeclaration: POINT_DETAILS, returnByValue: true, silent: true }, sid);
      const p = result?.value;
      const r = p?.rect;
      if (!samePage() || !p || !r || !/^[a-z][a-z0-9-]{0,39}$/.test(p.tag) ||
        Math.abs(p.viewport.w - f.w) > 1 || Math.abs(p.viewport.h - f.h) > 1 ||
        Math.abs(p.sx - f.sx) > 1 || Math.abs(p.sy - f.sy) > 1 ||
        ![r.x, r.y, r.w, r.h].every((v) => Number.isFinite(v) && Math.abs(v) <= 1_000_000) ||
        r.w <= 0 || r.h <= 0 || x < r.x - 1 || y < r.y - 1 || x > r.x + r.w + 1 || y > r.y + r.h + 1) {
        return reply({ error: 'No stable element at that point. Try another spot.' });
      }
      const u = new URL(url);
      u.username = u.password = '';
      reply({ n, origin: u.origin, crop: this.last?.seq === n, pin: {
        tag: p.tag, selector: String(p.selector).slice(0, 400), text: String(p.text).slice(0, 200),
        url: u.href.slice(0, 400), rect: r, viewport: { w: f.w, h: f.h },
      } });
    } catch {
      reply({ error: 'Cannot inspect that element. Try again once the page settles.' });
    } finally {
      if (objectId) void cdp.send('Runtime.releaseObject', { objectId }, sid).catch(() => {});
      c.pointing = false;
    }
  }

  /** Whether the page has a text field focused (the phone raises its keyboard for it). */
  private async editable() {
    const cdp = this.cdp, sid = this.session;
    if (!cdp || !sid) return;
    await new Promise((r) => setTimeout(r, 60));
    try {
      const r = await cdp.send('Runtime.evaluate', { expression: EDITABLE, returnByValue: true }, sid);
      this.broadcast({ type: 'editable', on: r.result?.value === true });
    } catch {}
  }

  private async navigate(m: Record<string, any>) {
    const cdp = this.cdp, sid = this.session;
    if (!cdp || !sid) return;
    try {
      if (m.action === 'goto') {
        const url = resolveUrl(m.url);
        if (url) await cdp.send('Page.navigate', { url }, sid);
      } else if (m.action === 'reload') await cdp.send('Page.reload', {}, sid);
      else if (m.action === 'stop') await cdp.send('Page.stopLoading', {}, sid);
      else if (m.action === 'back' || m.action === 'forward') {
        const h = await cdp.send('Page.getNavigationHistory', {}, sid);
        const e = h.entries[h.currentIndex + (m.action === 'back' ? -1 : 1)];
        if (e) await cdp.send('Page.navigateToHistoryEntry', { entryId: e.id }, sid);
      }
    } catch {}
  }
}

const isPage = (t: any) => t?.type === 'page' && typeof t.targetId === 'string' && !/^(devtools|chrome-extension):/.test(String(t.url));
// `openerId` is set for `rel=noopener` pages too; only a page that can reach its opener needs it kept.
const page = (t: any): Page => ({ id: t.targetId, url: String(t.url ?? ''), title: String(t.title ?? ''), ...(typeof t.openerId === 'string' && t.canAccessOpener === true ? { opener: t.openerId } : {}) });

const hub = new Hub(CDP_PORT);

/** The `/browser/ws` upgrade (main.ts has checked the login). */
export function upgrade(req: IncomingMessage, socket: Duplex, head: Buffer) {
  const refuse = (line: string) => void socket.end(`HTTP/1.1 ${line}\r\nConnection: close\r\n\r\n`);
  if (!sameOrigin(req)) return refuse('403 Forbidden');
  const conn = accept(req, socket, head);
  if (!conn) return refuse('400 Bad Request');
  hub.join(conn);
}
