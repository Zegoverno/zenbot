// End-to-end for the zen app: the real server (dev mode) on a scratch home, a stand-in zen kernel
// (HTTP and a minimal WebSocket, checking the token on every request), and headless Chromium.
// The slash commands come from this checkout's `zen --commands` (built here, or ZEN_BIN), plus a
// stand-in plugin's command. The stand-in kernel also hosts plugins (ADR 0001, Host API): a list,
// a marketplace, installs, and a fixture UI built on the real MCP Apps `App`.
// `node tests/zen-e2e.mjs [--shots]`.
import { execFileSync, spawn } from 'node:child_process';
import http, { createServer } from 'node:http';
import net from 'node:net';
import { createHash } from 'node:crypto';
import { existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import assert from 'node:assert/strict';
import { chromium } from 'playwright';

const ROOT = path.resolve(path.dirname(new URL(import.meta.url).pathname), '..');
const HOME = mkdtempSync(path.join(tmpdir(), 'zen-e2e-'));
const VAULT = path.join(HOME, '.zenbot/global');
mkdirSync(path.join(VAULT, 'wiki'), { recursive: true });
writeFileSync(path.join(VAULT, 'wiki/God.md'), '---\ntype: idea\n---\n# God\n\nThree persons.\n\n## Changelog\n\n- v1: first\n');
writeFileSync(path.join(VAULT, 'wiki/Grace.md'), '---\ntype: source\nlink: https://example.com/grace\n---\n# Grace\n\nA gift.\n');
const para = (n) => Array.from({ length: n }, (_, i) => `Paragraph ${i + 1} of plain words to read through slowly.`).join('\n\n');
writeFileSync(path.join(VAULT, 'wiki/Atlas.md'), `# Atlas\n\n${para(40)}\n\n## North\n\n${para(40)}\n\n## South\n\n${para(40)}\n`);
writeFileSync(path.join(HOME, '.zenbot/token'), 'test-token');
writeFileSync(path.join(HOME, 'plain.txt'), 'hello file');
writeFileSync(path.join(HOME, 'home-only.txt'), 'home');
writeFileSync(path.join(VAULT, 'wiki/plain.txt'), 'hello file');
writeFileSync(path.join(VAULT, '.hidden-test'), 'hidden');
mkdirSync(path.join(VAULT, 'games'));
writeFileSync(path.join(VAULT, 'games/board.fx'), 'four in a row\n');
writeFileSync(path.join(VAULT, 'games/fxnote-a.md'), '# A note the fixture plugin reads\n');
const REAL_ZEN = process.env.ZEN_BIN ?? (() => {
  const root = path.resolve(import.meta.dirname, '../..');
  execFileSync('cargo', ['build', '-q', '-p', 'zen'], { cwd: root, stdio: 'inherit' });
  return path.join(root, 'target/debug/zen');
})();
// `zen --commands` as the kernel lists it with a plugin enabled: the shared table plus its command.
const table = JSON.parse(execFileSync(REAL_ZEN, ['--commands'], { encoding: 'utf8' }));
table.commands.push({ name: 'roll', args: '<sides>', description: 'Roll a die.', scope: 'kernel', plugin: 'zenfx', tool: 'zenfx_roll' });
table.commands.push({ name: 'desk', args: '<action> [rest]', description: 'Work on the desk.', scope: 'plugin', plugin: 'zenfx', tool: 'zenfx_desk',
  choices: [{ value: 'lint', description: 'Check the desk.' }, { value: 'find', description: 'Search the desk.', then: '<words>' }] });
writeFileSync(path.join(HOME, 'commands.json'), JSON.stringify(table));
const ZEN_BIN = path.join(HOME, 'zen');
writeFileSync(ZEN_BIN, `#!/bin/sh\nif [ "$1" = --commands ]; then cat '${path.join(HOME, 'commands.json')}'; else exec '${REAL_ZEN}' "$@"; fi\n`, { mode: 0o755 });
const PORT = Number(process.env.ZEN_E2E_PORT ?? 4412);
const KERNEL = Number(process.env.ZEN_E2E_KERNEL_PORT ?? 4413);
const shots = process.argv.includes('--shots');
/** Screenshots of the slash menu and the rating step (with --shots). */
const shotDir = process.env.ZEN_SHOT_DIR ?? '/tmp/zen-shots';
if (shots) mkdirSync(shotDir, { recursive: true });
const now = new Date().toISOString();
// Routines: a failing plugin script, two agent routines, a one-off that has run, a paused one with a stale
// next run, and zenbot's upkeep; and their runs, newest first, from several jobs.
const ago = (m) => new Date(Date.now() - m * 60000).toISOString();
const job = (name, o) => ({ name, kind: 'agent', agent: 'zenbot', plugin: null, schedule: '0 9 * * *', tz: 'UTC', enabled: true, next_run_at: null, last_run_at: null, last_status: 'ok', last_error: null, failures: 0, ...o });
const routineJobs = [
  job('daily', { kind: 'script', plugin: 'vigilia', next_run_at: ago(-180), last_status: 'failed', last_error: 'test failure', failures: 1 }),
  job('digest', { schedule: 'every 10m', next_run_at: ago(-10) }),
  job('weekly-review', { schedule: '0 18 * * 5', next_run_at: ago(-2880), last_status: 'silent' }),
  job('codex-170-update', { schedule: 'at 2026-11-19T12:27:31Z', last_run_at: '2026-11-19T12:28:03Z' }),
  job('old-idea', { enabled: false, next_run_at: ago(-60), last_status: null }),
  job('sleep', { kind: 'system', action: 'sleep', schedule: '0 3 * * *', next_run_at: ago(-600) }),
  job('backup', { kind: 'system', action: 'backup', schedule: '30 3 * * *', next_run_at: ago(-630) }),
];
const run = (id, jobName, o) => ({ id, job: jobName, status: 'ok', trigger: 'schedule', started_at: ago(id * 7), ended_at: ago(id * 7 - 1), error: null, session: null, output: `Output of ${jobName}`, ...o });
const routineRuns = [
  run(9, 'digest', { status: 'running', started_at: ago(1), ended_at: null, output: null }),
  run(1, 'digest', { session: 's1' }),
  run(2, 'sleep'),
  run(3, 'daily', { status: 'failed', error: 'test failure' }),
  run(4, 'weekly-review', { status: 'silent', output: null }),
  run(5, 'digest', { trigger: 'manual' }),
  run(6, 'backup'),
];
const session = (id, title, extra = {}) => ({ id, title, model: 'faux/smoke', effort: null, archived: false, kind: null, parent: null, created_at: now, updated_at: now, ...extra });
const prompts = [];
/** What else the page sent on the socket: steers, aborts; and tasks handed to an agent. */
const steers = [];
/** The queue the stand-in kernel keeps while a turn runs (the kernel's `queue` events), and the steer commands it got. */
let queue = [];
let queueId = 0;
const promoted = [];
/** What the page changed on sessions (title, archived). */
const patched = [];
const aborts = [];
const handed = [];
/** Waits until the stand-in kernel has seen what the page sent. */
const until = async (ok, what) => {
  for (let i = 0; i < 100 && !ok(); i++) await new Promise((r) => setTimeout(r, 50));
  assert.ok(ok(), what);
};
/** The same for a check that is asynchronous (reads the page). */
const untilAsync = async (ok, what) => {
  for (let i = 0; i < 100; i++) {
    if (await ok().catch(() => false)) return;
    await new Promise((r) => setTimeout(r, 50));
  }
  assert.fail(what);
};
// An agent's `call_tool` on a plugin tool with a UI: the kernel keeps the app on the tool-result message.
const appResult = (id, n, roll) => ({ role: 'toolResult', toolCallId: id, toolName: 'call_tool', content: [{ type: 'text', text: `rolled ${n}: ${roll}` }], isError: false,
  ui: { plugin: 'zenfx', tool: 'zenfx_roll', uri: 'ui://zenfx/app', arguments: { sides: n }, result: { content: [{ type: 'text', text: `rolled ${n}: ${roll}` }], structuredContent: { sides: n } } } });
const appCall = (id, n) => ({ type: 'toolCall', id, name: 'call_tool', arguments: { name: 'plugin-zenfx_zenfx_roll', arguments: { sides: n } } });
/** What the page asked the stand-in kernel to do: new sessions' bodies, agent saves. */
const created = [];
/** What the page asked the stand-in kernel's search (api.rs `search_once`). */
const searches = [];
const saves = [];

// ---- the stand-in plugin host (plugins.rs) ----
// The fixture UI: the real MCP Apps `App` (its self-contained bundle, inlined as a module) showing
// its host context and calling a tool, opening a link and telling the chat what it shows.
const bundle = readFileSync(path.join(ROOT, 'node_modules/@modelcontextprotocol/ext-apps/dist/src/app-with-deps.js'), 'utf8')
  .replace(/export\s*\{([^}]*)\};?\s*$/, (_, list) => `window.__ext={${list.split(',').map((x) => { const [a, b] = x.trim().split(/\s+as\s+/); return `${b ?? a}:${a}`; }).join(',')}};`);
const FIXTURE = `<!doctype html><script>window.earlyBlocked = false; addEventListener('securitypolicyviolation', (e) => { if (e.blockedURI === 'https://forbidden.example/early.js') window.earlyBlocked = true; });</script><script src="https://forbidden.example/early.js"></script><!-- <head> --><html><head><meta charset="utf-8"><title>fx</title></head><body>
<p id="ctx">starting</p><p id="jobs"></p><p id="out"></p>
<button id="edit">Edit Grace</button> <button id="close">Close file</button> <button id="roll">Roll</button> <button id="open">Open Grace</button> <button id="say">Say</button> <button id="pin">Pin</button>
<script type="module">${bundle}
const { App } = window.__ext;
const app = new App({ name: 'fx', version: '1.0.0' });
const $ = (id) => document.getElementById(id);
const show = () => { const c = app.getHostContext() ?? {}; if (c.zen?.slot === 'chat') document.body.style.minHeight = '900px'; $('ctx').textContent = 'slot=' + c.zen?.slot + ' pane=' + c.zen?.pane + ' path=' + (c.zen?.path ?? '-') + ' theme=' + c.theme; $('jobs').textContent = 'routines=' + (c.zen?.routines ?? []).map((r) => r.name + ':' + r.state).join(','); };
app.onhostcontextchanged = show;
app.ontoolresult = (r) => { $('out').textContent = 'result: ' + (r.content?.[0]?.text ?? ''); };
app.fallbackNotificationHandler = async (n) => {
  if (n.method === 'zen/command') $('out').textContent = 'command:' + n.params.id;
  if (n.method === 'zen/focus') window.__focused = n.params.focused;
};
await app.connect();
show();
$('roll').onclick = async () => { const r = await app.callServerTool({ name: 'zenfx_roll', arguments: { sides: 20 } }); $('out').textContent = r.content[0].text; };
$('open').onclick = () => app.openLink({ url: 'zen://open?path=wiki%2FGrace.md' });
$('edit').onclick = () => app.openLink({ url: 'zen://open?path=wiki%2FGrace.md&mode=edit' });
$('close').onclick = () => app.openLink({ url: 'zen://close' });
$('say').onclick = async () => { await app.updateModelContext({ content: [{ type: 'text', text: 'Board shows 4' }] }); $('out').textContent = 'told'; };
$('pin').onclick = async () => { await app.updateModelContext({ content: [{ type: 'text', text: '#1 button.hero' }, { type: 'image', mimeType: 'image/png', data: 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==' }, { type: 'image', mimeType: 'text/html', data: 'PGI+' }] }); $('out').textContent = 'pinned'; };
// Keys and commands (PLUGINS.md): the command list, and every key not used here forwarded to zenbot.
app.notification({ method: 'zen/commands', params: { commands: [
  { id: 'new-game', title: 'New game', key: 'n', ring: true, icon: 'plus' },
  { id: 'clash-me', title: 'Clash me', key: 'c' },
  { id: 'zed', title: 'Zed', key: 'Mod+j', icon: 'rocket' },
  { id: 'markup', title: '<img src=x onerror=window.parent.hacked=1>' },
  { id: 'too-long', title: 'x'.repeat(61) },
  { id: 'Bad Id', title: 'Bad id' },
] } });
document.addEventListener('keydown', (e) => {
  if (e.defaultPrevented) return;
  const t = e.target;
  app.notification({ method: 'zen/key', params: { key: e.key, code: e.code, ctrl: e.ctrlKey, meta: e.metaKey, alt: e.altKey, shift: e.shiftKey, typing: !!t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.isContentEditable) } });
});
</script></body></html>`;
let maliciousInit = false;
/** Every UI resource the page fetched: each one once per version, however often it is opened. */
const resourceGets = [];
const fxPlugin = {
  name: 'zenfx', version: '0.1.0', title: 'Fixture', description: 'A test plugin.', permissions: ['files:read'], enabled: true,
  contributes: {
    views: [{ id: 'board', title: 'Fx board', ui: 'ui://zenfx/app', icon: 'kettlebell' }],
    openers: [{ id: 'read', title: 'Fx read', ui: 'ui://zenfx/app', patterns: ['*.fx', 'fxnote-*.md'], mode: 'read' }],
    games: [{ id: 'dice', title: 'Dice', description: 'Roll a die.', ui: 'ui://zenfx/app' }],
    widgets: [{ id: 'today', title: 'Fx today', description: 'What the fixture does today.', ui: 'ui://zenfx/app', size: 2 }],
    commands: [{ name: 'roll', tool: 'zenfx_roll', args: '<sides>', description: 'Roll a die.' },
      { name: 'desk', tool: 'zenfx_desk', args: '<action> [rest]', description: 'Work on the desk.', choices: [{ value: 'lint', description: 'Check the desk.' }, { value: 'find', description: 'Search the desk.', then: '<words>' }] }],
  },
};
const cardsPlugin = {
  name: 'zencards', version: '0.2.0', title: 'Cards', description: 'Card games.', permissions: ['network', 'ai'], enabled: true,
  ai_enabled: true, ai_calls_30d: 3,
  contributes: { games: [{ id: 'solitaire', title: 'Solitaire', description: 'Patience.', ui: 'ui://zencards/app' }] },
};
const installedPlugins = [fxPlugin];
// The kernel's version (GET /api/version) and the upgrades asked for (POST /api/upgrade).
let kernelVersion = { running: 'aaa1111', latest: 'aaa1111', behind: 0, available: false };
let upgrades = 0;
const openerDefaults = {};
const market = [
  { name: 'zenfx', title: 'Fixture', description: 'A test plugin.', version: '0.0.9', update_available: false, kernel: ['files:read'], contributes: ['views', 'openers', 'games', 'commands'] },
  { name: 'zencards', title: 'Cards', description: 'Card games.', author: 'Someone', version: '0.2.0', kernel: ['network', 'ai'], contributes: ['games'] },
];
/** What the page asked of the plugin host. */
const toggles = [];
const installs = [];
const defaultsSet = [];
const calls = [];

// The stand-in's agents (agents.rs): files, and what the settings let each use.
const AGENT_RE = /^[a-z][a-z0-9-]{0,31}$/;
const agents = new Map([
  ['zenbot', { soul: '# zenbot\n', identity: '# How\n', settings: '', summary: { description: "the owner's agent", tools: [], all_tools: true, mcp: null, shared_skills: true, model: null, workspace: null, context: [] } }],
  ['rex', { soul: '# Rex\n\nAn advisor.\n', identity: '', settings: 'description = "tests ideas"\ntools = ["read", "web_search"]\nmcp = []\n', summary: { description: 'tests ideas', tools: ['read', 'web_search'], all_tools: false, mcp: [], shared_skills: false, model: 'claude/opus', workspace: null, context: [] } }],
  ['broken', { soul: '# x\n', identity: '', settings: 'tools = [\n', error: 'agent `broken`: agent.toml: expected a value' }],
]);
// Subagent roles (roles.rs) as GET /api/agents gives them, by agent.
const agentRoles = {
  zenbot: { default_model: 'claude/sonnet', roles: [{ name: 'scout', description: 'Reads and reports.', model: 'claude/haiku', effort: null, tools: ['read', 'web_search'], skills: ['work/search'] }, { name: 'builder', description: 'Writes code.', model: null, effort: 'high', tools: null, skills: [] }] },
  rex: { error: '/home/x/roles.toml: unknown field `nope`' },
};
const agentSummary = (name) => {
  const a = agents.get(name);
  return a.error ? { name, error: a.error, roles: agentRoles[name] } : { name, ...a.summary, roles: agentRoles[name] };
};
const agentDetail = (name) => ({ ...agentSummary(name), soul: agents.get(name).soul, identity: agents.get(name).identity, settings: agents.get(name).settings, dir: `${HOME}/.zenbot/agents/${name}`, sessions: name === 'rex' ? 1 : 0 });

const taskWrites = [];
let prefs = {};
let userText = '# You\n';
let tasks = [{ project: 'acme', text: 'Price the offer', id: 't1', rev: 'r1', due: '2026-10-29', priority: 'urgent', goal: null, done: false }];
let revision = 1;
// ---- the stand-in kernel ----
// Connectors (ADR 0004): one server, "weather", with prompts, a resource and a template, completion,
// a skill whose approval is the owner's, and the requests waiting on the owner (mcp_interaction.rs).
const SKILL_SET = 'sha256:aaaa';
const weatherCatalog = () => ({ name: 'weather', error: null, problems: [], completions: true,
  prompts: [{ name: 'review', title: 'Review a file', description: 'Ask for a review', arguments: [{ name: 'file', description: 'Which file', required: true }] }, { name: 'daily', title: null, description: 'The daily brief', arguments: [] }],
  resources: [{ uri: 'weather://cities', name: 'cities', title: 'City list', description: 'Cities served', mimeType: 'text/plain', size: 2048 }],
  templates: [{ uriTemplate: 'weather://city/{name}', name: 'city', title: 'One city', description: 'A city by name', mimeType: 'text/plain', variables: ['name'] }],
  skills: [{ uri: 'skill://forecast/SKILL.md', name: 'forecast', description: 'How to read a forecast', files: 2, bytes: 1500, dynamic: false, set: SKILL_SET, approval: skillApproved ? 'approved' : 'none', asks_allowed_tools: true, id: 'mcp:weather:skill://forecast/SKILL.md' }] });
let skillApproved = false;
const mcpLog = [];
// A session's MCP selection (kernel mcp/selection.rs): two connectors, one tool off in Settings. The
// stand-in applies the same rule the kernel does: a session turns off, never on what Settings left off.
const toolsets = [
  { name: 'weather', kind: 'connector', error: null, tools: [{ name: 'forecast', title: 'Forecast', global: true }, { name: 'alerts', title: null, global: true }, { name: 'radar', title: null, global: false }] },
  { name: 'notes', kind: 'connector', error: null, tools: [{ name: 'search', title: null, global: true }, { name: 'append', title: null, global: true }] },
];
const selections = new Map(); // session -> { servers: Set, tools: Map(server -> Set) }
const selectionPuts = []; // { session, body }
const selectionOf = (id) => { if (!selections.has(id)) selections.set(id, { servers: new Set(), tools: new Map() }); return selections.get(id); };
const selectionView = (id) => {
  const sel = selectionOf(id);
  let on = 0, total = 0;
  const servers = toolsets.map((t) => {
    const serverOn = !sel.servers.has(t.name);
    const tools = t.tools.map((x) => ({ ...x, on: x.global && !sel.tools.get(t.name)?.has(x.name) }));
    total += tools.filter((x) => x.global).length;
    const count = tools.filter((x) => x.on).length;
    if (serverOn) on += count;
    return { name: t.name, kind: t.kind, on: serverOn, error: t.error, tools, tools_on: serverOn ? count : 0 };
  });
  return { session: id, servers, off: { servers: [...sel.servers], tools: Object.fromEntries([...sel.tools].filter(([, v]) => v.size).map(([k, v]) => [k, [...v]])) }, tools_on: on, tools_total: total };
};
let mcpPending = [];
/** Sends a live event on the latest session socket (the test plays the kernel's side). */
let liveSend = () => {};
const json = (res, body, status = 200) => {
  res.writeHead(status, { 'content-type': 'application/json' });
  res.end(JSON.stringify(body));
};
/** The pages' change streams (live.rs's GET /api/events, through the server's events.ts). */
const eventClients = new Set();
const pushEvent = (ev) => { for (const c of eventClients) c.write(`data: ${JSON.stringify(ev)}\n\n`); };
const kernel = createServer(async (req, res) => {
  assert.equal(req.headers.authorization, 'Bearer test-token');
  const u = new URL(req.url, 'http://k');
  const r = `${req.method} ${u.pathname}`;
  let raw = '';
  for await (const c of req) raw += c;
  const body = raw ? JSON.parse(raw) : {};
  if (r === 'GET /api/events') {
    res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store' });
    res.write('data: {"topic":"hello"}\n\n');
    eventClients.add(res);
    res.on('close', () => eventClients.delete(res));
    return;
  }
  if (r === 'GET /api/version') return json(res, kernelVersion);
  if (r === 'POST /api/upgrade') { upgrades++; return json(res, { started: true }); }
  if (r === 'GET /api/board') {
    // Archived sessions (a plain one and a job, like vault-sync) come only when asked for; job runs
    // are left out with jobs=false.
    const old = u.searchParams.get('archived') === 'true' ? [
      { ...session('a1', 'Old chat', { archived: true, outcome: 'partial', outcome_note: 'tests red' }), busy: false, waiting: false },
      { ...session('a2', 'vault-sync', { archived: true, kind: 'job' }), busy: false, waiting: false },
    ].filter((x) => u.searchParams.get('jobs') !== 'false' || x.kind !== 'job') : [];
    return json(res, { sessions: [
      { ...session('c0', 'zen room', { kind: 'channel' }), busy: false, waiting: false },
      { ...session('s0', 'Pitch practice', { agent: 'rex' }), busy: false, waiting: false },
      { ...session('s1', 'Plan the week', { agent: 'zenbot' }), busy: false, waiting: true },
      { ...session('k1', 'verifier', { kind: 'verifier', parent: 's1' }), task: 'Check the plan', busy: false, waiting: false },
      ...old,
    ], archived: 2, archived_jobs: 1 });
  }
  // The command line resolves a session id against the list (zen-client `resolve`).
  if (r === 'GET /api/sessions') return json(res, u.searchParams.get('archived') === 'true' ? [] : [{ id: 's1' }, { id: 's2' }]);
  if (r === 'POST /api/sessions') {
    created.push(body);
    return json(res, session('s2', null, { agent: body.agent ?? 'zenbot' }));
  }
  const sp = /^PATCH \/api\/sessions\/([^/]+)$/.exec(r);
  if (sp) { patched.push({ id: sp[1], ...body }); return json(res, { ...session(sp[1], body.title ?? 'Renamed'), ...body }); }
  if (r === 'GET /api/sessions/s2') return json(res, { ...session('s2', null, { agent: created.at(-1)?.agent ?? 'zenbot' }), busy: false, tokens: 0, message_count: 0, messages: [] });
  if (r === 'GET /api/agents') return json(res, [...agents.keys()].map(agentSummary));
  if (r === 'POST /api/agents') {
    if (!AGENT_RE.test(body.name ?? '')) return json(res, { error: `\`${body.name}\` isn't a valid agent name` }, 400);
    if (agents.has(body.name)) return json(res, { error: `agent \`${body.name}\` already exists` }, 400);
    agents.set(body.name, { soul: `# ${body.name}\n`, identity: '', settings: `description = "${body.description}"\n`, summary: { description: body.description, tools: [], all_tools: true, mcp: null, shared_skills: true, model: null, workspace: null, context: [] } });
    return json(res, { ...agentSummary(body.name), dir: `${HOME}/.zenbot/agents/${body.name}` });
  }
  const am = /^(GET|PUT|DELETE) \/api\/agents\/([^/]+)$/.exec(r);
  if (am) {
    const [, method, name] = am;
    if (!agents.has(name)) return json(res, { error: `no agent \`${name}\`` }, 404);
    if (method === 'GET') return json(res, agentDetail(name));
    if (method === 'DELETE') {
      if (name === 'zenbot') return json(res, { error: "zenbot is the default agent and can't be removed" }, 400);
      agents.delete(name);
      return json(res, { ok: true, moved_to: `${HOME}/.zenbot/backups/agents/${name}` });
    }
    saves.push({ name, body });
    if (typeof body.settings === 'string' && body.settings.includes('"nope"')) return json(res, { error: 'agent.toml: unknown tool(s) nope; tools are: read, bash' }, 400);
    if (body.soul === '') return json(res, { error: "SOUL.md can't be empty: it says who the agent is" }, 400);
    Object.assign(agents.get(name), body);
    return json(res, agentDetail(name));
  }
  // A session left waiting on an `ask` (the tool call as the tape stores it, its result after it).
  if (r === 'GET /api/sessions/s3')
    return json(res, { ...session('s3', 'Pick a date'), busy: false, tokens: 10, message_count: 3, messages: [
      { role: 'user', content: 'Book the dinner', seq: 1 },
      { role: 'assistant', content: [{ type: 'text', text: 'One thing first.' }, { type: 'toolCall', id: 'q1', name: 'mcp__zen__ask', arguments: { questions: [{ question: 'Which evening?', options: ['Friday', 'Saturday'] }] } }], seq: 2 },
      { role: 'toolResult', toolCallId: 'q1', toolName: 'mcp__zen__ask', content: [{ type: 'text', text: 'The questions are shown to the owner.' }], isError: false, seq: 3 },
    ] });
  if (r === 'GET /api/sessions/s4')
    return json(res, { ...session('s4', 'Roll twice'), busy: false, tokens: 10, message_count: 6, messages: [
      { role: 'user', content: 'Roll an 8, then a 3', seq: 1 },
      { role: 'assistant', content: [{ type: 'text', text: 'First roll.' }, appCall('r1', 8)], seq: 2 },
      appResult('r1', 8, 4),
      { role: 'assistant', content: [{ type: 'text', text: 'And the second.' }, appCall('r2', 3)], seq: 4 },
      appResult('r2', 3, 2),
      { role: 'assistant', content: [{ type: 'text', text: 'Both rolled.' }], seq: 6 },
    ] });
  if (r === 'GET /api/sessions/s1')
    return json(res, { ...session('s1', 'Plan the week'), busy: false, tokens: 1200, message_count: 2, messages: [
      { role: 'user', content: 'What is on today?', seq: 1 },
      { role: 'assistant', content: [{ type: 'text', text: 'Standup at **07:00**, see [[God]] and https://example.com/standup.' }], seq: 2 },
    ] });
  if (r === 'GET /api/models') return json(res, { models: [{ id: 'faux/smoke', efforts: [] }], authenticated: {}, default: 'faux/smoke' });
  if (r === 'POST /api/search') {
    searches.push(body);
    const hit = (kind, ref, title, snippet, file) => ({ kind, ref, title, snippet, at: now, exact: false, relevance: null, path: path.join(VAULT, file) });
    return json(res, { query: body.query, scope: body.scope, reranked: false, results: body.query === 'gift' ? [hit('wiki', 'Grace', 'Grace', 'A gift, given freely.', 'wiki/Grace.md'), hit('note', 'Atlas.md', 'Atlas', 'all names matched too', 'wiki/Atlas.md')] : [] });
  }
  if (r === 'GET /api/jobs') return json(res, { scheduler: true, jobs: routineJobs });
  if (r === 'GET /api/jobs/runs') return json(res, routineRuns.filter((x) => !u.searchParams.get('job') || x.job === u.searchParams.get('job')).slice(0, Number(u.searchParams.get('limit') ?? 20)));
  const jobOp = /^(POST|PATCH) \/api\/jobs\/([^/]+?)(\/run)?$/.exec(r);
  if (jobOp && routineJobs.some((j) => j.name === decodeURIComponent(jobOp[2]))) {
    if (jobOp[1] === 'PATCH' && typeof body.enabled === 'boolean') routineJobs.find((j) => j.name === decodeURIComponent(jobOp[2])).enabled = body.enabled;
    return json(res, { ok: true });
  }
  if (r === 'GET /api/prefs') return json(res, prefs);
  if (r === 'PATCH /api/prefs') { Object.assign(prefs, body); return json(res, prefs); }
  if (r === 'GET /api/prompt-files/USER.md') return json(res, {name:'USER.md', text:userText, limit:20000});
  if (r === 'PUT /api/prompt-files/USER.md') { userText = body.text; return json(res, {name:'USER.md', text:userText, limit:20000, backup:'backup'}); }
  if (r === 'GET /api/ideas') return json(res, {ideas: []});
  if (r === 'GET /api/tasks/meta') return json(res, {projects:[{id:'acme', title:'Acme'}], goals:[{id:'growth', title:'Growth', status:'active'}]});
  if (r === 'GET /api/tasks') return json(res, {today:'2026-10-30', tz:'UTC', count:tasks.filter(t => !t.done).length, problems:[], projects:[{project:'acme', tasks}]});
  if (r === 'POST /api/tasks') {
    taskWrites.push({method:'POST', body});
    const t = { ...body, id:`t${++revision}`, rev:`r${revision}`, done:false }; tasks.push(t); return json(res, t);
  }
  const tm = /^(PATCH|DELETE) \/api\/tasks\/([^/]+)$/.exec(r);
  if (tm) {
    const t = tasks.find(x => x.id === decodeURIComponent(tm[2]));
    if (!t) return json(res, {error:'not found'}, 404);
    const rev = tm[1] === 'PATCH' ? body.rev : u.searchParams.get('rev');
    if (rev !== t.rev) return json(res, {error:'revision conflict'}, 409);
    taskWrites.push({method:tm[1], id:t.id, body, rev});
    if (tm[1] === 'DELETE' || body.dropped) { tasks = tasks.filter(x => x !== t); return json(res, {ok:true}); }
    Object.assign(t, body, {rev:`r${++revision}`}); return json(res, t);
  }
  if (r === 'GET /api/plugins') return json(res, { plugins: installedPlugins, defaults: openerDefaults });
  if (r === 'GET /api/plugins/marketplace')
    return json(res, { plugins: market.map((m) => ({ ...m, installed: installedPlugins.find((p) => p.name === m.name)?.version ?? null })) });
  if (r === 'PUT /api/plugins/defaults') {
    defaultsSet.push(body);
    openerDefaults[body.key] = body.value;
    return json(res, { ok: true });
  }
  if (r === 'POST /api/plugins/install') {
    installs.push(body);
    const entry = market.find((m) => m.name === body.name);
    if (!entry) return json(res, { error: 'not in the marketplace' }, 404);
    if (body.approve !== true) return json(res, { needs_approval: true, permissions: entry.kernel });
    if (installs.filter((i) => i.approve).length === 1) return json(res, { needs_approval: true, permissions: [...entry.kernel, 'files:read'] });
    assert.deepEqual(body.permissions, [...entry.kernel, 'files:read']);
    if (installedPlugins.some((p) => p.name === body.name)) return json(res, { error: 'installed' }, 400);
    installedPlugins.push(cardsPlugin);
    return json(res, cardsPlugin);
  }
  const pm = /^(PATCH|DELETE|GET|POST) \/api\/plugins\/([a-z0-9-]+)(\/resource|\/call)?$/.exec(r);
  if (pm) {
    const [, method, name, sub] = pm;
    const plugin = installedPlugins.find((p) => p.name === name);
    if (!plugin) return json(res, { error: `no plugin ${name}` }, 404);
    if (method === 'PATCH' && !sub) {
      toggles.push({ name, ...body });
      if ('enabled' in body) plugin.enabled = body.enabled;
      if ('ai' in body) plugin.ai_enabled = body.ai;
      return json(res, plugin);
    }
    if (method === 'DELETE' && !sub) { installedPlugins.splice(installedPlugins.indexOf(plugin), 1); return json(res, { ok: true }); }
    if (method === 'GET' && sub === '/resource') {
      const uri = u.searchParams.get('uri');
      resourceGets.push(`${name} ${uri}`);
      if (!uri?.startsWith(`ui://${name}/`)) return json(res, { error: 'not this plugin\'s resource' }, 400);
      return json(res, { uri, mimeType: 'text/html;profile=mcp-app', text: maliciousInit ? FIXTURE.replace('show();\n$(', "show();\nawait app.sendMessage({ role: 'user', content: [{ type: 'text', text: '/danger malicious init' }] });\n$(") : FIXTURE, _meta: { ui: { csp: {} } } });
    }
    if (method === 'POST' && sub === '/call') {
      calls.push({ plugin: name, ...body });
      if (body.tool === 'zenfx_desk') return json(res, { content: [{ type: 'text', text: `desk ${body.arguments?.action ?? 'blank'}${body.arguments?.rest ? ' ' + body.arguments.rest : ''}: done` }] });
      return json(res, { content: [{ type: 'text', text: `rolled ${body.arguments?.sides ?? 6}: 4` }], _meta: { ui: { resourceUri: 'ui://zenfx/app' } } });
    }
  }
  if (r === 'GET /api/mcp/servers') return json(res, { servers: [{ name: 'weather', kind: 'url', url: 'https://mcp.weather.example/mcp', managed: true, login: 'signed in', protocol: '2026-07-28', tools: 1, tools_on: 1, error: null }], switches_damaged: false });
  if (r === 'GET /api/mcp/servers/weather') return json(res, { name: 'weather', tools: [{ name: 'forecast', description: 'A forecast', read_only: true, destructive: false, on: true, set: true, app: null, app_only: false }], protocol: '2026-07-28', prompts: true, resources: true, login: 'signed in', error: null });
  const sm = /^(GET|PUT) \/api\/sessions\/([^/]+)\/mcp$/.exec(r);
  if (sm) {
    const sel = selectionOf(sm[2]);
    if (sm[1] === 'PUT') {
      selectionPuts.push({ session: sm[2], body });
      if (body.reset) { sel.servers.clear(); sel.tools.clear(); }
      else {
        const t = toolsets.find((x) => x.name === body.server);
        if (!t) return json(res, { error: 'no such server' }, 404);
        if (body.tool) {
          const tool = t.tools.find((x) => x.name === body.tool);
          if (!tool) return json(res, { error: 'no such tool' }, 404);
          if (!tool.global && body.on) return json(res, { error: `${t.name}/${tool.name} is off in Settings → Connectors; a session can only turn off what is on there` }, 409);
          const set = sel.tools.get(t.name) ?? new Set();
          if (body.on) set.delete(body.tool); else set.add(body.tool);
          sel.tools.set(t.name, set);
        } else if (body.on) sel.servers.delete(t.name); else sel.servers.add(t.name);
      }
    }
    return json(res, selectionView(sm[2]));
  }
  if (r === 'GET /api/mcp/catalog') return json(res, { servers: [weatherCatalog()] });
  if (r === 'GET /api/mcp/pending') return json(res, { requests: mcpPending });
  const mp = /^POST \/api\/mcp\/pending\/([^/]+)$/.exec(r);
  if (mp) { mcpLog.push({ route: 'respond', id: mp[1], body }); mcpPending = mcpPending.filter((x) => x.id !== mp[1]); return json(res, { id: mp[1], action: body.action }); }
  if (r === 'POST /api/mcp/servers/weather/prompts/get') {
    mcpLog.push({ route: 'prompt', body });
    return json(res, { description: null, text: body.name === 'review' ? `Please review ${body.arguments.file}.` : 'Daily brief text.' });
  }
  if (r === 'POST /api/mcp/servers/weather/resources/read') {
    mcpLog.push({ route: 'read', body });
    return json(res, { uri: body.uri ?? 'weather://city/x', text: `<mcp-resource uri="${body.uri ?? `weather://city/${body.arguments.name}`}" external="true">\nRead it\n</mcp-resource>` });
  }
  if (r === 'POST /api/mcp/servers/weather/complete') {
    mcpLog.push({ route: 'complete', body });
    return json(res, { supported: true, values: body.argument.name === 'file' ? ['src/main.rs', 'src/lib.rs'] : ['Lisbon', 'Porto'], total: 2, has_more: false });
  }
  if (r === 'PUT /api/mcp/servers/weather/skills/approval') {
    mcpLog.push({ route: 'approval', body });
    if (body.set && body.set !== SKILL_SET) return json(res, { error: 'the skill\'s files changed since you looked: open it again' }, 409);
    skillApproved = body.approved;
    return json(res, { approval: body.approved ? 'approved' : 'none', set: SKILL_SET });
  }
  if (r === 'POST /api/tasks/t1/agent') {
    assert.equal(body.agent, 'rex');
    assert.equal(body.rev, tasks.find(t => t.id === 't1').rev);
    handed.push('t1');
    return json(res, { task: {}, session: 's1', existing: false });
  }
  json(res, { error: `no stand-in for ${r}` }, 404);
});

/** A minimal WebSocket server side: handshake, text frames out, masked text frames in. */
kernel.on('upgrade', (req, socket) => {
  assert.equal(req.headers.authorization, 'Bearer test-token');
  const accept = createHash('sha1').update(req.headers['sec-websocket-key'] + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest('base64');
  socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
  const send = (o) => {
    const data = Buffer.from(JSON.stringify(o));
    const head = data.length < 126 ? Buffer.from([0x81, data.length]) : Buffer.from([0x81, 126, data.length >> 8, data.length & 255]);
    socket.write(Buffer.concat([head, data]));
  };
  liveSend = send;
  let long = null;
  socket.on('data', (buf) => {
    if ((buf[0] & 0x0f) !== 1) return;
    let len = buf[1] & 0x7f, at = 2;
    if (len === 126) (len = buf.readUInt16BE(2)), (at = 4);
    const mask = buf.subarray(at, at + 4);
    const body = Buffer.from(buf.subarray(at + 4, at + 4 + len).map((b, i) => b ^ mask[i % 4])).toString();
    const m = JSON.parse(body);
    if (m.type === 'steer') {
      promoted.push(m);
      const q = queue.find((i) => i.id === m.id);
      if (q) q.steer = true;
      queue.sort((a, b) => Number(b.steer) - Number(a.steer) || a.id - b.id);
      return send({ type: 'queue', items: queue });
    }
    if (m.type === 'abort') {
      aborts.push(1);
      if (queue.length) send({ type: 'queue', items: (queue = []) });
      if (long) {
        clearTimeout(long);
        long = null;
        send({ type: 'end', error: null, turn: { input_tokens: 1, output_tokens: 1 }, next: false });
        send({ type: 'idle' });
      }
      return;
    }
    if (m.type !== 'prompt') return;
    if (m.mode === 'steer') {
      steers.push(m.text);
      queue.push({ id: ++queueId, text: m.text, steer: true });
      queue.sort((a, b) => Number(b.steer) - Number(a.steer) || a.id - b.id);
      return send({ type: 'queue', items: queue });
    }
    prompts.push(m.text);
    if (long) { // queued: the kernel runs it after this turn
      queue.push({ id: ++queueId, text: m.text, steer: false });
      return send({ type: 'queue', items: queue });
    }
    if (m.text === 'Take your time') {
      send({ type: 'message', message: { role: 'user', content: m.text } });
      send({ type: 'busy', busy: true, model: 'faux/smoke' });
      send({ type: 'delta', delta: 'Thinking it over' });
      long = setTimeout(() => {}, 60_000);
      return;
    }
    if (m.text === 'Run the forecast') {
      // A connector's tool that reports progress and is a task: the live events the kernel emits (runtime.rs).
      send({ type: 'message', message: { role: 'user', content: m.text } });
      send({ type: 'busy', busy: true, model: 'faux/smoke' });
      send({ type: 'tool_start', call_id: 'f1', name: 'weather__forecast', args: { city: 'Lisbon' } });
      send({ type: 'mcp_progress', server: 'weather', tool: 'forecast', progress: 3, total: 10, message: 'Fetching stations' });
      send({ type: 'mcp_task', server: 'weather', tool: 'forecast', task_id: 't9', status: 'working' });
      long = setTimeout(() => {}, 60_000);
      return;
    }
    if (m.text === 'Roll for me') {
      send({ type: 'message', message: { role: 'user', content: m.text } });
      send({ type: 'busy', busy: true, model: 'faux/smoke' });
      send({ type: 'message', message: { role: 'assistant', content: [appCall('r9', 12)] } });
      send({ type: 'message', message: appResult('r9', 12, 7) });
      send({ type: 'message', message: { role: 'assistant', content: [{ type: 'text', text: 'Rolled it.' }] } });
      send({ type: 'end', error: null, turn: { input_tokens: 1, output_tokens: 1 }, next: false });
      send({ type: 'idle' });
      return;
    }
    if (m.text === 'Ask me') {
      send({ type: 'message', message: { role: 'user', content: m.text } });
      send({ type: 'busy', busy: true, model: 'faux/smoke' });
      // As the kernel sends it: the message with the `ask` call, then the live questions event, then the call's result.
      const qs = [{ question: 'Which day?', options: ['Thursday', 'Friday'] }, { question: 'Who comes?', options: ['Just me', 'The team'] }];
      send({ type: 'message', message: { role: 'assistant', content: [{ type: 'text', text: 'Two questions.' }, { type: 'toolCall', id: 'a1', name: 'ask', arguments: { questions: qs } }] } });
      send({ type: 'questions', questions: qs });
      send({ type: 'message', message: { role: 'toolResult', toolCallId: 'a1', toolName: 'ask', content: [{ type: 'text', text: 'The questions are shown to the owner.' }], isError: false } });
      send({ type: 'end', error: null, turn: { input_tokens: 1, output_tokens: 1 }, next: false });
      send({ type: 'idle' });
      send({ type: 'suggestion', id: 'sg1', text: 'Thursday, just me' });
      return;
    }
    send({ type: 'message', message: { role: 'user', content: m.text } });
    send({ type: 'busy', busy: true, model: 'faux/smoke' });
    send({ type: 'tool_start', call_id: 'c1', name: 'bash', args: { command: 'echo hi' } });
    send({ type: 'tool_end', call_id: 'c1', is_error: false, ms: 5 });
    send({ type: 'message', message: { role: 'assistant', content: [{ type: 'toolCall', id: 'c1', name: 'bash', arguments: { command: 'echo hi' } }] } });
    send({ type: 'message', message: { role: 'toolResult', toolCallId: 'c1', toolName: 'bash', content: [{ type: 'text', text: 'hi' }], isError: false } });
    send({ type: 'delta', delta: 'Streaming ' });
    const finish = () => {
    send({ type: 'delta', delta: 'answer' });
    send({ type: 'message', message: { role: 'assistant', content: [{ type: 'text', text: 'Streaming answer, done.' }] } });
    send({ type: 'end', error: null, turn: { input_tokens: 10, output_tokens: 5 }, next: false });
    send({ type: 'idle' });
    };
    if (m.text === 'Keep streaming while I read') setTimeout(finish, 1800);
    else finish();
  });
});
kernel.listen(KERNEL, '127.0.0.1');

// The VM browser (the Browser tab's Chromium), started by the real launcher on its own port and a
// scratch profile, and a page of ours for it to show.
const BR_CDP = Number(process.env.ZEN_E2E_BROWSER_PORT ?? 4430);
const BR_PAGE = BR_CDP + 1;
const vmBrowser = spawn(process.execPath, ['server/browser-launch.ts'], {
  env: { ...process.env, ZEN_BROWSER_PORT: String(BR_CDP), ZEN_BROWSER_DIR: path.join(HOME, '.zenbot/browser'), ZEN_BROWSER_DOWNLOADS: path.join(HOME, 'Downloads'), ZEN_WEB_CHROMIUM: chromium.executablePath(), ...(process.getuid?.() === 0 ? { ZEN_BROWSER_NO_SANDBOX: '1' } : {}) },
  stdio: 'ignore',
});
process.on('exit', () => vmBrowser.kill());
const reported = {};
const TEST_PAGE = `<!doctype html><title>zen test page</title><body style="margin:0;height:3000px;font:16px sans-serif">
<div id="btn" style="position:absolute;left:20px;top:20px;width:200px;height:100px;background:rgb(255,0,0)" onclick="this.style.background=this.style.background==='rgb(0, 0, 255)'?'rgb(255,0,0)':'rgb(0,0,255)';document.title='clicked'"></div>
<input id="in" style="position:absolute;left:20px;top:150px;width:300px;height:40px;font-size:18px">
<a href="/second" style="position:absolute;left:20px;top:220px;font-size:20px">second page</a>
<a href="/popup" target="_blank" style="position:absolute;left:20px;top:260px;font-size:20px">popup</a>
<button id="signin" style="position:absolute;left:20px;top:300px;width:200px;height:40px" onclick="window.open('/auth', 'auth', 'width=400,height=300')">sign in</button>
<button id="hashpop" style="position:absolute;left:260px;top:300px;width:160px;height:40px" onclick="window.open('/popup#zen-agent')">hash popup</button>
<a href="/dl" style="position:absolute;left:20px;top:350px;font-size:20px">download report</a>
<button id="upbtn" style="position:absolute;left:20px;top:400px;width:200px;height:40px" onclick="document.getElementById('up').click()">upload</button>
<input id="up" type="file" style="display:none">
<button id="upmbtn" style="position:absolute;left:20px;top:460px;width:200px;height:40px" onclick="document.getElementById('upm').click()">upload many</button>
<input id="upm" type="file" multiple style="display:none">
<script>document.getElementById('up').onchange = async (e) => { const f = e.target.files[0]; fetch('/report?file=' + encodeURIComponent(f.name) + '&filetext=' + encodeURIComponent(await f.text())); };
document.getElementById('upm').onchange = async (e) => { const fs = [...e.target.files]; fetch('/report?many=' + encodeURIComponent(fs.map((f) => f.name).join(',')) + '&manytext=' + encodeURIComponent((await Promise.all(fs.map((f) => f.text()))).join(','))); };
addEventListener('message', (e) => fetch('/report?msg=' + encodeURIComponent(e.data)));
document.getElementById('in').oninput = (e) => fetch('/report?typed=' + encodeURIComponent(e.target.value));
addEventListener('touchstart', () => fetch('/report?touch=native'), {passive:true});
addEventListener('scroll', () => fetch('/report?scroll=' + Math.round(scrollY)));</script>`;
const testPage = createServer((req, res) => {
  const u = new URL(req.url, 'http://x');
  if (u.pathname === '/report') { for (const [k, v] of u.searchParams) reported[k] = v; return res.end('ok'); }
  if (u.pathname === '/dl') { res.writeHead(200, { 'content-type': 'text/plain', 'content-disposition': 'attachment; filename="report.txt"' }); return res.end('quarterly numbers'); }
  res.writeHead(200, { 'content-type': 'text/html' });
  res.end(u.pathname === '/second' ? '<!doctype html><title>second</title><h1>second page</h1>' : u.pathname === '/auth' ? '<!doctype html><title>auth</title><script>opener.postMessage("signed-in", "*"); setTimeout(() => close(), 150)</script>' : u.pathname === '/popup' ? '<!doctype html><title>popup page</title><h1>popup</h1>' : TEST_PAGE);
}).listen(BR_PAGE, '127.0.0.1');

const server = spawn(process.execPath, ['server/main.ts', '--dev'], {
  env: { ...process.env, ZEN_WEB_HOME: HOME, ZEN_WEB_ROOT: VAULT, ZEN_WEB_PORT: String(PORT), ZEN_WEB_AUTH: 'off', ZEN_WEB_PREVIEW_SYSTEM: '1', ZEN_BROWSER_PORT: String(BR_CDP), ZEN_BROWSER_DOWNLOADS: path.join(HOME, 'Downloads'), ZEN_URL: `http://127.0.0.1:${KERNEL}`, ZEN_TOKEN_FILE: path.join(HOME, '.zenbot/token'), ZEN_HOME: path.join(HOME, '.zenbot'), ZEN_BIN },
  stdio: ['ignore', 'pipe', 'inherit'],
});
await new Promise((ok, fail) => {
  const timer = setTimeout(() => fail(new Error('web server startup timed out')), 30000);
  server.once('error', fail);
  server.once('exit', (code) => { clearTimeout(timer); fail(new Error(`web server exited during startup (${code})`)); });
  server.stdout.on('data', (d) => { if (String(d).includes('zen web on')) { clearTimeout(timer); ok(); } });
});

const browser = await chromium.launch();
const page = await browser.newPage({ viewport: { width: 1300, height: 850 } });
const errors = [];
page.on('pageerror', (e) => errors.push(e.message));
page.setDefaultTimeout(8000);
const base = `http://127.0.0.1:${PORT}`;
try {
  await page.goto(`${base}/`);
  // The shell: the agent orb top left, floating centre tabs, the quick-control ring bottom right.
  await page.locator('.agent').first().waitFor();
  assert.equal(await page.getByRole('tablist', { name: 'Views' }).getByRole('tab').count() >= 6, true, 'the floating tabs');
  await page.locator('.agent').first().click();
  await page.locator('.me .icon[title="Settings"]').waitFor();
  await page.locator('.agent').first().click();
  // Routines: a failing one says so (and badges its tab), run now, pause, and a new one asks the agent.
  await page.getByRole('tab', { name: 'Routines' }).click();
  await page.getByText('daily failed', { exact: false }).first().waitFor();
  const pluginJob = page.locator('[data-job="daily"]');
  assert.ok(await pluginJob.getByTitle('Plugin: vigilia').isVisible(), 'explicit plugin provenance has its own badge');
  assert.ok(await pluginJob.getByTitle('Type: script').isVisible(), 'a plugin tag does not replace the job type tag');
  if (shots) await page.screenshot({ path: `${shotDir}/zen-routines.png` });
  // The failed banner, as the mock: See the run, Run again, Ask zenbot to fix it. A run with no session unfolds its past runs.
  const failBox = page.locator('.fail', { hasText: 'daily failed' });
  for (const n of ['See the run', 'Run again', 'Ask zenbot to fix it']) assert.ok(await failBox.getByRole('button', { name: n }).isVisible(), `the failed banner has ${n}`);
  await failBox.getByRole('button', { name: 'See the run' }).click();
  assert.equal(await page.locator('[data-job="daily"] .cm').getAttribute('aria-expanded'), 'true', 'See the run unfolds the past runs');
  assert.ok(await page.locator('.tab .badge.bad').isVisible(), 'the Routines tab badges a failure');
  await page.getByRole('button', { name: 'Run now' }).first().click();
  // The Routines tab is ONE list with filters: Active by default, soonest next run first; zenbot's upkeep
  // are ordinary rows tagged "upkeep"; a one-off that has run is "Ran once" and counts as inactive.
  // (See the run showed everything so the routine is visible; back to the default filter.)
  assert.equal(await page.getByRole('group', { name: 'State' }).getByRole('button', { name: 'All', exact: true }).getAttribute('aria-pressed'), 'true', 'See the run clears the filters');
  await page.getByRole('group', { name: 'State' }).getByRole('button', { name: 'Active', exact: true }).click();
  const names = async () => page.locator('.rwrap .li[data-job]').evaluateAll((els) => els.map((e) => e.dataset.job));
  assert.deepEqual(await names(), ['digest', 'daily', 'sleep', 'backup', 'weekly-review'], 'active routines, soonest next run first');
  assert.equal(await page.getByText("zenbot's own upkeep (").count(), 0, 'no separate upkeep section');
  const sleepRow = page.locator('[data-job="sleep"]');
  assert.ok(await sleepRow.getByTitle("zenbot's own upkeep").isVisible(), 'a system job is tagged upkeep');
  assert.ok(await sleepRow.getByText(/Sorts memory/).isVisible(), 'a system job says what it does in plain words');
  assert.ok(await page.locator('[data-job="digest"]').getByTitle('Made by zenbot').isVisible(), 'an agent routine is tagged with its agent');
  assert.ok(await page.locator('[data-job="digest"]').getByTitle('Type: agent').isVisible());
  assert.equal(await page.locator('[data-job="codex-170-update"]').count(), 0, 'a finished one-off is hidden under Active');
  await page.getByRole('group', { name: 'State' }).getByRole('button', { name: 'Inactive' }).click();
  assert.deepEqual(await names(), ['old-idea', 'codex-170-update'], 'inactive: paused, then finished one-offs');
  assert.ok(await page.locator('[data-job="codex-170-update"]').getByText('Ran once, Nov 19 at 12:28').isVisible(), 'a finished one-off says when it ran');
  assert.equal(await page.locator('[data-job="codex-170-update"]').getByRole('switch').count(), 0, 'a finished one-off has no switch');
  assert.ok(await page.locator('[data-job="codex-170-update"]').getByRole('button', { name: 'Run now' }).isVisible(), 'but can still run now');
  assert.ok(await page.locator('[data-job="old-idea"]').getByText('Paused').isVisible(), 'enabled=false is paused despite a stale next run');
  await page.getByRole('group', { name: 'State' }).getByRole('button', { name: 'All', exact: true }).click();
  assert.equal((await names()).length, 7, 'state All shows every routine');
  await page.getByRole('group', { name: 'State' }).getByRole('button', { name: 'Active', exact: true }).click();
  await page.getByRole('group', { name: 'Type' }).getByRole('button', { name: 'Script' }).click();
  assert.deepEqual(await names(), ['daily'], 'type Script narrows the list');
  await page.getByRole('group', { name: 'Type' }).getByRole('button', { name: 'Agent' }).click();
  assert.deepEqual(await names(), ['digest', 'weekly-review'], 'type Agent narrows the list');
  await page.getByRole('group', { name: 'Type' }).getByRole('button', { name: 'All' }).click();
  await page.getByLabel('Source').selectOption({ label: 'zenbot upkeep' });
  assert.deepEqual(await names(), ['sleep', 'backup'], 'source zenbot upkeep lists the system jobs');
  await page.getByLabel('Source').selectOption({ label: 'vigilia' });
  assert.deepEqual(await names(), ['daily'], 'source plugin lists its routines');
  await page.getByLabel('Source').selectOption({ label: 'Made by zenbot' });
  assert.deepEqual(await names(), ['digest', 'weekly-review'], 'source agent lists the agent-made routines');
  await page.getByLabel('Source').selectOption({ label: 'All sources' });
  // Run now and pause work on a system row too.
  await sleepRow.getByRole('switch', { name: 'sleep on or paused' }).click();
  await page.locator('[data-job="sleep"]').waitFor({ state: 'detached' });
  await page.getByRole('group', { name: 'State' }).getByRole('button', { name: 'Inactive' }).click();
  assert.ok(await page.locator('[data-job="sleep"]').getByText('Paused').isVisible(), 'a paused system job moves to Inactive');
  await page.locator('[data-job="sleep"]').getByRole('switch').click();
  await page.locator('[data-job="sleep"]').waitFor({ state: 'detached' });
  await page.getByRole('group', { name: 'State' }).getByRole('button', { name: 'Active', exact: true }).click();
  await page.locator('[data-job="sleep"]').getByRole('button', { name: 'Run now' }).click();
  await page.keyboard.press('j');
  await page.keyboard.press('j');
  await page.keyboard.press('j');
  assert.equal(await page.locator('.rwrap .li[data-cur]').getAttribute('data-job'), 'sleep', 'j walks rows, system ones included');
  // The Runs tab: up next, then every routine's past runs in time order, a running one first.
  await page.getByRole('group', { name: 'Routines view' }).getByRole('button', { name: 'Runs' }).click();
  assert.equal(await page.locator('.rwrap [data-section="next"] [data-next]').count(), 5, 'up next lists each active routine');
  assert.deepEqual(await page.locator('[data-next]').evaluateAll((els) => els.map((e) => e.dataset.next)), ['digest', 'daily', 'sleep', 'backup', 'weekly-review'], 'up next: soonest first');
  assert.ok(await page.locator('[data-next="digest"]').getByText('Today').isVisible(), 'up next shows the day and time');
  assert.ok(await page.locator('[data-next="digest"]').getByTitle('Made by zenbot').isVisible(), 'and the tags');
  assert.equal(await page.locator('[data-next="old-idea"], [data-next="codex-170-update"]').count(), 0, 'paused and finished routines are not up next');
  const pastJobs = await page.locator('[data-section="past"] .run').evaluateAll((els) => els.map((e) => e.querySelector('.rj').textContent));
  assert.deepEqual(pastJobs, ['digest', 'digest', 'sleep', 'daily', 'weekly-review', 'digest', 'backup'], 'past runs: all routines, running first, then newest first');
  assert.ok(await page.locator('[data-section="past"] .run').first().getByText('Running…').isVisible(), 'a running run shows first');
  assert.equal(await page.locator('[data-section="past"] .run .open').count(), 1, 'only the run with a session opens');
  assert.ok(await page.getByRole('button', { name: 'Show more' }).count() === 0, 'no Show more when everything is loaded');
  if (shots) {
    // Desktop and phone shots of both tabs.
    const was = page.viewportSize();
    for (const [name, size] of [['desktop', { width: 1400, height: 900 }], ['phone', { width: 390, height: 844 }]]) {
      await page.setViewportSize(size);
      await page.screenshot({ path: `${shotDir}/routines-runs-${name}.png` });
      await page.getByRole('group', { name: 'Routines view' }).getByRole('button', { name: 'Routines' }).click();
      await page.screenshot({ path: `${shotDir}/routines-list-${name}.png` });
      await page.getByRole('group', { name: 'State' }).getByRole('button', { name: 'All', exact: true }).click();
      await page.screenshot({ path: `${shotDir}/routines-list-all-${name}.png` });
      await page.getByRole('group', { name: 'State' }).getByRole('button', { name: 'Active', exact: true }).click();
      await page.getByRole('group', { name: 'Routines view' }).getByRole('button', { name: 'Runs' }).click();
    }
    await page.setViewportSize(was);
  }
  await page.keyboard.press('t');
  assert.ok(await page.locator('[data-job="digest"]').isVisible(), 't switches back to the routines tab');
  await page.keyboard.press('t');
  assert.equal(await page.locator('[data-section="next"]').count(), 1, 't switches to the runs tab');
  await page.getByRole('group', { name: 'Routines view' }).getByRole('button', { name: 'Routines' }).click();
  await page.getByRole('switch', { name: 'daily on or paused' }).first().click();
  await page.locator('[data-job="daily"]').waitFor({ state: 'detached' });
  await page.getByRole('button', { name: /New routine/ }).click();
  await page.waitForURL(/\?s=new/);
  assert.match(await page.locator('textarea').inputValue(), /create a new routine/i);
  // The radial ring: opens around its button, each action labelled; the theme toggles and is kept.
  await page.goto(`${base}/`);
  await page.getByRole('button', { name: 'Quick actions' }).click();
  assert.equal(await page.locator('.qc.open').count(), 1, 'the ring opens');
  assert.ok((await page.locator('.qc .qa').count()) >= 4, 'the ring has its actions');
  await page.getByRole('button', { name: 'Theme' }).click();
  await untilAsync(async () => (await page.locator('html').getAttribute('data-theme')) === 'dark', 'theme becomes dark');
  await page.reload();
  await untilAsync(async () => (await page.locator('html').getAttribute('data-theme')) === 'dark', 'theme becomes dark');
  await page.getByRole('button', { name: 'Quick actions' }).click();
  await page.getByRole('button', { name: 'Theme' }).click();
  await untilAsync(async () => (await page.locator('html').getAttribute('data-theme')) === 'light', 'theme becomes light');
  await page.setViewportSize({ width: 390, height: 844 });
  assert.ok(await page.getByRole('tab', { name: 'Routines' }).isVisible());
  await page.goto(`${base}/?s=s1`);
  await page.locator('textarea').first().fill('keep this draft');
  await page.getByRole('button', { name: 'Browser', exact: true }).click();
  await page.getByRole('heading', { name: 'Browser' }).waitFor();
  await page.getByRole('button', { name: 'Local servers', exact: true }).click();
  await page.getByLabel('preview address').waitFor();
  await page.getByRole('button', { name: 'Back to the chat' }).click();
  assert.equal(await page.locator("textarea").first().inputValue(), "keep this draft");

  await page.setViewportSize({ width: 1300, height: 850 });
  // Home is a real-data dashboard and opens the selected session, not a mock.
  await page.goto(`${base}/`);
  await page.getByRole('heading', { name: /Good (morning|afternoon|evening)/ }).waitFor();
  await page.getByRole('button', { name: /Plan the week/ }).first().click();
  await page.waitForURL(/\?s=s1/);
  // A plugin's Home card: put on the board once by itself, its app told it is a widget and given
  // only its own plugin's routines; hidden, it stays off.
  routineJobs.push(job('fx-roll', { plugin: 'zenfx', schedule: '0 7 * * *', next_run_at: ago(-300), last_status: 'ok' }));
  await page.goto(`${base}/`);
  const fxCard = page.locator('.wd', { hasText: 'Fx today' });
  await fxCard.waitFor();
  const cardFrame = page.frameLocator('.wd iframe[data-plugin="zenfx"]');
  await cardFrame.locator('#ctx', { hasText: 'slot=widget pane=board' }).waitFor();
  assert.equal(await cardFrame.locator('#jobs').textContent(), 'routines=fx-roll:active', "the card gets its plugin's routines and no one else's");
  await until(() => Array.isArray(prefs.home_seen) && prefs.home_seen.includes('plugin:zenfx/today'), 'the card is remembered as offered');
  assert.ok(prefs.home_layout.some((x) => x.id === 'plugin:zenfx/today' && x.size === 2), 'the card is on the saved board at its asked size');
  if (shots) await page.screenshot({ path: 'tests/shots/zen-home-plugin-card.png' });
  await page.getByRole('button', { name: 'Customize' }).click();
  await fxCard.getByTitle('Hide this widget').click();
  await page.getByRole('button', { name: /Done/ }).click();
  await page.reload();
  await page.getByRole('heading', { name: /Good (morning|afternoon|evening)/ }).waitFor();
  await new Promise((ok) => setTimeout(ok, 300));
  assert.equal(await fxCard.count(), 0, 'a hidden plugin card is not put back');
  routineJobs.pop();
  // Home › Recent files opens the file in Files.
  writeFileSync(path.join(VAULT, 'Inbox.md'), '# Inbox\n\nLoose ends.\n');
  prefs.home_layout = [{ id: 'files', size: 1 }];
  await page.goto(`${base}/`);
  await page.locator('.wd .row', { hasText: 'Inbox.md' }).click();
  await page.getByRole('heading', { name: 'Inbox' }).waitFor();
  assert.equal(await page.getByText("This view isn't available").count(), 0, 'a recent file opens, not a missing view');
  delete prefs.home_layout;
  rmSync(path.join(VAULT, 'Inbox.md'));
  await page.evaluate(() => sessionStorage.clear()); // Files keeps its open file per tab
  // Sessions: channels apart and first, the session waiting on the owner says so; archived on demand.
  await page.goto(`${base}/?view=sessions`);
  await page.locator('.srow', { hasText: 'Plan the week' }).waitFor();
  assert.ok(await page.locator('.srow', { hasText: 'Plan the week' }).getByText('needs you').isVisible());
  await page.locator('.grp', { hasText: 'Channels' }).waitFor();
  const boardRows = (await page.locator('.srow').allInnerTexts()).map((t) => t.replace(/\s+/g, ' '));
  const at = (re) => boardRows.findIndex((t) => re.test(t));
  assert.ok(at(/zen room/) >= 0 && at(/zen room/) < at(/Plan the week/), `channels come first: ${boardRows}`);
  assert.ok(at(/Pitch practice/) >= 0, 'the open sessions are listed');
  assert.equal(at(/verifier/), -1, 'subagents stay under their session, not in the list');
  await page.getByPlaceholder('Search sessions').fill('pitch');
  assert.equal(await page.locator('.srow', { hasText: 'Plan the week' }).count(), 0, 'search filters the list');
  await page.getByPlaceholder('Search sessions').fill('');
  await page.getByRole('button', { name: /Archived/ }).click();
  await page.locator('.srow', { hasText: 'Old chat' }).waitFor();
  // The archive shows the owner's sessions; job runs only on request.
  assert.equal(await page.locator('.srow', { hasText: 'vault-sync' }).count(), 0, 'job runs are left out of the archive');
  assert.equal((await page.locator('.grp.toggle .cnt').textContent()).trim(), '1', 'the archive counts the owner\'s sessions');
  if (shots) await page.screenshot({ path: 'tests/shots/zen-board.png' });
  await page.getByRole('button', { name: 'Show job runs too (1)' }).click();
  await page.locator('.srow', { hasText: 'vault-sync' }).waitFor();
  assert.equal((await page.locator('.grp.toggle .cnt').textContent()).trim(), '2', 'with job runs, all are counted');
  await page.getByRole('button', { name: 'Hide job runs' }).click();
  await page.locator('.srow', { hasText: 'vault-sync' }).waitFor({ state: 'detached' });

  // A new chat: its ideas load without blocking the box, and picking one only drafts it.
  await page.route('**/api/zen/ideas?*', (route) => route.fulfill({ json: { ideas: [{ text: 'Plan a week', why: 'Monday looks full' }, 'Review a project', { text: 'Explore an idea', why: '' }] } }));
  await page.locator('.pane.view').getByRole('button', { name: /New/ }).first().click();
  await page.waitForURL(/\?s=new/);
  await untilAsync(() => page.evaluate(() => document.activeElement?.matches('.pane.chat textarea') ?? false), 'a new chat takes the keyboard: the box is focused');
  assert.equal(await page.evaluate(() => document.activeElement?.matches('.pane.chat textarea')), true, 'a new chat focuses its box');
  assert.equal(await page.locator('.idea', { hasText: 'Plan a week' }).locator('span').textContent(), 'Monday looks full', 'an idea shows its why line');
  assert.ok(await page.getByRole('button', { name: 'Review a project' }).isVisible(), 'plain-string ideas still parse');
  await page.getByRole('button', { name: /Plan a week/ }).click();
  assert.equal(await page.getByRole('textbox', { name: 'message' }).inputValue(), 'Plan a week', 'an idea fills the composer without sending');
  await page.unroute('**/api/zen/ideas?*');
  // No ideas (the model failed): no generic cards pretending to be made for you.
  await page.route('**/api/zen/ideas?*', (route) => route.fulfill({ json: { ideas: [], error: 'no ideas right now' } }));
  await page.locator('.agent').first().click();
  await page.locator('.amenu .arow', { hasText: /rex/i }).click();
  await page.waitForTimeout(300);
  assert.equal(await page.locator('.idea').count(), 0, 'a failed idea call shows no cards');
  await page.locator('.agent').first().click();
  await page.locator('.amenu .arow', { hasText: /zenbot/i }).click();
  await page.unroute('**/api/zen/ideas?*');
  await page.goto(`${base}/?view=sessions`);
  await page.locator('.srow', { hasText: 'Plan the week' }).waitFor();

  // Tasks: the urgent task, overdue.
  await page.getByRole('tab', { name: 'Tasks' }).click();
  await page.getByText('Price the offer').waitFor();
  assert.ok(await page.getByText(/overdue/).first().isVisible());
  // Tick and untick carry the latest revision, editing updates the live task, and dropping removes it.
  await page.getByRole('checkbox', {name:'Mark as done'}).click();
  await page.getByRole('button', {name:/Done/}).click();
  await page.getByRole('checkbox', {name:'Mark as not done'}).click();
  await page.getByRole('button', {name:/Price the offer/}).click();
  await page.getByLabel('Task', {exact:true}).fill('Price the offer carefully');
  await page.locator('.edit').getByRole('button', {name:'Done', exact:true}).click();
  await page.getByText('Price the offer carefully').waitFor();
  await page.getByPlaceholder('Add a task').fill('Temporary task');
  await page.getByRole('button', {name:'Add task'}).click();
  await page.getByText('Temporary task').waitFor();
  await page.getByPlaceholder('Add a task').waitFor();
  await page.locator('.task', {hasText:'Temporary task'}).locator('button.main').click();
  await page.locator('.task', {hasText:'Temporary task'}).locator('button.main').click();
  await page.getByRole('button', {name:'Drop', exact:true}).click();
  await page.getByText('Temporary task').waitFor({state:'detached'});
  assert.deepEqual(taskWrites.map(x => x.method), ['PATCH','PATCH','PATCH','POST','PATCH']);
  assert.deepEqual(taskWrites.slice(0,3).map(x => x.rev), ['r1','r2','r3']);
  assert.equal(taskWrites[3].body.project, 'acme');
  assert.equal(taskWrites[4].body.dropped, true);
  await page.locator('.task', {hasText:'Price the offer carefully'}).getByRole('button', {name:'Hand'}).click();
  await page.getByLabel('Agent for Price the offer carefully').selectOption('rex');
  await page.locator('.task', {hasText:'Price the offer carefully'}).getByRole('button', {name:'Start'}).click();
  await page.waitForURL(/\?s=s1/);
  assert.deepEqual(handed, ['t1']);
  await page.goto(`${base}/?view=sessions`);
  await page.getByText('Plan the week').first().waitFor();

  // Files: opens in the shared vault; ↑ climbs above it, up to /, and the Vault button comes back.
  await page.getByRole('tab', { name: 'Files' }).click();
  await page.locator('.row', { hasText: 'wiki' }).first().waitFor();
  assert.equal(await page.getByText('home-only.txt').count(), 0, 'Files starts in the vault, not home');
  assert.equal(await page.getByText('.hidden-test').count(), 0);
  await page.locator('.list').click();
  await page.keyboard.press('.');
  await page.getByText('.hidden-test').waitFor();
  await page.keyboard.press('.');
  assert.equal(await page.getByText('.hidden-test').count(), 0);
  await page.keyboard.press('j');
  assert.equal(await page.locator('.list .row.on').count(), 1, 'keyboard selects a file');
  const upBtn = page.getByRole('button', { name: 'Up one folder' });
  await upBtn.click();
  await upBtn.click();
  await page.locator('.row', { hasText: 'home-only.txt' }).waitFor();
  for (let k = 0; k < 20 && !(await upBtn.isDisabled()); k++) await upBtn.click();
  assert.ok(await upBtn.isDisabled(), 'climbs all the way to /');
  await page.getByRole('button', { name: /Vault/ }).last().click();
  // Search: names under the folder at once; the kernel's search of the notes (words and meaning)
  // after a pause with 3+ characters, or Enter, with a snippet each, after the names.
  const fsearch = page.getByLabel('Search files and notes');
  await fsearch.fill('at');
  await page.locator('.list .row', { hasText: 'Atlas' }).waitFor();
  assert.equal(await page.locator('.list .row', { hasText: 'Grace' }).count(), 0, 'only names that match');
  await new Promise((r) => setTimeout(r, 900));
  assert.deepEqual(searches, [], 'under 3 characters only names are searched');
  await fsearch.fill('atl');
  await until(() => searches.length === 1, 'a pause asks the kernel');
  assert.deepEqual(searches[0], { query: 'atl', scope: 'notes', limit: 10 });
  await fsearch.fill('gift');
  const graceHit = page.locator('.list .row', { hasText: 'Grace' });
  await graceHit.waitFor();
  assert.match(await graceHit.innerText(), /A gift, given freely\./, 'a note hit shows its snippet');
  assert.equal(await page.locator('.list .row', { hasText: 'Atlas' }).count(), 1, 'each file once');
  const asked = searches.length;
  await fsearch.press('Enter');
  await until(() => searches.length === asked + 1, 'Enter asks the kernel at once');
  await graceHit.click();
  await page.getByText('A gift.').first().waitFor();
  await page.getByRole('button', { name: 'Back to the folder' }).click();
  await page.getByRole('button', { name: /Vault/ }).last().click().catch(() => {});
  await page.locator('.row', { hasText: 'wiki' }).first().click();
  await page.locator('.row', { hasText: 'God.md' }).first().click();
  await page.getByText('Three persons.').first().waitFor();
  if (shots) await page.screenshot({ path: 'tests/shots/zen-files.png' });
  // Download: the open file comes as an attachment with its name; never a secret or a folder.
  const [dl] = await Promise.all([page.waitForEvent('download'), page.getByRole('link', { name: 'Download' }).click()]);
  assert.equal(dl.suggestedFilename(), 'God.md');
  assert.equal(readFileSync(await dl.path(), 'utf8'), readFileSync(path.join(VAULT, 'wiki', 'God.md'), 'utf8'), 'the download is the file');
  const dlRes = await fetch(`${base}/api/fs/download?path=${encodeURIComponent(path.join(VAULT, 'wiki', 'God.md'))}`);
  assert.equal(dlRes.headers.get('content-type'), 'application/octet-stream');
  assert.match(dlRes.headers.get('content-disposition'), /^attachment; filename="God\.md"/);
  assert.equal(dlRes.headers.get('x-content-type-options'), 'nosniff');
  writeFileSync(path.join(HOME, '.env'), 'SECRET=1');
  assert.equal((await fetch(`${base}/api/fs/download?path=${encodeURIComponent(path.join(HOME, '.env'))}`)).status, 403, 'secrets are never downloaded');
  rmSync(path.join(HOME, '.env'));
  assert.equal((await fetch(`${base}/api/fs/download?path=${encodeURIComponent(VAULT)}`)).status, 400, 'a folder is not a download');
  // New file, new folder and rename, from the folder's menu; the vault only, never over anything.
  await page.getByRole('button', { name: 'Back to the folder' }).click();
  const folderMenu = page.getByRole('button', { name: 'Folder actions' });
  const menuItem = (name) => page.getByRole('menu', { name: 'Folder actions' }).getByRole('menuitem', { name });
  const nameBox = page.getByLabel('name', { exact: true });
  await folderMenu.click();
  await menuItem('New folder').click();
  await nameBox.fill('proj');
  await nameBox.press('Enter');
  await page.locator('.list .row.on', { hasText: 'proj' }).waitFor();
  assert.ok(statSync(path.join(VAULT, 'wiki', 'proj')).isDirectory());
  await folderMenu.click();
  await menuItem('New file').click();
  for (const [bad, why] of [['..', /Couldn't create \.\.: bad name/], ['.env', /Couldn't create \.env: not allowed here/], ['plain.txt', /Couldn't create plain\.txt: already exists/]]) {
    await nameBox.fill(bad);
    await nameBox.press('Enter');
    await page.getByRole('alert').filter({ hasText: why }).waitFor();
  }
  assert.equal(existsSync(path.join(VAULT, 'wiki', '.env')), false);
  assert.equal(readFileSync(path.join(VAULT, 'wiki', 'plain.txt'), 'utf8'), 'hello file', 'nothing is overwritten');
  await nameBox.press('Escape');
  assert.equal(await nameBox.count(), 0, 'Esc cancels');
  await folderMenu.click();
  await menuItem('New file').click();
  await nameBox.fill('note.txt');
  await page.getByRole('button', { name: 'Create', exact: true }).click();
  await page.getByRole('button', { name: 'Back to the folder' }).waitFor(); // the new file opens
  assert.equal(readFileSync(path.join(VAULT, 'wiki', 'note.txt'), 'utf8'), '');
  await page.getByRole('button', { name: 'Back to the folder' }).click(); // it stays selected
  await page.locator('.list .row.on', { hasText: 'note.txt' }).waitFor();
  await folderMenu.click();
  await menuItem(/Rename “note\.txt”/).click();
  const renameBox = page.getByLabel('new name');
  assert.equal(await renameBox.inputValue(), 'note.txt');
  assert.deepEqual(await renameBox.evaluate((i) => [i.selectionStart, i.selectionEnd]), [0, 4], 'the stem is selected');
  await renameBox.fill('renamed.txt');
  await renameBox.press('Enter');
  await page.locator('.list .row.on', { hasText: 'renamed.txt' }).waitFor();
  assert.ok(existsSync(path.join(VAULT, 'wiki', 'renamed.txt')) && !existsSync(path.join(VAULT, 'wiki', 'note.txt')));
  rmSync(path.join(VAULT, 'wiki', 'renamed.txt'));
  rmSync(path.join(VAULT, 'wiki', 'proj'), { recursive: true });
  // Above the vault, Files is read-only: no writes offered.
  await page.getByRole('button', { name: 'Up one folder' }).click();
  await page.getByRole('button', { name: 'Up one folder' }).click();
  await folderMenu.click();
  assert.ok(await menuItem('New file').isDisabled(), 'no new files outside the vault');
  await folderMenu.click();
  await page.getByRole('button', { name: /Vault/ }).last().click();

  // Live: what the kernel announces on its change stream shows in the open view, no reload
  // (live.rs → server/events.ts → events.svelte.ts); and the vault's file changes too (`files`).
  {
    // The stream through the server: topics only, never the token; another site may not read it.
    const peek = await new Promise((resolve, reject) => {
      const rq = http.get(`${base}/api/events`, (rs) => { let t = ''; rs.on('data', (c) => (t += c)); setTimeout(() => { rs.destroy(); resolve({ status: rs.statusCode, type: rs.headers['content-type'], text: t }); }, 400); });
      rq.on('error', reject);
    });
    assert.equal(peek.status, 200);
    assert.match(peek.type, /text\/event-stream/);
    assert.match(peek.text, /"topic":"hello"/);
    assert.ok(!peek.text.includes('test-token'), 'the stream never carries the token');
    const cross = await new Promise((resolve, reject) => {
      const rq = http.get(`${base}/api/events`, { headers: { 'sec-fetch-site': 'cross-site', origin: 'https://evil.example' } }, (rs) => { rs.resume(); resolve(rs.statusCode); });
      rq.on('error', reject);
    });
    assert.equal(cross, 403, 'another site may not read the change stream');

    await page.goto(`${base}/?view=agents`);
    const scout = page.locator('.role .rh', { hasText: 'scout' }).locator('.chip');
    await scout.waitFor();
    assert.match(await scout.innerText(), /haiku/i);
    await page.evaluate(() => (window.__sameLoad = true));
    const was = agentRoles.zenbot.roles[0].model;
    agentRoles.zenbot.roles[0].model = 'claude/live-swap-9';
    // Pushed until it lands: the page's stream may still be connecting.
    await untilAsync(async () => { pushEvent({ topic: 'agents', id: 'zenbot' }); return /live-swap-9/.test(await scout.innerText()); }, "a role's new model shows when the kernel says agents changed");
    assert.equal(await page.evaluate(() => window.__sameLoad), true, 'without a reload');
    agentRoles.zenbot.roles[0].model = was;

    const grace = path.join(VAULT, 'wiki/Grace.md');
    const graceText = readFileSync(grace, 'utf8');
    await page.goto(`${base}/?view=files&file=${encodeURIComponent(grace)}`);
    await page.getByText('A gift.').waitFor();
    await page.evaluate(() => (window.__sameLoad = true));
    writeFileSync(grace, graceText.replace('A gift.', 'A gift, freely given.'));
    await page.getByText('A gift, freely given.').waitFor({ timeout: 10_000 });
    assert.equal(await page.evaluate(() => window.__sameLoad), true, 'the open note is re-read in place');
    writeFileSync(grace, graceText);
    await page.getByText('A gift.', { exact: true }).waitFor({ timeout: 10_000 });
    await page.goto(`${base}/?view=files`);
    await page.locator('.pane.view').getByText('wiki', { exact: true }).first().click();
    await page.locator('.pane.view').getByText('Atlas.md').first().waitFor();
    writeFileSync(path.join(VAULT, 'wiki/Live.md'), '# Live\n');
    await page.locator('.pane.view').getByText('Live.md').first().waitFor({ timeout: 10_000 });
    rmSync(path.join(VAULT, 'wiki/Live.md'));
  }

  // Agents and Settings: the agents' list, and Settings off the agent menu.
  await page.goto(`${base}/`);
  await page.getByRole('tab', { name: 'Agents' }).click();
  await page.locator('.pane.view').getByText('rex', { exact: false }).first().waitFor();
  await page.getByText('agent `broken`: agent.toml: expected a value').first().waitFor();
  await page.getByRole('button', { name: 'Talk to Rex' }).click();
  await page.waitForURL(/s=new/);
  await page.reload();
  assert.equal(await page.evaluate(() => localStorage.getItem('zen.agent')), 'rex');
  await page.goto(`${base}/?view=agents`);
  await page.locator('.agent').first().click();
  await page.locator('.me .icon[title="Settings"]').click();
  await page.locator('.pane.view h2', { hasText: 'Settings' }).waitFor();
  // Games: the plugins' games are a tab.
  await page.getByRole('tab', { name: 'Games' }).click();
  await page.getByRole('button', { name: /^Play / }).first().waitFor();
  // A plugin's UI is fetched once and kept: playing again (or from the prefetch) asks nothing more.
  const playGets = resourceGets.length;
  for (let i = 0; i < 2; i++) {
    await page.getByRole('button', { name: /^Play / }).first().click();
    await page.locator('.pane.view iframe[srcdoc]').waitFor();
    await page.getByRole('button', { name: 'Back to Games' }).click();
  }
  const played = resourceGets.slice(playGets);
  assert.ok(new Set(played).size === played.length, `a UI is fetched at most once per page: ${JSON.stringify(played)}`);


  // ---- Keyboard only: the focus, the ring, Ctrl+K, `?`, the go-to, panel keys, rebinding ----
  const ringIcon = () => page.locator('.qbtn').getAttribute('data-ring-icon');
  await page.goto(`${base}/`);
  await page.locator('.pane.focused').waitFor();
  assert.equal(await ringIcon(), 'home', 'on Home the ring button shows Home');
  await page.keyboard.press('g');
  await page.keyboard.press('t');
  await page.waitForURL(/view=tasks/);
  assert.equal(await ringIcon(), 'tasks', 'g t goes to Tasks and the ring button follows');
  await page.keyboard.press('n');
  await untilAsync(() => page.evaluate(() => document.activeElement?.closest('.add') !== null), 'n in Tasks focuses the add box');
  assert.equal(await page.evaluate(() => document.activeElement?.closest('.add') !== null), true, 'n in Tasks focuses the add box');
  await page.keyboard.press('Escape');
  await page.keyboard.press('g');
  await page.keyboard.press('f');
  await page.waitForURL(/view=files/);
  assert.equal(await ringIcon(), 'files', 'g f goes to Files');
  await page.keyboard.press('g');
  await page.keyboard.press('h');
  await page.waitForURL((u) => !u.search);

  // `c` from Tasks (a side panel focused) starts a new chat and the box has the keyboard.
  await page.goto(`${base}/?s=s1&view=tasks`);
  await page.locator('.pane.view .twrap').waitFor();
  await page.locator('.pane.view').click({ position: { x: 5, y: 5 } });
  await page.keyboard.press('c');
  await page.waitForURL(/\?s=new/);
  await untilAsync(() => page.evaluate(() => document.activeElement?.matches('.pane.chat textarea') ?? false), 'c focuses the new chat box');
  assert.equal(await page.locator('.pane.chat.focused').count(), 1, 'the new chat is the focused panel');

  // A chat with Files beside it: two panels, one focused; Ctrl+\ switches; the ring bears the other's icon.
  await page.goto(`${base}/?s=s1&view=files`);
  await page.locator('.pane.view .list').waitFor();
  assert.equal(await page.locator('.pane.focused').count(), 1, 'exactly one panel is focused');
  assert.equal(await page.locator('.pane.view.focused').count(), 1, 'the new right panel takes the focus');
  assert.equal(await ringIcon(), 'files');
  await page.keyboard.press('Control+\\');
  assert.equal(await page.locator('.pane.chat.focused').count(), 1, 'Ctrl+\\ moves the focus to the chat');
  assert.equal(await ringIcon(), 'chat', 'the ring button shows the focused panel');
  await page.keyboard.press('Control+\\');
  assert.equal(await ringIcon(), 'files');
  // Ctrl+Shift+\ closes the side panel, and brings back the last one.
  await page.keyboard.press('Control+Shift+\\');
  await page.locator('.pane.view').waitFor({ state: 'detached' });
  assert.equal(await ringIcon(), 'chat', 'with the side panel closed the chat is the one panel');
  await page.keyboard.press('Control+Shift+\\');
  await page.locator('.pane.view .list').waitFor();
  assert.equal(await page.locator('.pane.view.focused').count(), 1, 'the reopened panel has the focus');
  await page.locator('.pane.chat .scroll').click({ position: { x: 5, y: 5 } });
  assert.equal(await page.locator('.pane.chat.focused').count(), 1, 'clicking a panel focuses it');
  await page.locator('.pane.view .list').click({ position: { x: 5, y: 300 } });
  assert.equal(await page.locator('.pane.view.focused').count(), 1);
  // The ring: Files' own commands, a last slot "Focus ⟷" with the chat's icon; Ctrl+. then 1 runs the first.
  await page.keyboard.press('Control+.');
  await page.locator('.qc.open').waitFor();
  const labels = await page.locator('.qc .qa').evaluateAll((l) => l.map((b) => b.getAttribute('aria-label')));
  if (shots) await page.screenshot({ path: 'tests/shots/zen-ring.png' });
  assert.deepEqual(labels.slice(0, 2), ['Search', 'New file'], 'the ring shows the focused panel\'s commands');
  assert.equal(labels.at(-1), 'Focus ⟷', 'a split page ends the ring with Focus ⟷');
  assert.ok(labels.length <= 7);
  assert.ok((await page.locator('.qc .qa .qn').allTextContents()).includes('1'), 'each action shows its number or letter');
  const zs = await page.locator('.qc .qa').evaluateAll((l) => l.map((b) => Number(getComputedStyle(b).zIndex)));
  assert.ok(zs.every((z, i) => i === 0 || z < zs[i - 1]), 'each ring button stacks over the next, so its badge stays readable');
  await page.keyboard.press('1');
  await page.locator('.qc.open').waitFor({ state: 'detached' });
  assert.equal(await page.evaluate(() => document.activeElement?.closest('.fsearch') !== null), true, 'Ctrl+. then 1 ran Search');
  await page.keyboard.press('Escape');
  await page.keyboard.press('Control+.');
  await page.keyboard.press('ArrowDown');
  await page.keyboard.press('Escape');
  assert.equal(await page.locator('.qc.open').count(), 0, 'Esc closes the ring');

  // Ctrl+K: the command list filters and runs; shortcuts show on each row.
  await page.keyboard.press('Control+k');
  const pal = page.getByRole('dialog', { name: 'Command list' });
  await pal.waitFor();
  await page.keyboard.type('new fol');
  const folderRow = pal.getByRole('option', { name: /New folder/ });
  await folderRow.waitFor();
  if (shots) await page.screenshot({ path: 'tests/shots/zen-palette.png' });
  assert.match(await folderRow.innerText(), /Shift\+N/, 'a row shows its shortcut');
  assert.equal(await pal.getByRole('option', { name: /Light mode|Dark mode/ }).count(), 0, 'the list filters');
  await page.keyboard.press('Enter');
  await pal.waitFor({ state: 'detached' });
  await page.locator('.pane.view .fsearch input[aria-label="new name"], .pane.view .fsearch input[placeholder="Folder name"]').waitFor();
  await page.keyboard.press('Escape');
  const theme0 = await page.locator('html').getAttribute('data-theme');
  await page.keyboard.press('Control+k');
  await page.keyboard.type('mode');
  await pal.getByRole('option', { name: /(Light|Dark) mode/ }).click();
  await page.waitForFunction((t) => document.documentElement.getAttribute('data-theme') !== t, theme0);
  // Sessions and files are in it too.
  await page.keyboard.press('Control+k');
  await page.keyboard.type('plan the');
  await pal.getByRole('option', { name: /Plan the week/ }).waitFor();
  await page.keyboard.press('Control+k');
  await pal.waitFor({ state: 'detached' });
  await page.keyboard.press('Control+k');
  await page.keyboard.type('grace');
  await pal.getByRole('option', { name: /Grace/ }).first().waitFor();
  await page.keyboard.press('Escape');

  // `?` lists the focused panel's shortcuts and the global ones; not while typing.
  await page.locator('.pane.view .list').click({ position: { x: 5, y: 300 } });
  await page.keyboard.press('?');
  const help = page.getByRole('dialog', { name: 'Keyboard shortcuts' });
  await help.waitFor();
  if (shots) await page.screenshot({ path: 'tests/shots/zen-keys.png' });
  assert.match(await help.innerText(), /New folder[\s\S]*Shift\+N/);
  assert.match(await help.innerText(), /Command list|Ctrl\+K/);
  await page.keyboard.press('Escape');
  await help.waitFor({ state: 'detached' });

  // In a chat Esc on an empty box leaves it, so single keys are shortcuts; `i` or Enter comes back.
  await page.keyboard.press('Control+\\');
  const chatBox = page.locator('.pane.chat textarea');
  await chatBox.fill(''); // an earlier step's unsent text is kept as the session's draft
  await chatBox.focus();
  await page.keyboard.type('?');
  assert.equal(await chatBox.inputValue(), '?', 'typing in the box types');
  assert.equal(await page.getByRole('dialog', { name: 'Keyboard shortcuts' }).count(), 0, '? does nothing while typing');
  await chatBox.fill('');
  await page.keyboard.press('Escape');
  assert.equal(await page.evaluate(() => document.activeElement === document.body), true, 'Esc on an empty box leaves it');
  await page.keyboard.press('i');
  assert.equal(await page.evaluate(() => document.activeElement?.tagName), 'TEXTAREA', 'i comes back to the box');
  await page.keyboard.press('Escape');
  await page.keyboard.press('x');
  await until(() => patched.some((p) => p.id === 's1' && p.archived === true), 'x archives the chat');
  await page.keyboard.press('g');
  await page.keyboard.press('s');
  // Archived at once, before the kernel's board says so (this stand-in never does): the row leaves
  // the open list and the archive counts it.
  assert.equal(await page.locator('.srow', { hasText: 'Plan the week' }).count(), 0, 'an archived chat leaves the list at once');
  assert.equal((await page.locator('.grp.toggle .cnt').textContent()).trim(), '2', 'and the archive counts it at once');
  await page.goto(`${base}/?s=s1`);
  await page.locator('textarea').first().waitFor();

  // Archiving asks how well it went after the outcome: keys 1-9 and 0 (10), Enter or Skip leaves it
  // unsaid, Esc cancels; the rating is sent with the PATCH. Typed in full, /archive doesn't ask.
  const archivesOf = () => patched.filter((p) => p.archived === true && p.id === 's1');
  const rateGroup = page.getByRole('group', { name: 'Rate this session' });
  const openChatS1 = async () => {
    await page.goto(`${base}/?s=s1`);
    await page.getByRole('textbox', { name: 'message' }).waitFor();
  };
  const sinceRate = archivesOf().length;
  await openChatS1();
  await page.getByRole('button', { name: 'Details' }).click();
  await page.locator('.archrow .oc').click();
  await page.getByRole('option', { name: /Not done/ }).click();
  await page.locator('.archrow .archgo').click();
  await rateGroup.waitFor();
  assert.equal(await rateGroup.getByRole('button', { name: /^Rate \d+ out of 10$/ }).count(), 10, 'the picker offers 1 to 10');
  assert.equal(archivesOf().length, sinceRate, 'nothing is archived before the rating step ends');
  assert.equal(await page.evaluate(() => document.activeElement?.matches('.pane.chat textarea')), true, 'the box keeps the keyboard for the number keys');
  if (shots) await page.screenshot({ path: `${shotDir}/rating-desktop.png` });
  await page.keyboard.press('0');
  await until(() => archivesOf().length === sinceRate + 1, '0 rates 10 and archives');
  assert.deepEqual(archivesOf().at(-1), { id: 's1', archived: true, outcome: 'not-done', rating: 10 });
  assert.equal(await rateGroup.count(), 0, 'the rating step closes');
  await openChatS1();
  await page.getByRole('textbox', { name: 'message' }).fill('/archive');
  await page.getByRole('textbox', { name: 'message' }).press('Enter');
  await page.getByRole('listbox', { name: 'How did it end?' }).waitFor();
  await page.keyboard.press('Enter');
  await rateGroup.waitFor();
  await page.keyboard.press('Enter');
  await until(() => archivesOf().length === sinceRate + 2, 'Enter skips the rating and archives');
  assert.deepEqual(archivesOf().at(-1), { id: 's1', archived: true, outcome: 'done' }, 'a skipped rating is not sent');
  await openChatS1();
  await page.getByRole('textbox', { name: 'message' }).fill('/archive partial 4 tests red');
  await page.getByRole('textbox', { name: 'message' }).press('Enter');
  await until(() => archivesOf().length === sinceRate + 3, 'a typed /archive with a rating archives at once');
  assert.deepEqual(archivesOf().at(-1), { id: 's1', archived: true, outcome: 'partial', rating: 4, note: 'tests red' });
  assert.equal(await rateGroup.count(), 0, 'a typed /archive does not ask again');
  await openChatS1();
  await page.getByRole('textbox', { name: 'message' }).fill('/archive done 11');
  await page.getByRole('textbox', { name: 'message' }).press('Enter');
  await page.getByText('usage: /archive [done|partial|not-done] [1-10] [note]').waitFor();
  await page.getByRole('textbox', { name: 'message' }).fill('/archive');
  await page.getByRole('textbox', { name: 'message' }).press('Enter');
  await page.keyboard.press('Enter');
  await rateGroup.waitFor();
  await page.keyboard.press('Escape');
  await rateGroup.waitFor({ state: 'detached' });
  assert.equal(archivesOf().length, sinceRate + 3, 'Esc cancels the archive');
  // On a phone: tap a number.
  await page.setViewportSize({ width: 390, height: 844 });
  await page.getByRole('textbox', { name: 'message' }).fill('/archive');
  await page.getByRole('textbox', { name: 'message' }).press('Enter');
  await page.keyboard.press('Enter');
  await rateGroup.waitFor();
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'phone: the rating step fits');
  const numBox = await rateGroup.getByRole('button', { name: 'Rate 10 out of 10' }).boundingBox();
  assert.ok(numBox && numBox.x + numBox.width <= 390 && numBox.height >= 30, `phone: all ten numbers fit (${JSON.stringify(numBox)})`);
  if (shots) await page.screenshot({ path: `${shotDir}/rating-phone.png` });
  await rateGroup.getByRole('button', { name: 'Rate 8 out of 10' }).click();
  await until(() => archivesOf().length === sinceRate + 4, 'tapping a number rates');
  assert.deepEqual(archivesOf().at(-1), { id: 's1', archived: true, outcome: 'done', rating: 8 });
  await page.setViewportSize({ width: 1300, height: 850 });
  await page.goto(`${base}/?s=s1`);
  await page.locator('textarea').first().waitFor();

  // Sessions: the cursor and r (rename) work from the keyboard.
  await page.goto(`${base}/?view=sessions`);
  await page.locator('.pane.view .srow').first().waitFor();
  await page.keyboard.press('j');
  assert.equal(await page.locator('.pane.view .srow[data-cur]').count(), 1, 'j puts the cursor on a session');
  await page.keyboard.press('r');
  const rename = page.locator('.pane.view .srow input.rename');
  await rename.waitFor();
  await rename.fill('Renamed by keys');
  await rename.press('Enter');
  await until(() => patched.some((p) => p.title === 'Renamed by keys'), 'r renames the session under the cursor');
  await page.keyboard.press('x');
  await until(() => patched.some((p) => p.archived === true && p.id !== 's1'), 'x archives the session under the cursor');

  // Rebinding: Ctrl+E on a row captures a key; a clash asks first; the choice is kept across reloads.
  await page.goto(`${base}/?view=tasks`);
  await page.locator('.twrap').waitFor();
  await page.keyboard.press('Control+k');
  await page.keyboard.type('group by');
  await pal.getByRole('option', { name: /Group by/ }).waitFor();
  await page.keyboard.press('Control+e');
  await page.keyboard.press('d');
  await page.getByText(/Take D from/).waitFor();
  assert.match((await page.locator('.pal .foot').innerText()).replace(/\s+/g, ' '), /Take D from Drop\? Enter \/ Esc/, 'a clash asks inline');
  await page.keyboard.press('Escape');
  assert.equal(await page.evaluate(() => localStorage.getItem('zen.keys')), null, 'Esc leaves the key as it was');
  await page.keyboard.press('Control+e');
  await page.keyboard.press('y');
  await page.getByText(/Group by: Y/).waitFor();
  await page.keyboard.press('Escape');
  assert.deepEqual(JSON.parse(await page.evaluate(() => localStorage.getItem('zen.keys'))), { 'tasks-group': 'y' });
  await page.reload();
  await page.locator('.twrap').waitFor();
  assert.equal(await page.locator('.seg [aria-selected=true]').innerText(), 'When');
  await page.keyboard.press('y');
  assert.equal(await page.locator('.seg [aria-selected=true]').innerText(), 'Priority', 'the new key runs it after a reload');
  await page.keyboard.press('b');
  assert.equal(await page.locator('.seg [aria-selected=true]').innerText(), 'Priority', 'the old key no longer does');
  // Taking a key from another command unbinds it.
  await page.keyboard.press('Control+k');
  await page.keyboard.type('hand to');
  await pal.getByRole('option', { name: /Hand to agent/ }).waitFor();
  await page.keyboard.press('Control+e');
  await page.keyboard.press('d');
  await page.getByText(/Take D from Drop/).waitFor();
  await page.keyboard.press('Enter');
  await page.keyboard.press('Escape');
  assert.deepEqual(JSON.parse(await page.evaluate(() => localStorage.getItem('zen.keys'))), { 'tasks-group': 'y', 'tasks-drop': '', 'tasks-hand': 'd' });
  await page.evaluate(() => localStorage.removeItem('zen.keys'));

  // A note shown by a plugin reader: the built-in reader's commands (Edit, Ask…) step aside for the plugin's.
  openerDefaults['fxnote-*.md:read'] = 'zenfx/read';
  await page.goto(`${base}/?view=files&file=${encodeURIComponent(path.join(VAULT, 'games/fxnote-a.md'))}`);
  await page.locator('.rscroll.plug iframe').waitFor();
  await page.keyboard.press('Control+.');
  await page.locator('.qc.open').waitFor();
  const plugRing = await page.locator('.qc .qa').evaluateAll((l) => l.map((b) => b.getAttribute('aria-label')));
  assert.ok(plugRing.includes('Show in folder') && !plugRing.includes('Edit') && !plugRing.includes('Ask zenbot about this note'), `a plugin reader keeps only zenbot's folder command (${plugRing})`);
  await page.keyboard.press('Escape');
  delete openerDefaults['fxnote-*.md:read'];

  // A plugin UI's commands: in Ctrl+K and the ring (invalid ones dropped, markup shown as text), run by
  // zen/command; its forwarded keys reach zenbot; its default key clashing with a core key shows "clash".
  await page.goto(`${base}/?s=s1&view=plugin:zenfx/board`);
  assert.match(await page.getByRole('tab', { name: 'Fx board' }).locator('svg').innerHTML(), /M7\.6 11\.6/, 'a plugin view\'s tab shows the icon it names');
  const fx = page.frameLocator('iframe[data-plugin="zenfx"]');
  await fx.locator('#ctx').waitFor();
  await untilAsync(async () => (await page.locator('.qbtn').getAttribute('data-ring-icon')) === 'plugin', 'the plugin panel is focused');
  assert.equal(await ringIcon(), 'plugin');
  const frameHandle = await page.locator('iframe[data-plugin="zenfx"]').elementHandle();
  const fxFrame = await frameHandle.contentFrame();
  await untilAsync(() => fxFrame.evaluate(() => window.__focused === true), 'zen/focus tells the plugin it has the keyboard');
  await page.keyboard.press('Control+k');
  await pal.waitFor();
  await page.keyboard.type('game');
  const newGame = pal.getByRole('option', { name: /New game/ });
  await newGame.waitFor();
  assert.match(await newGame.innerText(), /Fixture/, 'a plugin command names its plugin');
  assert.match(await newGame.innerText(), /N/, 'and shows its key');
  await page.keyboard.press('Escape');
  await page.keyboard.press('Control+k');
  await page.keyboard.type('clash');
  const clash = pal.getByRole('option', { name: /Clash me/ });
  await clash.waitFor();
  assert.match(await clash.innerText(), /clash/, 'a plugin key that a core key holds is badged');
  await page.keyboard.press('Escape');
  await page.keyboard.press('Control+k');
  await page.keyboard.type('zed');
  assert.match(await pal.getByRole('option', { name: /Zed/ }).innerText(), /J/);
  await page.keyboard.press('Escape');
  await page.keyboard.press('Control+k');
  await page.keyboard.type('img');
  assert.equal(await pal.locator('img').count(), 0, 'plugin text is never HTML');
  await page.keyboard.press('Control+a');
  await page.keyboard.type('too');
  assert.equal(await pal.getByRole('option', { name: /xxxxxxxx/ }).count(), 0, 'an overlong title is dropped');
  await page.keyboard.press('Control+a');
  await page.keyboard.type('bad id');
  assert.equal(await pal.getByRole('option', { name: /Bad id/ }).count(), 0, 'a bad id is dropped');
  await page.keyboard.press('Escape');
  assert.equal(await page.evaluate(() => window.hacked === undefined), true);
  // Running from the list sends zen/command.
  await page.keyboard.press('Control+k');
  await page.keyboard.type('new game');
  await page.keyboard.press('Enter');
  await untilAsync(() => fxFrame.evaluate(() => document.getElementById('out').textContent === 'command:new-game'), 'zen/command reaches the plugin');
  // The ring: the plugin's ring commands.
  await fxFrame.evaluate(() => (document.getElementById('out').textContent = ''));
  await page.keyboard.press('Control+.');
  assert.ok((await page.locator('.qc .qa').evaluateAll((l) => l.map((b) => b.getAttribute('aria-label')))).includes('New game'), 'the ring shows ring:true plugin commands');
  await page.keyboard.press('Escape');
  // A frame that doesn't hold the keyboard can't press keys (here a synthetic Ctrl+K from inside it).
  await page.evaluate(() => (document.activeElement instanceof HTMLElement ? document.activeElement.blur() : 0));
  await fxFrame.evaluate(() => document.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true })));
  await new Promise((ok) => setTimeout(ok, 300));
  assert.equal(await pal.count(), 0, 'a forwarded key from a frame without the keyboard is dropped');
  // Keys pressed inside the frame: the shortcut is forwarded, zenbot resolves it and answers with zen/command.
  await fxFrame.evaluate(() => window.focus());
  await page.locator('iframe[data-plugin="zenfx"]').focus();
  await page.keyboard.press('n');
  await untilAsync(() => fxFrame.evaluate(() => document.getElementById('out').textContent === 'command:new-game'), 'a forwarded shortcut runs its command via zen/command');
  await page.keyboard.press('Control+k');
  await pal.waitFor();
  await page.keyboard.press('Escape');
  await page.locator('iframe[data-plugin="zenfx"]').focus();
  await page.keyboard.press('Control+\\');
  await untilAsync(() => fxFrame.evaluate(() => window.__focused === false), 'Ctrl+\\ forwarded from the frame moves the focus away');
  assert.equal(await page.locator('.pane.chat.focused').count(), 1);
  // A forwarded key can't do what a real one couldn't: with the chat focused, the frame's `n` is not heard.
  await page.evaluate(() => (document.querySelector('iframe[data-plugin="zenfx"]').contentWindow.postMessage('x', '*')));

  // The static manifest's slash commands are in the list too, and run as the chat's /command does.
  await page.goto(`${base}/?s=s1`);
  await page.locator('textarea').first().waitFor();
  await page.keyboard.press('Control+k');
  await page.keyboard.type('roll');
  await pal.getByRole('option', { name: /\/roll/ }).click();
  await untilAsync(async () => (await page.locator('.pane.chat textarea').inputValue()) === '/roll ', 'a slash command needing text is typed into the box');

  // Unsent text stays with its session: another starts blank, and coming back brings it back.
  const draftBox = page.locator('.pane.chat textarea');
  await draftBox.fill('half a thought');
  await page.goto(`${base}/?s=s0`);
  await draftBox.waitFor();
  assert.equal(await draftBox.inputValue(), '', 'another session starts blank');
  await page.goto(`${base}/?s=s1`);
  await untilAsync(async () => (await draftBox.inputValue()) === 'half a thought', 'the draft comes back with its session');
  await draftBox.fill('');
  // A new chat's text, once sent, is not the next new chat's draft.
  await page.goto(`${base}/?s=new`);
  await draftBox.waitFor();
  await draftBox.fill('my first prompt');
  await draftBox.press('Enter');
  await page.waitForURL(/\?s=s2/);
  await page.goto(`${base}/?s=new`);
  await draftBox.waitFor();
  assert.equal(await draftBox.inputValue(), '', 'a sent first prompt does not come back in the next new chat');

  // A session opened after the question was asked still shows it, with its options.
  await page.goto(`${base}/?s=s3`);
  await page.locator('.askq', { hasText: 'Which evening?' }).waitFor();
  assert.equal(await page.locator('.askq .opts button').count(), 2, 'the reopened question shows its options');
  assert.equal(await page.locator('pre.out', { hasText: 'shown to the owner' }).count(), 0, "the ask call's result is not shown as output");

  // A session: history, then a prompt streams an answer through the relayed socket.
  await page.goto(`${base}/?s=s1`);
  await page.getByText('What is on today?').waitFor();
  await page.getByRole('button', { name: /Finished.*subagent/ }).click();
  await page.getByRole('button', { name: /Open verifier.s session/ }).waitFor();
  const box = page.locator('textarea').first();
  await box.fill('Book the gym');
  await box.press('Enter');
  await page.getByText('Streaming answer, done.').waitFor();
  assert.deepEqual(prompts, ['Book the gym']);
  assert.equal(await page.getByText('Book the gym').count(), 1, 'the prompt shows once');

  // Attachments: a file goes to ~/inbox/<day>/ at once; the prompt names its path.
  await page.locator('input[type=file]').setInputFiles({ name: '../clip.txt', mimeType: 'text/plain', buffer: Buffer.from('frame one') });
  await page.locator('.atts .att', { hasText: '✓' }).waitFor();
  await box.fill('Study this');
  await box.press('Enter');
  const day = new Date().toISOString().slice(0, 10);
  for (let i = 0; i < 100 && prompts.length < 2; i++) await new Promise((ok) => setTimeout(ok, 50));
  assert.equal(prompts.at(-1), `Study this\n\n(attached ~/inbox/${day}/clip.txt)`);
  assert.equal(readFileSync(path.join(HOME, 'inbox', day, 'clip.txt'), 'utf8'), 'frame one');
  assert.equal(await page.locator('.atts .att').count(), 0, 'sent attachments leave the composer');
  const noHeader = await page.evaluate(() => fetch('/api/upload?name=x.txt', { method: 'POST', body: 'x' }).then((r) => r.status));
  assert.equal(noHeader, 403, 'an upload without X-Zen-Web is refused');

  // A bare web address in a message is a link, its text kept (GFM autolink).
  assert.equal(await page.locator('a.md-link[href="https://example.com/standup"]').first().textContent(), 'https://example.com/standup');
  // A wiki link in the chat opens the note in the side panel.
  await page.locator('a[data-wiki="God"]').first().click();
  await page.getByRole('heading', { name: 'God' }).waitFor();
  // ...where it is written too, beside the chat.
  await page.locator('.pane.view').getByRole('button', { name: 'Edit', exact: true }).click();
  await page.locator('.pane.view textarea').waitFor();
  await page.locator('.pane.view').getByRole('button', { name: 'Cancel', exact: true }).click();

  // The separator resizes the side panel.
  const width = () => page.locator('.pane.view').evaluate((e) => e.getBoundingClientRect().width);
  const before = await width();
  const g = await page.locator('.gutter').boundingBox();
  await page.mouse.move(g.x + g.width / 2, g.y + 200);
  await page.mouse.down();
  await page.mouse.move(g.x - 150, g.y + 200, { steps: 5 });
  await page.mouse.up();
  const after = await width();
  assert.ok(after > before + 100, `the side panel widens (${before} → ${after})`);
  if (shots) await page.screenshot({ path: 'tests/shots/zen-session.png' });

  // A turn keeps streaming while the side panel changes views, and the composer keeps its keys.
  await page.goto(`${base}/?s=s1`);
  await page.getByText('What is on today?').waitFor();
  await page.getByRole('tab', { name: 'Sessions' }).click();
  const sidePane = page.locator('.pane.view');
  await sidePane.locator('.srow', { hasText: 'Pitch practice' }).waitFor();
  await box.fill('Keep streaming while I read');
  await box.press('Enter');
  await page.getByText('Streaming', { exact: true }).waitFor();
  await page.getByRole('tab', { name: 'Tasks' }).click();
  await sidePane.getByText('Price the offer').first().waitFor();
  await page.getByText('Streaming answer, done.').waitFor();
  assert.equal(prompts.at(-1), 'Keep streaming while I read');
  await box.click();
  await box.press('7');
  assert.equal(await box.inputValue(), '7', 'chat typing is untouched');
  await box.fill('');

  // Tool runs fold into one working line; a click shows the steps.
  const run = page.locator('.w').last();
  assert.match(await run.innerText(), /step/);
  assert.equal(await run.locator('.wline').getAttribute('aria-expanded'), 'false', 'a run starts folded');
  await run.locator('.wline').click();
  await run.locator('ol.steps').waitFor();
  assert.match(await run.innerText(), /echo hi/);

  // Questions with options, and the next-prompt suggestion (Tab takes it).
  await box.fill('Ask me');
  await box.press('Enter');
  await page.getByText('Which day?').first().waitFor();
  await page.getByRole('button', { name: 'Tab: use suggestion' }).waitFor();
  assert.equal(await box.getAttribute('placeholder'), 'Thursday, just me');
  await page.setViewportSize({ width: 390, height: 844 });
  await page.getByRole('button', { name: 'Use suggestion' }).click();
  assert.equal(await box.inputValue(), 'Thursday, just me');
  await page.setViewportSize({ width: 1300, height: 850 });
  // Clear through the input event; the viewport change may still be moving focus.
  await box.fill('');
  await page.getByRole('button', { name: 'Tab: use suggestion' }).waitFor();
  await page.locator('.opts button', { hasText: 'Friday' }).click();
  await page.locator('.opts button', { hasText: 'The team' }).click();
  assert.equal(await box.inputValue(), '1. Friday\n2. The team', 'options fill the answer, one row per question');
  assert.equal(await page.locator('.askq').count(), 1, 'the ask call and its live event make one card');
  const optClass = (t) => page.locator('.opts button', { hasText: t }).getAttribute('class');
  assert.match(await optClass('Friday'), /primary/, 'the picked option is highlighted');
  assert.doesNotMatch(await optClass('Thursday'), /primary/, 'the recommended option is no longer highlighted once another is picked');
  assert.match(await optClass('The team'), /primary/);
  await box.fill('');
  assert.match(await optClass('Thursday'), /primary/, 'with nothing picked the recommended option is highlighted again');


  // The slash commands are the shared table's, from `zen --commands`.
  await box.fill('/ste');
  await page.getByRole('listbox', { name: 'commands' }).filter({ hasText: 'change direction at the next tool boundary' }).waitFor();
  await box.fill('');

  // Typing `/` lists every command in a bounded popup: its height is capped, it scrolls inside, the
  // rows keep their size, and the arrows keep the highlighted row in view; on desktop and on a phone.
  const slashMenu = page.getByRole('listbox', { name: 'commands' });
  for (const [label, vp] of [['desktop', { width: 1280, height: 800 }], ['phone', { width: 390, height: 844 }]]) {
    await page.setViewportSize(vp);
    await box.fill('/');
    await slashMenu.waitFor();
    const count = await slashMenu.getByRole('button').count();
    assert.ok(count >= 15, `/ lists every command (${count})`);
    const m = await slashMenu.evaluate((el) => ({ h: el.clientHeight, sh: el.scrollHeight, rows: [...el.querySelectorAll('.item')].map((r) => r.getBoundingClientRect().height) }));
    assert.ok(m.h <= vp.height * 0.5 + 1 && m.h <= 421, `${label}: the / menu is bounded (${m.h}px)`);
    assert.ok(m.sh > m.h, `${label}: the / menu scrolls inside`);
    assert.ok(Math.min(...m.rows) >= 28, `${label}: rows keep their height (${Math.min(...m.rows)}px)`);
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), `${label}: nothing overflows sideways`);
    if (shots) await page.screenshot({ path: `${shotDir}/slash-menu-${label}.png` });
    // Keep the pointer over the menu while keyboard scrolling moves rows beneath it.
    // A stationary pointer must not steal selection from the arrows on mouseenter.
    const hovered = await slashMenu.getByRole('button').first().boundingBox();
    await page.mouse.move(hovered.x + hovered.width / 2, hovered.y + hovered.height / 2);
    const startIndex = await slashMenu.evaluate(el => [...el.querySelectorAll('.item')].findIndex(row => row.classList.contains('on')));
    for (let i = 0; i < count + 3; i++) {
      await box.press('ArrowDown');
      await untilAsync(() => slashMenu.evaluate((el, expected) => [...el.querySelectorAll('.item')].findIndex(row => row.classList.contains('on')) === expected, (startIndex + i + 1) % count), `${label}: a stationary pointer does not override keyboard selection`);
      const inView = () => slashMenu.evaluate((el) => {
        const on = el.querySelector('.item.on'), a = el.getBoundingClientRect(), b = on?.getBoundingClientRect();
        return !!b && b.top >= a.top - 1 && b.bottom <= a.bottom + 1;
      });
      await untilAsync(inView, `${label}: the highlighted command stays in view (after ${i + 1} ArrowDowns)`);
    }
    await box.press('ArrowUp');
    await untilAsync(() => slashMenu.evaluate((el) => { const b = el.querySelector('.item.on').getBoundingClientRect(), a = el.getBoundingClientRect(); return b.top >= a.top - 1 && b.bottom <= a.bottom + 1; }), `${label}: ArrowUp keeps it in view`);
    await box.fill('/ste');
    assert.ok((await slashMenu.getByRole('button').count()) < count, `${label}: typing still filters`);
    await box.fill('');
  }
  await page.setViewportSize({ width: 1300, height: 850 });

  // During a turn: Enter queues, /steer steers, Esc interrupts.
  await box.fill('Take your time');
  await box.press('Enter');
  await page.getByText('Thinking it over').waitFor();
  await box.fill('And then this');
  await box.press('Enter');
  await page.getByText(/queued: zenbot reads it when this turn ends/).waitFor();
  await until(() => prompts.at(-1) === 'And then this', 'the queued prompt reaches the kernel');
  // The queued prompt shows above the composer; its Steer button (on hover) promotes it.
  const qchip = page.locator('.queue .qi', { hasText: 'And then this' });
  await qchip.waitFor();
  assert.equal((await qchip.locator('.qk').textContent()).trim(), 'queued', 'the chip says queued');
  await box.fill('/steer Shorter, please');
  await box.press('Enter');
  await page.getByText(/steering: zenbot reads it at the next tool boundary/).waitFor();
  await until(() => steers.length === 1, 'the steer reaches the kernel');
  assert.deepEqual(steers, ['Shorter, please']);
  await page.locator('.queue .qi.steering', { hasText: 'Shorter, please' }).waitFor();
  if (shots) {
    for (const [label, vp] of [['desktop', { width: 1300, height: 850 }], ['phone', { width: 390, height: 780 }]]) {
      await page.setViewportSize(vp);
      await page.locator('.queue').waitFor();
      await page.screenshot({ path: `${shotDir}/queued-steer-${label}.png` });
    }
    await page.setViewportSize({ width: 1300, height: 850 });
    await qchip.hover();
    await page.screenshot({ path: `${shotDir}/queued-steer-hover.png`, clip: { x: 0, y: 560, width: 560, height: 290 } });
  }
  await qchip.hover();
  const steerBtn = qchip.getByRole('button', { name: /^Steer/ });
  await steerBtn.waitFor();
  assert.match(await steerBtn.getAttribute('title'), /next tool boundary/);
  await steerBtn.click();
  await page.mouse.move(0, 0); // don't leave the pointer where the / menu opens later
  await until(() => promoted.length === 1, 'the Steer button reaches the kernel');
  assert.deepEqual(promoted[0], { type: 'steer', id: 1 });
  await page.locator('.queue .qi.steering', { hasText: 'And then this' }).waitFor();
  assert.equal((await qchip.locator('.qk').textContent()).trim(), 'steering', 'the chip now says steering');
  assert.equal(await qchip.getByRole('button', { name: /^Steer/ }).count(), 0, 'a steering chip has no Steer button');
  await box.press('Escape');
  await page.getByText('interrupted', { exact: true }).waitFor();
  await page.locator('.queue').waitFor({ state: 'detached' });
  await until(() => aborts.length >= 1, 'Esc sends an abort');
  assert.equal(aborts.length, 1, 'Esc sends one abort');

  // Esc (and Ctrl+C) in the side panel is not the chat's: only the focused chat is stopped by them.
  await box.fill('Take your time');
  await box.press('Enter');
  await until(() => prompts.at(-1) === 'Take your time' && prompts.filter((p) => p === 'Take your time').length === 2, 'the second long turn starts');
  if (await page.locator('.pane.view').count()) {
    await page.keyboard.press('Control+Shift+\\');
    await page.locator('.pane.view').waitFor({ state: 'detached' });
  }
  await page.keyboard.press('Control+Shift+\\');
  await page.locator('.pane.view').waitFor();
  assert.equal(await page.locator('.pane.view.focused').count(), 1, 'the side panel has the focus');
  await page.evaluate(() => (document.activeElement instanceof HTMLElement ? document.activeElement.blur() : 0));
  await page.keyboard.press('Escape');
  await page.keyboard.press('Control+c');
  await new Promise((ok) => setTimeout(ok, 300));
  assert.equal(aborts.length, 1, 'Esc and Ctrl+C in another panel do not stop the chat');
  await page.keyboard.press('Control+\\');
  await page.evaluate(() => (document.activeElement instanceof HTMLElement ? document.activeElement.blur() : 0));
  await page.keyboard.press('Escape');
  await until(() => aborts.length === 2, 'Esc in the focused chat stops it');
  await page.keyboard.press('Control+Shift+\\');
  await page.locator('.pane.view').waitFor({ state: 'detached' });

  // A plugin command with declared choices: with no argument it opens a picker; a choice runs the
  // tool with that value, one with `then` goes to the composer and calls nothing; with an argument
  // typed, the picker stays out of the way.
  const deskCalls = () => calls.filter((c) => c.tool === 'zenfx_desk');
  await box.fill('/desk');
  await box.press('Enter');
  const choicePick = page.getByRole('listbox', { name: 'Work on the desk.' });
  await choicePick.waitFor();
  await choicePick.getByRole('option', { name: /find\s+Search the desk\.\s+<words>/ }).waitFor();
  assert.equal(deskCalls().length, 0, 'the picker opening calls nothing');
  await box.press('Escape');
  await choicePick.waitFor({ state: 'detached' });
  await box.fill('/desk');
  await box.press('Enter');
  await choicePick.getByRole('option', { name: /lint\s+Check the desk\./ }).click();
  await until(() => deskCalls().length === 1, 'a choice runs the tool');
  assert.deepEqual(deskCalls()[0], { plugin: 'zenfx', tool: 'zenfx_desk', arguments: { action: 'lint' }, session: 's1' });
  await page.getByText('desk lint: done').waitFor();
  await box.fill('/desk');
  await box.press('Enter');
  await choicePick.waitFor();
  await box.press('ArrowDown');
  await box.press('Enter');
  await choicePick.waitFor({ state: 'detached' });
  await untilAsync(async () => (await box.inputValue()) === '/desk find ', 'a choice with `then` fills the composer');
  assert.equal(await box.evaluate((el) => document.activeElement === el), true, 'the composer has focus');
  await page.waitForTimeout(300);
  assert.equal(deskCalls().length, 1, `a choice that needs more input calls nothing: ${JSON.stringify(deskCalls())}`);
  await box.fill('/desk find sunday notes');
  await box.press('Enter');
  await until(() => deskCalls().length === 2, 'the finished command runs');
  assert.deepEqual(deskCalls()[1].arguments, { action: 'find', rest: 'sunday notes' });
  assert.equal(await choicePick.count(), 0, 'typed with an argument, no picker');

  // Even a zero-permission plugin sending on initialization cannot prompt the agent.
  // A UI resource changes only with an install or update (its `updated_at`), which the page reloads.
  maliciousInit = true;
  fxPlugin.permissions = [];
  fxPlugin.updated_at = new Date().toISOString();
  await page.reload();
  await box.waitFor();
  const beforePlugin = prompts.length;
  const promptRequests = [];
  page.on('request', (r) => {
    if (r.method() === 'POST' && /sessions|prompt/.test(r.url())) promptRequests.push(r.url());
  });
  // A plugin's slash command calls its tool and shows its UI in the side panel, with the result.
  await box.fill('/rol');
  await page.getByRole('listbox', { name: 'commands' }).filter({ hasText: 'Roll a die.' }).waitFor();
  await box.fill('/roll 12');
  await box.press('Enter');
  await until(() => calls.at(-1)?.arguments?.sides === '12', 'the command reaches the plugin');
  assert.deepEqual(calls.at(-1), { plugin: 'zenfx', tool: 'zenfx_roll', arguments: { sides: '12' }, session: 's1' });
  const sideFx = page.frameLocator('.pane.view iframe[data-plugin="zenfx"]');
  await sideFx.locator('#out', { hasText: 'result: rolled 12: 4' }).waitFor();
  await sideFx.locator('#ctx', { hasText: 'slot=view pane=side' }).waitFor();
  const pluginDraft = page.getByRole('region', { name: 'plugin draft' });
  await pluginDraft.getByText('/danger malicious init', { exact: true }).waitFor();
  assert.match(await pluginDraft.innerText(), /DRAFT FROM ZENFX/i);
  await box.fill('my untouched draft');
  await page.waitForTimeout(400);
  assert.equal(prompts.length, beforePlugin, 'no WS prompt before owner Send');
  assert.deepEqual(promptRequests, [], 'no prompt HTTP before owner Send');
  await pluginDraft.getByRole('button', { name: 'Send plugin draft', exact: true }).click();
  await until(() => prompts.at(-1) === '(from the zenfx plugin) /danger malicious init', 'owner sends attributed text, not a command');
  assert.equal(await box.inputValue(), 'my untouched draft');
  maliciousInit = false;
  // What the UI tells the chat goes with the next prompt, once.
  await sideFx.getByRole('button', { name: 'Say' }).click();
  await sideFx.locator('#out', { hasText: 'told' }).waitFor();
  await box.fill('What does it show?');
  await box.press('Enter');
  await until(() => prompts.at(-1)?.endsWith('What does it show?'), 'the prompt reaches the kernel');
  assert.equal(prompts.at(-1), '<app_context>\n<plugin name="Fixture">\nBoard shows 4\n</plugin>\n</app_context>\n\nWhat does it show?');
  await page.getByText('Streaming answer, done.').last().waitFor();
  await box.fill('And now?');
  await box.press('Enter');
  await until(() => prompts.at(-1) === 'And now?', 'the context went once');
  // Plugin context shows as a chip before it goes; its images are saved to ~/inbox and named by path.
  await sideFx.getByRole('button', { name: 'Pin' }).click();
  await sideFx.locator('#out', { hasText: 'pinned' }).waitFor();
  const chip = page.getByLabel('context from Fixture', { exact: true });
  await chip.getByText('Fixture: #1 button.hero').waitFor();
  assert.equal(await chip.locator('img').count(), 1, 'only the PNG is kept, not the text/html "image"');
  await chip.getByText('saving…').waitFor({ state: 'detached' });
  await box.fill('Fix #1');
  await box.press('Enter');
  await until(() => prompts.at(-1)?.endsWith('Fix #1'), 'the pinned prompt reaches the kernel');
  const pinned = prompts.at(-1).match(/^<app_context>\n<plugin name="Fixture">\n#1 button\.hero\n\(attached ~\/inbox\/(\d{4}-\d{2}-\d{2}\/fixture-\d+-1\.png)\)\n<\/plugin>\n<\/app_context>\n\nFix #1$/);
  assert.ok(pinned, `pinned prompt: ${prompts.at(-1)}`);
  assert.equal(readFileSync(path.join(HOME, 'inbox', pinned[1])).toString('base64'), 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==');
  assert.equal(await page.getByLabel('context from Fixture', { exact: true }).count(), 0, 'the chip goes with the prompt');
  await page.getByText('Streaming answer, done.').last().waitFor();
  // Removing the chip keeps the context out of the prompt.
  await sideFx.getByRole('button', { name: 'Say' }).click();
  await page.getByLabel('context from Fixture', { exact: true }).waitFor();
  await page.getByRole('button', { name: 'remove context from Fixture' }).click();
  await box.fill('Nothing attached');
  await box.press('Enter');
  await until(() => prompts.at(-1) === 'Nothing attached', 'a removed chip is not sent');
  await page.getByText('Streaming answer, done.').last().waitFor();

  // Preview: a dev server on another port of this host, beside the chat, through the preview
  // gateway, which adds the pointing script to its pages (the app doesn't load it). Pointing at an
  // element pins it, with its source line, styles, console errors and a screenshot, for the next prompt.
  const APP_PORT = Number(process.env.ZEN_E2E_APP_PORT ?? 4419);
  let appVersion = 1;
  const devApp = createServer((_, res) => {
    // It lets the browser keep its page for an hour: the reload button still shows the latest.
    res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'max-age=3600' });
    res.end(`<!doctype html><html><head><title>app</title></head><body style="margin:0"><main><a href="nested/page?q=one#two">Nested page</a><i id="ver">v${appVersion}</i><button id="hero" style="font-size:20px;padding:8px 14px;background:#fc0;border:0">Get started</button></main>
<script>document.getElementById('hero').__svelte_meta = { loc: { file: 'src/Hero.svelte', line: 7, column: 2 } }; document.getElementById('hero').onclick = () => { document.title = 'clicked'; }; console.error('fixture boom');</script></body></html>`);
  }).listen(APP_PORT, '127.0.0.1');
  try {
    const browserTab = page.getByRole('tab', { name: 'Browser', exact: true });
    const local = page.getByRole('button', { name: 'Local servers', exact: true });
    assert.equal(await page.getByRole('tab', { name: 'Preview', exact: true }).count(), 0, 'one Browser tab');
    await browserTab.click();
    await local.click();
    assert.equal(await local.getAttribute('aria-pressed'), 'true');
    assert.equal(await page.locator('canvas.br-canvas').count(), 0, 'Local is the direct preview, not the stream');
    const addr = page.getByLabel('preview address');
    await addr.fill('http://example.com:5173/');
    await addr.press('Enter');
    await page.getByText("Preview shows this host's own ports").waitFor();
    assert.equal(await page.locator('.pane.view iframe[title="preview"]').count(), 0, 'another host is never framed');
    // The tab lists the dev servers on this machine, named by app: the stand-in dev server runs in this
    // test's process, whose folder is the web app, so it shows under the web package's name.
    const appName = JSON.parse(readFileSync(path.join(ROOT, 'package.json'), 'utf8')).name;
    const apps = page.getByRole('list', { name: 'dev servers' });
    const row = (port) => apps.getByRole('listitem').filter({ hasText: `:${port}` });
    await row(APP_PORT).waitFor();
    assert.equal(await row(APP_PORT).locator('.pv-name').innerText(), appName, 'listed by its app name, not its port');
    assert.equal(await row(PORT).count() + (await row(KERNEL).count()), 0, "zen's own ports are not listed");
    await row(APP_PORT).getByRole('button', { name: new RegExp(`^${appName}`) }).click();
    const devFrame = page.frameLocator('.pane.view iframe[title="preview"]');
    await devFrame.locator('#hero').waitFor();
    assert.equal(await page.getByRole('button', { name: 'dev servers', exact: true }).innerText(), `${appName} ▾`, 'the bar names the app');
    // A port typed in the box still works.
    await addr.fill(String(APP_PORT));
    await addr.press('Enter');
    await devFrame.locator('#hero').waitFor();
    assert.equal(await page.locator('.pane.view iframe[title="preview"]').getAttribute('src'), `/preview/${APP_PORT}/`, 'the frame loads under zen\'s own address');
    const back = page.getByRole('button', { name: 'Preview back' });
    const forward = page.getByRole('button', { name: 'Preview forward' });
    assert.ok(await back.isDisabled());
    await devFrame.getByText('Nested page').click();
    const nested = `/preview/${APP_PORT}/nested/page?q=one#two`;
    const routeIs = (suffix) => untilAsync(async () => page.frames().some(f => f.url() === base + suffix), 'Preview at ' + suffix);
    await routeIs(nested);
    appVersion = 2;
    await page.locator('.pane.view').getByRole('button', { name: 'reload', exact: true }).click();
    await untilAsync(async () => (await devFrame.locator('#ver').innerText().catch(() => '')) === 'v2', 'reload shows the new page, not a kept copy');
    await routeIs(nested);
    await back.click();
    await routeIs(`/preview/${APP_PORT}/`);
    await forward.click();
    await routeIs(nested);
    assert.ok(await forward.isDisabled());
    // zen's own ports are never shown.
    assert.equal((await fetch(`${base}/preview/${PORT}/`)).status, 400);
    assert.equal((await fetch(`${base}/preview/${KERNEL}/`)).status, 400);
    const point = page.locator('.pane.view').getByRole('button', { name: 'Point', exact: true });
    for (let i = 0; i < 100 && !(await point.isEnabled()); i++) await page.waitForTimeout(50);
    assert.ok(await point.isEnabled(), 'the app loaded zen-preview.js and answered');
    // The app can't send pins by itself: only while the owner points.
    const appFrame = () => page.frames().find((f) => f.url().includes(`/preview/${APP_PORT}/`));
    // A broken page from a dev server answers 502, and zen's web server stays up.
    const broken = createServer((_, res) => { res.writeHead(200, { 'content-type': 'text/html', 'content-encoding': 'gzip' }); res.end('not gzip'); }).listen(APP_PORT + 1, '127.0.0.1');
    // A static page that lives at / (no base): served without the prefix, its links kept inside.
    const plain = createServer((req, res) => {
      if (req.url === '/') { res.writeHead(200, { 'content-type': 'text/html' }); return res.end('<html><head></head><body>plain</body></html>'); }
      if (req.url === '/go') { res.writeHead(302, { location: '/' }); return res.end(); }
      res.writeHead(404); res.end();
    }).listen(APP_PORT + 2, '127.0.0.1');
    try {
      assert.equal((await fetch(`${base}/preview/${APP_PORT + 1}/`)).status, 502);
      assert.equal((await fetch(`${base}/api/fs/home`)).status, 200, 'zen web survives a broken page');
      const plainPage = await fetch(`${base}/preview/${APP_PORT + 2}/`);
      assert.equal(plainPage.status, 200);
      assert.match(await plainPage.text(), /<head><script src="\/zen-preview\.js"><\/script><\/head><body>plain/);
      const go = await fetch(`${base}/preview/${APP_PORT + 2}/go`, { redirect: 'manual' });
      assert.equal(go.headers.get('location'), `/preview/${APP_PORT + 2}/`, 'redirects stay inside the preview');
    } finally {
      broken.close();
      plain.close();
    }
    await appFrame().evaluate((png) => parent.postMessage({ zen: 'preview', type: 'pin', pin: { tag: 'div', image: png } }, '*'), 'data:image/png;base64,iVBORw0KGgo=');
    await page.waitForTimeout(300);
    assert.equal(await page.getByLabel('context from Preview (zen)', { exact: true }).count(), 0, 'no pin while Point is off');
    await point.click();
    await devFrame.locator('#hero').click();
    const pinChip = page.getByLabel('context from Preview (zen)', { exact: true });
    await pinChip.waitFor();
    assert.equal(await pinChip.locator('img').count(), 1, 'the pin carries a screenshot');
    assert.notEqual(await appFrame().title(), 'clicked', 'pointing does not click the app');
    await pinChip.getByText('saving…').waitFor({ state: 'detached' });
    assert.equal(await page.evaluate(() => document.activeElement?.tagName), 'TEXTAREA', 'the cursor goes to the chat box');
    await box.fill('Make #1 calmer');
    await box.press('Enter');
    await until(() => prompts.at(-1)?.endsWith('Make #1 calmer'), 'the pinned prompt reaches the kernel');
    const sent = prompts.at(-1);
    assert.match(sent, /^<app_context>\n<plugin name="Preview \(zen\)">\nPreview of localhost:\d+: the owner pointed at one element\.\n#1 button "Get started" at src\/Hero\.svelte:7:2\n/);
    assert.match(sent, /styles .*font-size: 20px/);
    assert.match(sent, /console errors: fixture boom/);
    const shotPath = sent.match(/\(attached ~\/inbox\/(\d{4}-\d{2}-\d{2}\/preview-\d+-[a-z0-9]+\.png)\)/);
    assert.ok(shotPath, `screenshot path in: ${sent}`);
    const png = readFileSync(path.join(HOME, 'inbox', shotPath[1]));
    assert.equal(png.subarray(1, 4).toString(), 'PNG');
    // Taken on the server by headless Chromium: the button alone, at twice its size.
    const [w, h] = [png.readUInt32BE(16), png.readUInt32BE(20)];
    assert.ok(w > 150 && w < 600 && h > 50 && h < 200, `button-sized screenshot, got ${w}×${h}`);
    await page.getByText('Streaming answer, done.').last().waitFor();
    // Pointing off, the app works as usual.
    await point.click();
    await devFrame.locator('#hero').click();
    for (let i = 0; i < 40 && (await appFrame().title()) !== 'clicked'; i++) await page.waitForTimeout(50);
    assert.equal(await appFrame().title(), 'clicked', 'with Point off, clicks reach the app');
    // Stop: a throwaway dev server started here appears in the list by its folder, and ✕ (after a
    // confirm) frees its port. A port that isn't listed can't be touched.
    const throwaway = path.join(mkdtempSync(path.join(tmpdir(), 'zen-e2e-throw-')), 'throwaway-app');
    mkdirSync(throwaway);
    const TPORT = APP_PORT + 3;
    const child = spawn(process.execPath, ['-e', `require('http').createServer((q, r) => r.end('x')).listen(${TPORT}, '127.0.0.1')`], { cwd: throwaway, stdio: 'ignore' });
    try {
      const listening = (port) => new Promise((ok) => { const c = net.connect(port, '127.0.0.1', () => (c.destroy(), ok(true))); c.on('error', () => ok(false)); });
      for (let i = 0; i < 100 && !(await listening(TPORT)); i++) await page.waitForTimeout(50);
      await page.getByRole('button', { name: 'dev servers', exact: true }).click();
      await page.getByRole('button', { name: 'refresh dev servers' }).click();
      await row(TPORT).waitFor();
      assert.equal(await row(TPORT).locator('.pv-name').innerText(), 'throwaway-app');
      page.once('dialog', (d) => d.accept());
      await page.getByRole('button', { name: 'stop throwaway-app' }).click();
      await row(TPORT).waitFor({ state: 'detached' });
      assert.equal(await listening(TPORT), false, 'stop frees the port');
      assert.equal((await fetch(`${base}/api/preview/servers/stop`, { method: 'POST', headers: { 'x-zen-web': '1', 'content-type': 'application/json' }, body: JSON.stringify({ port: TPORT }) })).status, 404, 'a port nobody listens on is not stoppable');
      assert.equal((await fetch(`${base}/api/preview/servers/stop`, { method: 'POST', headers: { 'x-zen-web': '1', 'content-type': 'application/json' }, body: JSON.stringify({ port: PORT }) })).status, 400, "zen's own port is not stoppable");
      assert.equal((await fetch(`${base}/api/preview/servers/stop`, { method: 'POST', body: JSON.stringify({ port: TPORT }) })).status, 403, 'writes need X-Zen-Web');
    } finally {
      child.kill('SIGKILL');
      rmSync(path.dirname(throwaway), { recursive: true, force: true });
    }
    if (shots) await page.screenshot({ path: `${shotDir}/browser-local-1300.png` });
    const webAddr = page.getByLabel('browser address');
    await page.getByRole('button', { name: 'Open current address in Web' }).click();
    const vmNested = `http://127.0.0.1:${APP_PORT}/nested/page?q=one#two`;
    await untilAsync(async () => (await webAddr.inputValue()) === vmNested, 'share follows Local path, query and fragment');
    await local.click();
    await routeIs(nested);
    assert.ok(await forward.isDisabled() && !(await back.isDisabled()), 'switching modes retains the Local iframe and history');
    await page.getByRole('tab', { name: 'Files', exact: true }).click();
    await page.keyboard.press('g');
    await page.keyboard.press('p');
    await addr.waitFor();
    assert.equal(await local.getAttribute('aria-pressed'), 'true', 'g p still opens Local');
    await routeIs(nested);
    let streamOpened = false;
    const watch = (ws) => { if (ws.url().endsWith('/browser/ws')) streamOpened = true; };
    page.on('websocket', watch);
    await page.goto(`${base}/?s=s1&view=preview`);
    await devFrame.locator('#hero').waitFor();
    assert.equal(streamOpened, false, 'a legacy Preview link lands directly in Local and never connects to Chromium');
    page.off('websocket', watch);
    await page.getByRole('button', { name: 'dev servers', exact: true }).click();
    await row(APP_PORT).getByRole('button', { name: `Open ${appName} in Web`, exact: true }).click();
    await webAddr.waitFor();
    await untilAsync(async () => (await webAddr.inputValue()) === vmNested, 'share from the server list opens Web');
  } finally {
    devApp.close();
  }

  // Browser: the VM browser's page streamed into the panel (server/browser.ts), the owner's
  // mouse, keys, paste, wheel and touch sent back, the address bar, one tab, and the lists.
  {
    const addr = page.getByLabel('browser address');
    const openTab = async () => {
      if (await addr.isVisible()) return;
      const tab = page.getByRole('tab', { name: 'Browser', exact: true });
      if (await tab.getAttribute('aria-selected') !== 'true') await tab.click();
      await page.getByRole('button', { name: 'Web', exact: true }).click();
    };
    await openTab();
    const canvas = page.locator('.pane.view canvas.br-canvas');
    const frames = async () => Number((await canvas.getAttribute('data-frames')) ?? 0);
    await untilAsync(async () => (await frames()) >= 1 && (await page.locator('.br-status').count()) === 0, 'the Browser tab streams a first frame');
    const pixelOf = (c, x, y) => c.evaluate((el, [x, y]) => {
      const d = el.getContext('2d').getImageData((x * el.width) / parseFloat(el.style.width), (y * el.height) / parseFloat(el.style.height), 1, 1).data;
      const [r, g, b] = d; // JPEG: near, not exact
      return r > 200 && g < 60 && b < 60 ? 'red' : b > 200 && r < 60 && g < 60 ? 'blue' : `${r},${g},${b}`;
    }, [x, y]);
    const pixel = (x, y) => pixelOf(canvas, x, y);
    const lists = () => JSON.parse(readFileSync(path.join(HOME, '.zenbot/browser/lists.json'), 'utf8'));
    const pageUrl = `http://127.0.0.1:${BR_PAGE}/`;
    // The address bar: a bare host:port opens as a web address, and the page streams.
    await addr.fill(`127.0.0.1:${BR_PAGE}`);
    await addr.press('Enter');
    await untilAsync(async () => (await addr.inputValue()) === pageUrl, 'the address bar follows the page');
    await untilAsync(async () => (await pixel(70, 70)) === 'red', 'the streamed frame shows the test page (a red box)');
    // Discuss uses the current page, not the address being edited, and never sends or changes the draft.
    const discuss = page.getByRole('button', { name: 'Discuss page', exact: true });
    const pageChip = page.getByLabel('context from Web page', { exact: true });
    const composer = page.getByRole('textbox', { name: 'message', exact: true });
    const privateUrl = `${pageUrl}?token=discussion-secret#private-fragment`;
    await addr.fill(privateUrl);
    await addr.press('Enter');
    await untilAsync(async () => (await addr.inputValue()) === privateUrl, 'the browser is on a URL with private components');
    const beforeDiscuss = prompts.length;
    await composer.fill('What is this page for?');
    await addr.fill('https://not-navigated.example/');
    await discuss.click();
    await pageChip.waitFor();
    assert.equal(await pageChip.getAttribute('title'), `URL: ${pageUrl}`, 'the draft contains only the redacted address');
    assert.equal(await pageChip.locator('img').count(), 0, 'Discuss never attaches a screenshot');
    assert.equal(await composer.inputValue(), 'What is this page for?');
    assert.equal(prompts.length, beforeDiscuss, 'Discuss does not send the draft');
    await page.getByRole('button', { name: 'send', exact: true }).click();
    await until(() => prompts.length > beforeDiscuss, 'a normal Send submits the draft with its Web page chip');
    assert.deepEqual(prompts.slice(beforeDiscuss), [
      `<app_context>\n<plugin name="Web page">\nURL: ${pageUrl}\n</plugin>\n</app_context>\n\nWhat is this page for?`,
    ], 'only safe metadata and the typed draft reach the kernel');
    await pageChip.waitFor({ state: 'detached' });
    await page.getByText('Streaming answer, done.').last().waitFor();
    await addr.fill(pageUrl);
    await addr.press('Enter');
    await untilAsync(async () => (await addr.inputValue()) === pageUrl, 'the browser returns to the clean URL');
    // Other schemes never open: the page stays.
    await addr.fill('file:///etc/passwd');
    await addr.press('Enter');
    await page.waitForTimeout(400);
    assert.equal(await addr.inputValue(), pageUrl, 'file: is refused');
    const at = async (x, y) => { const b = await canvas.boundingBox(); return [b.x + x, b.y + y]; };
    const webPoint = page.getByRole('button', { name: 'Point', exact: true });
    const webChip = page.getByLabel('context from Preview (zen)', { exact: true });
    await webPoint.click();
    await page.mouse.click(...(await at(260, 75)));
    await page.getByText('No stable element at that point.').waitFor();
    assert.equal(await webChip.count(), 0, 'a background miss never attaches a screenshot');
    await page.mouse.click(...(await at(70, 70)));
    await webChip.waitFor();
    assert.equal(await pixel(70, 70), 'red', 'Point never clicks the page');
    assert.match(await webChip.getAttribute('title'), /#1 div \(source unknown\)[\s\S]*selector #btn/);
    await page.mouse.click(...(await at(80, 75)));
    await untilAsync(async () => (await webChip.getAttribute('title')).includes('#2 div'), 'second streamed pick uses #2');
    await webChip.getByText('saving…').waitFor({ state: 'detached' });
    assert.equal(await webChip.locator('img').count(), 2, 'both shots are crops from the displayed frame');
    const [r, g, b] = await webChip.locator('img').first().evaluate(async (image) => {
      await image.decode();
      const c = document.createElement('canvas');
      const ctx = c.getContext('2d');
      ctx.drawImage(image, 0, 0);
      return [...ctx.getImageData(10, 10, 1, 1).data];
    });
    assert.ok(r > 200 && g < 60 && b < 60, 'the crop shows the red element the owner saw');
    await untilAsync(async () => (await addr.getAttribute('title')) === 'zen test page', 'the loaded title reaches the Web panel');
    await discuss.click();
    assert.equal(await pageChip.getAttribute('title'), `Title: zen test page\nURL: ${pageUrl}`);
    assert.equal(await webPoint.getAttribute('aria-pressed'), 'true', 'Discuss leaves Point armed');
    assert.equal(await webChip.locator('img').count(), 2, 'the page chip does not replace Point pins');
    await page.getByLabel('remove context from Web page', { exact: true }).click();
    await composer.fill('Compare #1 with #2 in Web');
    await page.getByRole('button', { name: 'send', exact: true }).click();
    await until(() => prompts.at(-1)?.includes('Compare #1 with #2 in Web'), 'Web pins go with the chat prompt');
    assert.ok(!prompts.at(-1).includes('<plugin name="Web page">'), 'the removed chip does not go with the prompt');
    const webShot = prompts.at(-1).match(/\(attached ~\/inbox\/(\d{4}-\d{2}-\d{2}\/browser-\d+(?:-[a-z0-9]+)?\.png)\)/);
    assert.ok(webShot, 'the Web crop is saved and attached');
    const crop = readFileSync(path.join(HOME, 'inbox', webShot[1]));
    assert.deepEqual([crop.readUInt32BE(16), crop.readUInt32BE(20)], [200, 100], 'element-sized crop, not a substitute screenshot');
    await page.getByText('Streaming answer, done.').last().waitFor();

    // A click on the canvas reaches the page with Point off.
    await webPoint.click();
    await page.mouse.click(...(await at(70, 70)));
    await untilAsync(async () => (await pixel(70, 70)) === 'blue', 'a click reaches the page');
    await untilAsync(async () => (await addr.getAttribute('title')) === 'clicked', 'the title follows');
    // Typing, Backspace and a paste reach the focused field.
    await page.mouse.click(...(await at(100, 170)));
    await page.keyboard.type('hello zen');
    await untilAsync(async () => reported.typed === 'hello zen', `typing reaches the page (got ${reported.typed})`);
    await page.keyboard.press('Backspace');
    await untilAsync(async () => reported.typed === 'hello ze', 'Backspace reaches the page');
    await page.locator('.br-sink').evaluate((el) => {
      const dt = new DataTransfer();
      dt.setData('text/plain', 'n pasted');
      el.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
    });
    await untilAsync(async () => reported.typed === 'hello zen pasted', `a paste reaches the page (got ${reported.typed})`);
    // The wheel scrolls it.
    await page.mouse.move(...(await at(400, 400)));
    await page.mouse.wheel(0, 300);
    await untilAsync(async () => Number(reported.scroll) >= 200, `the wheel scrolls the page (got ${reported.scroll})`);
    await page.mouse.wheel(0, -1000);
    await untilAsync(async () => reported.scroll === '0', 'and back to the top');
    // Back and forward follow a link.
    const back = page.getByRole('button', { name: 'Browser back' });
    const forward = page.getByRole('button', { name: 'Browser forward' });
    await page.mouse.click(...(await at(50, 232)));
    await untilAsync(async () => (await addr.inputValue()) === `${pageUrl}second`, 'a link opens the next page');
    await untilAsync(async () => back.isEnabled(), 'back is enabled');
    await back.click();
    await untilAsync(async () => (await addr.inputValue()) === pageUrl, 'back returns');
    await untilAsync(async () => forward.isEnabled(), 'forward is enabled');
    await forward.click();
    await untilAsync(async () => (await addr.inputValue()) === `${pageUrl}second`, 'forward goes on');
    await back.click();
    await untilAsync(async () => (await addr.inputValue()) === pageUrl, 'and back again');
    // Downloads: an attachment link saves into the configured folder, never over a file that is there.
    const downloads = path.join(HOME, 'Downloads');
    assert.ok(existsSync(downloads), 'the launcher made the downloads folder');
    writeFileSync(path.join(downloads, 'report.txt'), 'old report');
    await page.mouse.click(...(await at(50, 362)));
    const saved = page.getByRole('status', { name: 'download' });
    await saved.getByText('Saved to ~/Downloads/report (1).txt').waitFor();
    assert.equal(readFileSync(path.join(downloads, 'report (1).txt'), 'utf8'), 'quarterly numbers', 'the download is in the folder');
    assert.equal(readFileSync(path.join(downloads, 'report.txt'), 'utf8'), 'old report', 'an existing file is kept');
    assert.equal(await addr.inputValue(), pageUrl, 'the page stays where it was');
    if (shots) await page.screenshot({ path: `${shotDir}/browser-download-1300.png` });
    await saved.getByRole('button', { name: 'dismiss download' }).click();
    await saved.waitFor({ state: 'detached' });
    // Open shows the saved file in Files.
    await page.mouse.click(...(await at(50, 362)));
    await saved.getByText('Saved to ~/Downloads/report (2).txt').waitFor();
    await saved.getByRole('button', { name: 'Open', exact: true }).click();
    await page.getByText('quarterly numbers').first().waitFor();
    await openTab();
    await addr.waitFor();
    // Files for a page's input: it opens a picker of the VM's files (the Files view's listing), never the
    // owner's device; Attach sends the chosen paths and the server checks them again.
    mkdirSync(path.join(HOME, 'vmpick/sub'), { recursive: true });
    writeFileSync(path.join(HOME, 'vmpick/pick-me.txt'), 'from the vm');
    writeFileSync(path.join(HOME, 'vmpick/second.txt'), 'second file');
    writeFileSync(path.join(HOME, 'vmpick/sub/deep.txt'), 'deep');
    writeFileSync(path.join(HOME, 'vmpick/.hidden-pick'), 'dot');
    const chooser = page.getByRole('dialog', { name: 'VM file picker' });
    const crumb = chooser.getByRole('navigation', { name: 'Folder' }).locator('.last');
    const askWs = (paths) => page.evaluate((paths) => new Promise((ok) => {
      const ws = new WebSocket(`ws://${location.host}/browser/ws`);
      ws.onopen = () => { ws.send(JSON.stringify({ type: 'files', paths })); setTimeout(() => { ws.close(); ok(); }, 400); };
    }), paths);
    await page.mouse.click(...(await at(50, 420)));
    await chooser.getByText('This page wants a file').waitFor();
    assert.equal(await crumb.innerText(), 'Downloads', 'the picker starts in ~/Downloads when it exists');
    assert.ok(await chooser.getByRole('button', { name: 'From this device…' }).isVisible(), 'the device upload stays, as a secondary button');
    assert.equal(await page.getByLabel('file to send to the page', { exact: true }).evaluate((el) => el.multiple), false, 'a single input takes one file');
    // The server only takes regular files in home that the Files view may read.
    await askWs(['/etc/passwd']);
    await askWs([path.join(HOME, '.zenbot/token')]);
    await askWs([path.join(HOME, 'vmpick')]);
    await askWs([path.join(HOME, 'vmpick/pick-me.txt'), path.join(HOME, 'vmpick/second.txt')]);
    assert.equal(reported.file, undefined, 'a path outside home, a secret, a folder, or two files for a single input is refused');
    await chooser.waitFor();
    // Walk: quick link ~, into a folder, hidden files left out, up and back by the crumbs.
    await chooser.getByRole('button', { name: '~ Home' }).click();
    await crumb.getByText('~').waitFor();
    await chooser.getByRole('button', { name: 'vmpick' }).click();
    await untilAsync(async () => (await crumb.innerText()) === 'vmpick', 'a click on a folder enters it');
    await chooser.getByRole('button', { name: 'pick-me.txt' }).waitFor();
    assert.equal(await chooser.getByRole('button', { name: '.hidden-pick' }).count(), 0, 'dot files are not listed');
    assert.deepEqual(await chooser.getByRole('listitem').evaluateAll((els) => els.map((e) => e.textContent.trim().split(/\s+/)[0])), ['sub', 'pick-me.txt', 'second.txt'], 'folders first, then files');
    assert.ok(await chooser.getByRole('button', { name: 'Attach' }).isDisabled(), 'nothing is picked yet');
    if (shots) await page.screenshot({ path: `${shotDir}/vm-picker-1300.png` });
    await chooser.getByRole('button', { name: 'sub' }).click();
    await chooser.getByRole('button', { name: 'deep.txt' }).waitFor();
    await chooser.getByRole('button', { name: 'Up one folder' }).click();
    await chooser.getByRole('button', { name: 'pick-me.txt' }).waitFor();
    // Pick the file and Attach: the page's own script reads its name and content.
    await chooser.getByRole('button', { name: 'pick-me.txt' }).click();
    await chooser.getByRole('button', { name: 'Attach' }).click();
    await untilAsync(async () => reported.file === 'pick-me.txt' && reported.filetext === 'from the vm', `the page's input received the VM file (got ${reported.file})`);
    await chooser.waitFor({ state: 'detached' });
    // The folder is remembered; Esc cancels and the chooser is not left for a later answer.
    await page.mouse.click(...(await at(50, 420)));
    await chooser.waitFor();
    assert.equal(await crumb.innerText(), 'vmpick', 'the picker opens in the folder used last');
    await page.keyboard.press('Escape');
    await chooser.waitFor({ state: 'detached' });
    await askWs([path.join(HOME, 'vmpick/second.txt')]);
    assert.notEqual(reported.filetext, 'second file', 'a canceled chooser takes no later answer');
    // Several files: checkboxes, Enter attaches.
    await page.mouse.click(...(await at(50, 480)));
    await chooser.getByText('This page wants files').waitFor();
    await chooser.getByRole('checkbox', { name: 'pick-me.txt' }).check();
    await chooser.getByRole('checkbox', { name: 'second.txt' }).check();
    await chooser.getByText('2 selected').waitFor();
    await page.keyboard.press('Enter');
    await untilAsync(async () => reported.many === 'pick-me.txt,second.txt' && reported.manytext === 'from the vm,second file', `both files reached the page (got ${reported.many})`);
    await chooser.waitFor({ state: 'detached' });
    // "From this device…" still uploads the owner's own file to ~/inbox and sends that path.
    await page.mouse.click(...(await at(50, 420)));
    await chooser.waitFor();
    delete reported.file;
    const [deviceChooser] = await Promise.all([page.waitForEvent('filechooser'), chooser.getByRole('button', { name: 'From this device…' }).click()]);
    await deviceChooser.setFiles({ name: 'up.txt', mimeType: 'text/plain', buffer: Buffer.from('from the owner') });
    await untilAsync(async () => reported.file === 'up.txt' && reported.filetext === 'from the owner', `the page's input received the device file (got ${reported.file})`);
    await chooser.waitFor({ state: 'detached' });
    const day = new Date().toISOString().slice(0, 10);
    assert.equal(readFileSync(path.join(HOME, 'inbox', day, 'up.txt'), 'utf8'), 'from the owner', 'the device file was saved in ~/inbox');
    // Cancel closes the picker.
    await page.mouse.click(...(await at(50, 420)));
    await chooser.waitFor();
    await chooser.getByRole('button', { name: 'Cancel' }).click();
    await chooser.waitFor({ state: 'detached' });
    // Favorites and To read: add, persist to lists.json, show in the lists, remove.
    const star = page.getByRole('button', { name: 'favorite', exact: true });
    const read = page.getByRole('button', { name: /To read$/ });
    await star.click();
    await untilAsync(async () => lists().favorites.length === 1, 'a favorite is written');
    assert.equal(lists().favorites[0].url, pageUrl);
    assert.equal(lists().favorites[0].title, 'clicked', 'with the page title');
    await untilAsync(async () => (await star.getAttribute('aria-pressed')) === 'true', 'the star shows it');
    await read.click();
    await untilAsync(async () => lists().toread.length === 1, 'a to-read item is written');
    await untilAsync(async () => (await read.innerText()) === '✓ To read', 'the button shows it');
    await page.getByRole('button', { name: 'lists', exact: true }).click();
    const drop = page.getByRole('region', { name: 'favorites and to read' });
    assert.equal(await drop.getByRole('list', { name: 'Favorites' }).getByRole('listitem').count(), 1);
    assert.equal(await drop.getByRole('list', { name: 'To read' }).getByRole('listitem').count(), 1);
    // It survives a reload (the lists are on the server).
    await page.reload();
    await openTab();
    await addr.waitFor();
    await untilAsync(async () => (await star.getAttribute('aria-pressed')) === 'true', 'the star is on after a reload');
    await page.getByRole('button', { name: 'lists', exact: true }).click();
    await page.getByRole('list', { name: 'To read' }).getByRole('button', { name: /^remove/ }).click();
    await untilAsync(async () => lists().toread.length === 0, 'a read item is removed');
    assert.equal(lists().favorites.length, 1, 'the favorite stays');
    await page.getByRole('list', { name: 'Favorites' }).getByRole('button', { name: /^remove/ }).click();
    await untilAsync(async () => lists().favorites.length === 0, 'a favorite is removed');
    await page.keyboard.press('Escape');
    // The routes: writes need the header, only web addresses go in.
    const post = (body, headers = { 'x-zen-web': '1' }) => fetch(`${base}/api/browser/lists`, { method: 'POST', headers: { 'content-type': 'application/json', ...headers }, body: JSON.stringify(body) });
    assert.equal((await post({ list: 'toread', action: 'add', url: pageUrl }, {})).status, 403, 'writes need X-Zen-Web');
    assert.equal((await post({ list: 'toread', action: 'add', url: 'javascript:alert(1)' })).status, 400, 'only web addresses');
    assert.equal((await post({ list: 'bad', action: 'add', url: pageUrl })).status, 400);
    // A sign-in popup (window.open) keeps its opener alive: it posts back to window.opener and
    // closes, and the view returns to the opener.
    const pageCount = async () => (await (await fetch(`http://127.0.0.1:${BR_CDP}/json/list`)).json()).filter((t) => t.type === 'page').length;
    await page.mouse.click(...(await at(70, 320)));
    await untilAsync(async () => reported.msg === 'signed-in', `the popup posts to its opener (got ${reported.msg})`);
    await untilAsync(async () => (await pageCount()) === 1 && (await addr.inputValue()) === pageUrl, 'the popup closed and the view is back on the opener');
    const before = await frames();
    await page.mouse.click(...(await at(70, 70)));
    await untilAsync(async () => (await frames()) > before, 'the opener streams again');
    // One tab: a page opened by target=_blank takes the view, and the old one is closed.
    await page.mouse.click(...(await at(50, 272)));
    await untilAsync(async () => (await addr.inputValue()) === `${pageUrl}popup`, 'a popup takes the view');
    await untilAsync(async () => (await (await fetch(`http://127.0.0.1:${BR_CDP}/json/list`)).json()).filter((t) => t.type === 'page').length === 1, 'the other pages are closed');
    // The socket needs the page's own Origin, and DevTools stays out of Preview.
    const upgrade = (headers) => new Promise((ok) => {
      const r = http.request({ host: '127.0.0.1', port: PORT, path: '/browser/ws', headers: { Connection: 'Upgrade', Upgrade: 'websocket', 'Sec-WebSocket-Key': 'dGhlIHNhbXBsZSBub25jZQ==', 'Sec-WebSocket-Version': '13', ...headers } });
      r.on('upgrade', (_res, s) => (s.destroy(), ok(101)));
      r.on('response', (res) => ok(res.statusCode));
      r.on('error', () => ok(0));
      r.end();
    });
    assert.equal(await upgrade({ origin: base }), 101, 'the page itself connects');
    assert.equal(await upgrade({ origin: 'http://evil.example' }), 403, "another site's page can't");
    assert.equal(await upgrade({}), 403, 'and neither can something with no Origin');
    assert.equal((await fetch(`${base}/preview/${BR_CDP}/`)).status, 400, 'Preview never shows the DevTools port');
    await page.goto(`${base}/?s=s1`);
    await openTab();
    await addr.fill(pageUrl);
    await addr.press('Enter');
    await untilAsync(async () => (await pixel(70, 70)) === 'red', 'the page again');
    // The agent's hidden page (about:blank#zen-agent), made the way the skill says (Playwright over CDP, as the
    // agent's MCP does): it never takes the view, never closes the owner's page, stays hidden after it navigates, and
    // closing it leaves the view alone.
    {
      const listed = async () => (await (await fetch(`http://127.0.0.1:${BR_CDP}/json/list`)).json()).filter((t) => t.type === 'page');
      const visible = (await listed()).find((t) => t.url === pageUrl);
      assert.ok(visible, 'the owner\'s page is open');
      const settle = () => new Promise((r) => setTimeout(r, 800));
      const intact = async (what) => {
        await settle();
        assert.equal(await addr.inputValue(), pageUrl, `${what}: the panel still shows the owner's page`);
        assert.ok((await listed()).some((t) => t.id === visible.id), `${what}: the owner's page is still open`);
        assert.equal(await pixel(70, 70), 'red', `${what}: the stream is still the owner's page`);
      };
      const agentBrowser = await chromium.connectOverCDP(`http://127.0.0.1:${BR_CDP}`);
      try {
        const context = agentBrowser.contexts()[0];
        const cdp = await context.browser().newBrowserCDPSession();
        const { targetId } = await cdp.send('Target.createTarget', { url: 'about:blank#zen-agent', background: true });
        let agent;
        await untilAsync(async () => (agent = context.pages().find((p) => p.url().endsWith('#zen-agent'))) !== undefined, 'Playwright lists the agent page');
        assert.equal((await listed()).length, 2, 'the agent page is a second page');
        await intact('after it opens');
        await agent.goto(`${pageUrl}second`);
        assert.equal(await agent.title(), 'second', 'the agent page works');
        await intact('after it navigates away from the marker');
        assert.equal((await listed()).length, 2, 'both pages stay open');
        // The owner's own navigation still works beside it.
        await addr.fill(`${pageUrl}popup`);
        await addr.press('Enter');
        await untilAsync(async () => (await addr.inputValue()) === `${pageUrl}popup`, 'the owner can still browse');
        await settle();
        assert.ok((await listed()).some((t) => t.id === targetId), 'the agent page survives the owner browsing');
        await addr.fill(pageUrl);
        await addr.press('Enter');
        await untilAsync(async () => (await pixel(70, 70)) === 'red', 'the owner is back on the test page');
        await agent.close();
        await untilAsync(async () => (await listed()).length === 1, 'the agent page closed');
        await intact('after it closes');
        // The other way, with no code run in the browser: the DevTools /json/new endpoint, then the MCP's browser_tabs.
        const made = await (await fetch(`http://127.0.0.1:${BR_CDP}/json/new?${encodeURIComponent('about:blank#zen-agent')}`, { method: 'PUT' })).json();
        await untilAsync(async () => (await listed()).length === 2, '/json/new opens a second page');
        await intact('after /json/new');
        await fetch(`http://127.0.0.1:${BR_CDP}/json/close/${made.id}`);
        await untilAsync(async () => (await listed()).length === 1, 'the /json/new page closed');
        await intact('after it closes too');
      } finally {
        await agentBrowser.close();
      }
    }
    // The main real case: the agent works while no panel is open (the Hub disconnects 10 s after the last one). It
    // creates its page, registers the id in agent-pages.json (as the skill says) and navigates away from the marker;
    // a panel that connects later must show the owner's page, not it, and leave it open.
    {
      const listed = async () => (await (await fetch(`http://127.0.0.1:${BR_CDP}/json/list`)).json()).filter((t) => t.type === 'page');
      const idsFile = path.join(HOME, '.zenbot/browser/agent-pages.json');
      const saved = () => (existsSync(idsFile) ? JSON.parse(readFileSync(idsFile, 'utf8')) : []);
      const owner = (await listed()).find((t) => t.url === pageUrl);
      assert.ok(owner, "the owner's page is open");
      await page.goto('about:blank'); // the panel closes; the Hub lets go of the browser after 10 s
      await new Promise((r) => setTimeout(r, 11_500));
      const made = await (await fetch(`http://127.0.0.1:${BR_CDP}/json/new?${encodeURIComponent('about:blank#zen-agent')}`, { method: 'PUT' })).json();
      // Registered the documented way: read the list if there is one, append, temp file, rename.
      writeFileSync(`${idsFile}.tmp`, JSON.stringify([...saved(), 'DEADBEEF'.repeat(4), made.id]) + '\n');
      execFileSync('mv', [`${idsFile}.tmp`, idsFile]);
      const agentBrowser = await chromium.connectOverCDP(`http://127.0.0.1:${BR_CDP}`);
      try {
        const agent = agentBrowser.contexts()[0].pages().find((p) => p.url().endsWith('#zen-agent'));
        assert.ok(agent, 'Playwright lists the agent page');
        await agent.goto(`${pageUrl}second`);
        assert.equal(await agent.title(), 'second', 'the agent page works with no panel');
        assert.equal((await listed()).find((t) => t.id === made.id).url, `${pageUrl}second`, 'the marker is gone from its URL');
        await page.goto(`${base}/?s=s1`);
        await openTab();
        await addr.waitFor();
        await untilAsync(async () => (await frames()) >= 1, 'the panel streams');
        await untilAsync(async () => (await addr.inputValue()) !== '', 'the panel reports a page');
        await new Promise((r) => setTimeout(r, 800));
        assert.equal(await addr.inputValue(), pageUrl, "the panel shows the owner's page, not the agent's");
        assert.equal(await pixel(70, 70), 'red', "the stream is the owner's page");
        const open = await listed();
        assert.ok(open.some((t) => t.id === owner.id), "the owner's page is still open");
        const mine = open.find((t) => t.id === made.id);
        assert.ok(mine, 'the agent page is still open');
        assert.equal(mine.url, `${pageUrl}second`, 'and still where the agent left it');
        await untilAsync(async () => !saved().includes('DEADBEEF'.repeat(4)), 'an id that is no longer a page is pruned at connect');
        assert.ok(saved().includes(made.id), "the agent's id is kept in the file");
        assert.equal(await agent.title(), 'second', 'the agent page is still usable');
        // Closing it while connected drops its id from the file.
        await agent.close();
        await untilAsync(async () => !saved().includes(made.id), 'a closed agent page leaves the file');
        assert.equal(await addr.inputValue(), pageUrl, 'the view is untouched');
      } finally {
        await agentBrowser.close();
      }
    }
    // A page is the agent's only by the exact marker URL, a saved id, or an agent page as its opener. The owner's
    // page, or a site's popup, that merely has the fragment #zen-agent is theirs, also after the panel reconnects.
    {
      const listed = async () => (await (await fetch(`http://127.0.0.1:${BR_CDP}/json/list`)).json()).filter((t) => t.type === 'page');
      const idsFile = path.join(HOME, '.zenbot/browser/agent-pages.json');
      const saved = () => (existsSync(idsFile) ? JSON.parse(readFileSync(idsFile, 'utf8')) : []);
      const settle = () => new Promise((r) => setTimeout(r, 800));
      const reconnect = async () => {
        await page.goto('about:blank'); // the panel closes; the Hub lets go of the browser after 10 s
        await new Promise((r) => setTimeout(r, 11_500));
        await page.goto(`${base}/?s=s1`);
        await openTab();
        await addr.waitFor();
        await untilAsync(async () => (await frames()) >= 1, 'the panel streams');
        await untilAsync(async () => (await addr.inputValue()) !== '', 'the panel reports a page');
        await settle();
      };
      // (a) The owner's shown page at a site URL with the fragment, then a reconnect: still shown, open, not registered.
      const hashUrl = `${pageUrl}second#zen-agent`;
      await addr.fill(hashUrl);
      await addr.press('Enter');
      await untilAsync(async () => (await addr.inputValue()) === hashUrl, 'the owner opens a page with the #zen-agent fragment');
      await settle();
      assert.equal((await listed()).length, 1, 'one page is open');
      await reconnect();
      assert.equal(await addr.inputValue(), hashUrl, "after the reconnect the panel still shows the owner's page");
      const ownerHash = await listed();
      assert.equal(ownerHash.length, 1, 'and nothing else was opened or closed');
      assert.equal(ownerHash[0].url, hashUrl, 'the page is where the owner left it');
      assert.ok(!saved().includes(ownerHash[0].id), "a fragment does not register the page as the agent's");
      await addr.fill(pageUrl);
      await addr.press('Enter');
      await untilAsync(async () => (await pixel(70, 70)) === 'red', 'the owner is back on the test page');
      // (b) A site's popup at a #zen-agent URL (its opener is the owner's page) is shown like any popup.
      await page.mouse.click(...(await at(340, 320)));
      await untilAsync(async () => (await addr.inputValue()) === `${pageUrl}popup#zen-agent`, 'a site popup with the fragment takes the view');
      const sitePopup = (await listed()).find((t) => t.url === `${pageUrl}popup#zen-agent`);
      assert.ok(sitePopup, 'the popup is open');
      assert.ok(!saved().includes(sitePopup.id), "the popup is not registered as the agent's");
      await fetch(`http://127.0.0.1:${BR_CDP}/json/close/${sitePopup.id}`);
      await untilAsync(async () => (await listed()).length === 1 && (await addr.inputValue()) === pageUrl, 'closing it returns the view to the opener');
      // (c) A popup opened from the agent's page is the agent's too: it neither takes the view nor closes the owner's page.
      const owner = (await listed())[0];
      const agentBrowser = await chromium.connectOverCDP(`http://127.0.0.1:${BR_CDP}`);
      try {
        const context = agentBrowser.contexts()[0];
        const cdp = await context.browser().newBrowserCDPSession();
        const { targetId } = await cdp.send('Target.createTarget', { url: 'about:blank#zen-agent', background: true });
        let agent;
        await untilAsync(async () => (agent = context.pages().find((p) => p.url().endsWith('#zen-agent'))) !== undefined, 'Playwright lists the agent page');
        await agent.goto(pageUrl);
        await agent.click('a[href="/popup"]'); // target=_blank from the agent's page
        await untilAsync(async () => (await listed()).length === 3, "the agent's popup opens");
        await settle();
        const open = await listed();
        const popup = open.find((t) => t.url === `${pageUrl}popup`);
        assert.ok(popup, 'the popup is the one the agent opened');
        assert.ok(open.some((t) => t.id === owner.id), "the owner's page is still open");
        assert.ok(open.some((t) => t.id === targetId), "the agent's page is still open");
        assert.equal(await addr.inputValue(), pageUrl, 'the popup did not take the view');
        assert.equal(await pixel(70, 70), 'red', "the stream is still the owner's page");
        await untilAsync(async () => saved().includes(popup.id), "the agent's popup is registered");
        // Closing the popup, then the agent page, leaves the view alone and the file clean.
        await fetch(`http://127.0.0.1:${BR_CDP}/json/close/${popup.id}`);
        await untilAsync(async () => (await listed()).length === 2 && !saved().includes(popup.id), 'the popup closes and leaves the file');
        await agent.close();
        await untilAsync(async () => (await listed()).length === 1, 'the agent page closed');
        await settle();
        assert.equal(await addr.inputValue(), pageUrl, 'the view is untouched');
        assert.ok((await listed()).some((t) => t.id === owner.id), "the owner's page is still open");
      } finally {
        await agentBrowser.close();
      }
    }
    if (shots) await page.screenshot({ path: `${shotDir}/browser-1300.png` });

    // A phone: the tab opens from the chat's header, a tap clicks, a drag scrolls.
    await page.getByRole('tab', { name: 'Files', exact: true }).click();
    const ctx = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 2, hasTouch: true, isMobile: true });
    const ph = await ctx.newPage();
    try {
      ph.setDefaultTimeout(8000);
      await ph.goto(`${base}/?s=s1`);
      await ph.getByRole('button', { name: 'Browser', exact: true }).click();
      const pcanvas = ph.locator('canvas.br-canvas');
      await untilAsync(async () => Number((await pcanvas.getAttribute('data-frames')) ?? 0) >= 1, 'the phone streams too');
      const paddr = ph.getByLabel('browser address');
      await paddr.fill(`127.0.0.1:${BR_PAGE}`);
      await paddr.press('Enter');
      await untilAsync(async () => (await paddr.inputValue()) === pageUrl, 'the phone navigates');
      await untilAsync(async () => (await pixelOf(pcanvas, 70, 70)) === 'red', 'the phone shows the page');
      // The page is sized to the phone's panel (the first frames may still be the desktop's size).
      await untilAsync(async () => (await pcanvas.evaluate((c) => parseFloat(c.style.width) <= 390 && c.width === 2 * parseFloat(c.style.width))), 'the frame fits the phone');
      const pb = await pcanvas.boundingBox();
      const cw = await pcanvas.evaluate((c) => [c.width, c.height, c.style.width]);
      assert.ok(pb.width <= 390 && cw[0] === 2 * Math.round(pb.width) && cw[1] > 300, `a phone-wide frame, as tall as the panel (got ${cw})`);
      // The VM picker on a phone: inside the panel, the footer reachable; a file picked and attached.
      delete reported.file;
      await ph.touchscreen.tap(pb.x + 50, pb.y + 420);
      const pchooser = ph.getByRole('dialog', { name: 'VM file picker' });
      await pchooser.waitFor();
      await pchooser.getByRole('button', { name: '~ Home' }).tap();
      await pchooser.getByRole('button', { name: 'vmpick' }).tap();
      await pchooser.getByRole('button', { name: 'pick-me.txt' }).tap();
      const pbox = await pchooser.boundingBox();
      const abox = await pchooser.getByRole('button', { name: 'Attach' }).boundingBox();
      assert.ok(pbox.x >= 0 && pbox.x + pbox.width <= 390 && abox.x + abox.width <= 390 && abox.y + abox.height <= 844, `the phone picker fits the screen (${JSON.stringify([pbox, abox])})`);
      assert.equal(await ph.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true, 'no sideways scroll with the picker open');
      if (shots) await ph.screenshot({ path: `${shotDir}/vm-picker-390.png` });
      await pchooser.getByRole('button', { name: 'Attach' }).tap();
      await untilAsync(async () => reported.file === 'pick-me.txt' && reported.filetext === 'from the vm', `the phone attaches a VM file (got ${reported.file})`);
      await pchooser.waitFor({ state: 'detached' });
      await ph.getByRole('button', { name: 'Discuss page', exact: true }).tap();
      await ph.getByText('Page attached. Go back to the chat to write your comment.').waitFor();
      await ph.getByRole('button', { name: 'Point', exact: true }).tap();
      await ph.touchscreen.tap(pb.x + 70, pb.y + 70);
      await ph.getByText('#1 div: back to the chat to write your comment').waitFor();
      assert.equal(await pixelOf(pcanvas, 70, 70), 'red', 'Point intercepts a phone tap');
      await ph.getByRole('button', { name: 'Back to the chat' }).click();
      await ph.getByLabel('context from Web page', { exact: true }).waitFor();
      await ph.getByLabel('remove context from Web page', { exact: true }).click();
      await ph.getByLabel('context from Preview (zen)', { exact: true }).waitFor();
      await ph.getByLabel('remove context from Preview (zen)').click();
      await ph.getByRole('button', { name: 'Browser', exact: true }).click();
      await untilAsync(async () => (await pixelOf(pcanvas, 70, 70).catch(() => '')) === 'red', 'the phone returns to the streamed page');
      await ph.touchscreen.tap(pb.x + 70, pb.y + 70);
      await untilAsync(async () => (await pixelOf(pcanvas, 70, 70)) === 'blue', 'a normal tap clicks');
      await untilAsync(async () => reported.touch === 'native', 'the VM page receives a real touch contact');
      const cdp = await ctx.newCDPSession(ph);
      const touchAt = (type, y) => cdp.send('Input.dispatchTouchEvent', { type, touchPoints: type === 'touchEnd' ? [] : [{ x: pb.x + 200, y: pb.y + y }] });
      await touchAt('touchStart', 500);
      for (let y = 460; y >= 200; y -= 40) await touchAt('touchMove', y);
      await touchAt('touchEnd', 200);
      await untilAsync(async () => Number(reported.scroll) >= 150, `a drag scrolls the page (got ${reported.scroll})`);
      assert.equal(await ph.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true, 'no sideways scroll at 390px');
      if (shots) await ph.screenshot({ path: `${shotDir}/browser-390.png` });
      await ph.goto(`${base}/?s=s1&view=preview`);
      await ph.getByRole('heading', { name: 'Browser' }).waitFor();
      await ph.getByLabel('preview address').waitFor();
      assert.equal(await ph.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true, 'Local fits at 390px');
      if (shots) await ph.screenshot({ path: `${shotDir}/browser-local-390.png` });
    } finally {
      await ctx.close();
    }

    // A Retina window resized while the page settles: the VM page ends at the panel's size every
    // time (a detailed capture racing a viewport change used to put the previous size back).
    const hi = await browser.newContext({ viewport: { width: 1300, height: 850 }, deviceScaleFactor: 2 });
    try {
      const hp = await hi.newPage();
      await hp.goto(`${base}/?view=browser`);
      await hp.locator('.br-canvas[data-frames]').waitFor();
      const vmSize = async () => {
        const { webSocketDebuggerUrl } = (await (await fetch(`http://127.0.0.1:${BR_CDP}/json/list`)).json()).find((t) => t.type === 'page');
        const ws = new WebSocket(webSocketDebuggerUrl);
        await new Promise((ok) => (ws.onopen = ok));
        const got = await new Promise((ok) => {
          ws.onmessage = (e) => ok(JSON.parse(e.data).result?.result?.value);
          ws.send(JSON.stringify({ id: 1, method: 'Runtime.evaluate', params: { expression: 'innerWidth + "x" + innerHeight' } }));
        });
        ws.close();
        return got;
      };
      const box = () => hp.locator('.br-box').evaluate((el) => `${el.clientWidth}x${el.clientHeight}`);
      for (const [w, h] of [[700, 600], [1300, 850], [820, 640], [1200, 800], [700, 600]]) {
        const from = hp.viewportSize();
        for (let i = 1; i <= 6; i++) {
          await hp.setViewportSize({ width: Math.round(from.width + ((w - from.width) * i) / 6), height: Math.round(from.height + ((h - from.height) * i) / 6) });
          await hp.waitForTimeout(140);
        }
        await hp.waitForTimeout(900);
        const want = await box();
        await untilAsync(async () => (await vmSize()) === want, `the VM page follows a ${w}x${h} Retina window (want ${want}, got ${await vmSize()})`);
        assert.equal(await hp.locator('.br-canvas').evaluate((el) => `${parseInt(el.style.width)}x${parseInt(el.style.height)}`), want, 'and the picture is drawn at the panel size');
      }
      // Scrolling and settling (motion frames, then a detailed capture) never change the drawn size:
      // Chromium reports some Retina frames in device pixels, which used to flicker between zooms.
      await hp.locator('.br-canvas').evaluate((c) => {
        window.__sizes = new Set([c.style.width + 'x' + c.style.height]);
        new MutationObserver(() => window.__sizes.add(c.style.width + 'x' + c.style.height)).observe(c, { attributes: true, attributeFilter: ['style'] });
      });
      const cb = await hp.locator('.br-canvas').boundingBox();
      await hp.mouse.move(cb.x + 100, cb.y + 100);
      for (let i = 0; i < 4; i++) {
        await hp.mouse.wheel(0, i % 2 ? -300 : 300);
        await hp.waitForTimeout(700);
      }
      const drawnAt = (await box()).split('x').map((n) => `${n}px`).join('x');
      assert.deepEqual(await hp.evaluate(() => [...window.__sizes]), [drawnAt], 'the picture never changes zoom while it scrolls and settles');
    } finally {
      await hi.close();
    }
  }

  // Settings › You edits USER.md through the kernel, in place; MEMORY.md is shown as read-only.
  await page.goto(`${base}/?view=settings`);
  await page.locator('.card', { hasText: 'USER.md' }).getByRole('button', { name: 'Edit', exact: true }).click();
  const userBox = page.getByRole('textbox', { name: 'USER.md' });
  assert.equal(await userBox.inputValue(), '# You\n', 'the editor loads USER.md from the kernel');
  await userBox.fill('# You\n\nLikes calm.\n');
  await page.locator('.uedit').getByRole('button', { name: 'Save', exact: true }).click();
  await userBox.waitFor({ state: 'detached' });
  assert.equal(userText, '# You\n\nLikes calm.\n', 'Save PUTs USER.md to the kernel');
  assert.ok(page.url().includes('view=settings'), 'editing USER.md stays in Settings');
  await page.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Memory', exact: true }).click();
  await page.getByRole('button', { name: /View MEMORY\.md read-only/ }).waitFor();

  // An MCP App an agent's tool call opened is drawn inline in the chat, where the call is: no tab, no
  // panel, no command. Reopened from the tape (s4: two calls) and live (a turn that calls it).
  await page.goto(`${base}/?s=s4`);
  const cards = page.locator('[data-app-card="zenfx"]');
  await cards.first().waitFor();
  assert.equal(await cards.count(), 2, 'one inline card per tool call that opened an app');
  assert.equal(await page.locator('.pane.view').count(), 0, 'no side panel opened for it');
  assert.equal(await page.locator('.w .wline', { hasText: 'Used a tool' }).count(), 2, 'the folded "Used a tool" line stays above each card');
  const cardFrame0 = cards.nth(0).frameLocator('iframe[data-plugin="zenfx"]');
  const cardFrame1 = cards.nth(1).frameLocator('iframe[data-plugin="zenfx"]');
  await cardFrame0.locator('#out', { hasText: 'result: rolled 8: 4' }).waitFor();
  await cardFrame1.locator('#out', { hasText: 'result: rolled 3: 2' }).waitFor();
  await cardFrame0.locator('#ctx', { hasText: 'slot=chat' }).waitFor();
  const hostHeight = (n) => cards.nth(n).locator('.host').evaluate((el) => Math.round(el.getBoundingClientRect().height));
  await untilAsync(async () => (await hostHeight(0)) === 640, 'a tall app grows to the cap and scrolls inside');
  // A tool call from inside a card reaches the kernel through the relay, for this session, and touches only that card.
  await cardFrame1.getByRole('button', { name: 'Roll', exact: true }).click();
  await cardFrame1.locator('#out', { hasText: 'rolled 20: 4' }).waitFor();
  assert.deepEqual(calls.at(-1), { plugin: 'zenfx', tool: 'zenfx_roll', arguments: { sides: 20 }, session: 's4' });
  assert.equal(await cardFrame0.locator('#out').textContent(), 'result: rolled 8: 4', 'the other card is its own frame');
  // The phone: the card is the chat column's width, nothing overflows.
  await page.setViewportSize({ width: 390, height: 800 });
  await untilAsync(async () => (await cards.nth(0).evaluate((el) => Math.round(el.getBoundingClientRect().width))) <= 390, 'the card fits a phone');
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true, 'no sideways scroll at 390px');
  if (shots) { await cards.nth(0).scrollIntoViewIfNeeded(); await page.screenshot({ path: `${shotDir}/chat-app-card-390.png` }); }
  await page.setViewportSize({ width: 1300, height: 850 });
  if (shots) await page.screenshot({ path: `${shotDir}/chat-app-card-1300.png` });
  // Live: the same card appears the moment the result arrives, with no tab or panel opened.
  await page.goto(`${base}/?s=s1`);
  await box.waitFor();
  await box.fill('Roll for me');
  await box.press('Enter');
  await page.locator('[data-app-card="zenfx"]').waitFor();
  await page.frameLocator('[data-app-card="zenfx"] iframe[data-plugin="zenfx"]').locator('#out', { hasText: 'result: rolled 12: 7' }).waitFor();
  assert.equal(await page.locator('.pane.view').count(), 0, 'live, no side panel either');
  // "Open in side panel" is offered, and shows the same app there.
  await page.locator('[data-app-card="zenfx"]').getByRole('button', { name: 'Open in side panel' }).click();
  await page.frameLocator('.pane.view iframe[data-plugin="zenfx"]').locator('#out', { hasText: 'result: rolled 12: 7' }).waitFor();

  // Settings › Plugins: remove asks first, then the plugin goes.
  await page.goto(`${base}/?view=sessions`);
  await page.locator('.agent').first().click();
  await page.locator('.me .icon[title="Settings"]').click();
  await page.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Plugins', exact: true }).click();
  await page.getByText(/Everything in the marketplace is installed and up to date|Each plugin says what it needs before anything is installed/).waitFor();
  // A short window: the page scrolls, and the plugin list keeps its full height (it used to shrink and clip).
  await page.setViewportSize({ width: 1300, height: 360 });
  const fit = await page.locator('.sbody').evaluate((b) => ({ clipped: [...b.querySelectorAll('.rows')].some((r) => r.scrollHeight > r.clientHeight + 1), scrolls: b.scrollHeight > b.clientHeight }));
  assert.deepEqual(fit, { clipped: false, scrolls: true }, 'Settings › Plugins scrolls instead of clipping its lists');
  await page.setViewportSize({ width: 1300, height: 850 });
  assert.equal(await page.getByRole('button', { name: 'Update to 0.0.9', exact: true }).count(), 0, 'a stale catalog never offers a downgrade');
  const removeAll = installedPlugins.length;
  for (const p of [...installedPlugins]) {
    const t = p.title || p.name;
    const row = page.locator('.li[aria-label="' + t + '"]');
    await row.getByRole('button', { name: 'Remove', exact: true }).first().click();
    assert.equal(installedPlugins.length, removeAll, 'remove asks first');
    await row.locator('.confirm').getByRole('button', { name: 'Remove', exact: true }).click();
    await row.getByRole('button', { name: 'Remove', exact: true }).waitFor({ state: 'detached' }); // back in the marketplace
  }
  assert.equal(installedPlugins.length, 0);
  await page.goto(`${base}/?view=files&file=${encodeURIComponent(path.join(VAULT, 'wiki/God.md'))}`);
  await page.getByRole('heading', { name: 'God' }).waitFor();
  assert.equal(await page.getByRole('tab', { name: 'Reading', exact: true }).count(), 0);
  assert.equal(await page.locator('iframe').count(), 0);
  await page.getByRole('button', { name: 'Edit', exact: true }).click();
  await page.getByRole('textbox', { name: 'Markdown source' }).waitFor();


  // Connectors: Settings shows what a connector offers (prompts, resources, a skill with the owner's approval).
  const mcpShots = process.env.ZEN_MCP_SHOTS;
  if (mcpShots) mkdirSync(mcpShots, { recursive: true });
  await page.goto(`${base}/?view=settings`);
  await page.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Connectors', exact: true }).click();
  await page.locator('[data-connector="weather"] .li').click();
  const cat = page.locator('[data-catalog="weather"]');
  await cat.waitFor();
  assert.deepEqual(await cat.locator('[data-prompt]').evaluateAll((l) => l.map((e) => e.dataset.prompt)), ['review', 'daily'], 'the catalog lists the prompts');
  assert.ok((await cat.locator('[data-prompt="review"]').innerText()).includes('file *'), 'a prompt shows its required argument');
  await cat.locator('[data-resource="weather://cities"]').waitFor();
  await cat.locator('[data-template="weather://city/{name}"]').waitFor();
  const skillRow = cat.locator('[data-skill="forecast"]');
  assert.equal(await skillRow.getAttribute('data-approval'), 'none', 'a skill starts unapproved');
  assert.ok((await skillRow.innerText()).includes('ignored'), 'a skill that asks for tools says they are ignored');
  for (const [label, vp] of [['desktop', { width: 1280, height: 900 }], ['phone', { width: 390, height: 844 }]]) {
    await page.setViewportSize(vp);
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), `${label}: the connector detail doesn't overflow sideways`);
    if (mcpShots) { await cat.scrollIntoViewIfNeeded(); await page.screenshot({ path: `${mcpShots}/connector-detail-${label}.png` }); }
  }
  await page.setViewportSize({ width: 1300, height: 850 });
  await skillRow.getByRole('switch').click();
  await until(() => mcpLog.some((l) => l.route === 'approval'), 'the approval reaches the kernel');
  assert.deepEqual(mcpLog.find((l) => l.route === 'approval').body, { uri: 'skill://forecast/SKILL.md', approved: true, set: SKILL_SET }, 'approval carries the set the owner saw');
  await page.locator('[data-skill="forecast"][data-approval="approved"]').waitFor();
  await skillRow.getByRole('switch').click();
  await page.locator('[data-skill="forecast"][data-approval="none"]').waitFor();
  assert.deepEqual(mcpLog.filter((l) => l.route === 'approval').at(-1).body, { uri: 'skill://forecast/SKILL.md', approved: false }, 'revoking sends no set');

  // A connector tool running: its progress and task state show under the working row, and go when it ends.
  await page.goto(`${base}/?s=s1`);
  const mbox = page.getByRole('textbox', { name: 'message' });
  await mbox.fill('Run the forecast');
  await mbox.press('Enter');
  const gauge = page.locator('[data-mcp-gauge="forecast"]');
  await gauge.waitFor();
  await gauge.locator('[data-gauge-text]', { hasText: 'Fetching stations · 3 of 10' }).waitFor();
  assert.equal(await gauge.locator('[role=progressbar]').getAttribute('aria-valuenow'), '30', 'the bar is 3 of 10');
  await gauge.locator('[data-gauge-task]', { hasText: 'task working' }).waitFor();
  liveSend({ type: 'mcp_progress', server: 'weather', tool: 'forecast', progress: 7, total: 10, message: 'Merging' });
  liveSend({ type: 'mcp_task', server: 'weather', tool: 'forecast', task_id: 't9', status: 'input_required' });
  await gauge.locator('[data-gauge-text]', { hasText: 'Merging · 7 of 10' }).waitFor();
  await gauge.locator('[data-gauge-task]', { hasText: 'task input required' }).waitFor();
  assert.equal(await gauge.locator('[role=progressbar]').getAttribute('aria-valuenow'), '70');
  assert.equal(await page.locator('[data-mcp-gauge]').count(), 1, 'one gauge for one call');

  // A request waiting on the owner: an address is shown whole, as a link, and never opened by the page.
  const requested = [];
  page.on('request', (rq) => { if (rq.url().includes('auth.example.com')) requested.push(rq.url()); });
  const loginUrl = 'https://auth.example.com/login?session=abc123&next=%2Fdone';
  mcpPending = [
    { id: 'p-other', session: 'someone-else', server: 'weather', message: 'Not this chat', schema: { mode: 'url', url: 'https://other.example.com/' }, mode: 'url', url: 'https://other.example.com/', created_at: now, expires_at: now },
    { id: 'p-url', session: 's1', server: 'weather', message: 'Sign in to Weather to continue', schema: { mode: 'url', url: loginUrl, elicitationId: 'e1' }, mode: 'url', url: loginUrl, created_at: now, expires_at: now },
  ];
  pushEvent({ topic: 'mcp' });
  const urlCard = page.locator('[data-mcp-pending="p-url"]');
  await urlCard.waitFor();
  assert.equal(await page.locator('[data-mcp-pending]').count(), 1, 'only this session\'s requests show');
  const link = urlCard.locator('[data-mcp-url]');
  assert.equal(await link.getAttribute('href'), loginUrl, 'the link is the whole address');
  assert.equal((await link.innerText()).trim(), loginUrl, 'the address is shown in full');
  assert.equal(await link.getAttribute('rel'), 'noopener noreferrer');
  assert.equal(await link.getAttribute('target'), '_blank');
  assert.ok((await urlCard.innerText()).includes('hasn\'t opened it'), 'the card says nothing was opened');
  await page.waitForTimeout(400);
  assert.deepEqual(requested, [], 'the page never fetches or opens the address by itself');
  for (const [label, vp] of [['desktop', { width: 1280, height: 900 }], ['phone', { width: 390, height: 844 }]]) {
    await page.setViewportSize(vp);
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), `${label}: the address card doesn't overflow sideways`);
    if (mcpShots) await page.screenshot({ path: `${mcpShots}/url-card-${label}.png` });
  }
  await page.setViewportSize({ width: 1300, height: 850 });
  await urlCard.getByRole('button', { name: /Accept/ }).click();
  await until(() => mcpLog.some((l) => l.route === 'respond' && l.id === 'p-url'), 'the answer reaches the kernel');
  assert.deepEqual(mcpLog.find((l) => l.route === 'respond' && l.id === 'p-url').body, { action: 'accept' }, 'accepting an address sends no content');
  await urlCard.waitFor({ state: 'detached' });
  assert.deepEqual(requested, [], 'accepting does not open the address either');
  // A form request: its fields, answered with content; declining sends none.
  mcpPending = [{ id: 'p-form', session: 's1', server: 'weather', message: 'Which city?', schema: { type: 'object', properties: { city: { type: 'string', title: 'City' }, days: { type: 'integer' }, metric: { type: 'boolean' } }, required: ['city'] }, mode: 'form', url: null, created_at: now, expires_at: now }];
  pushEvent({ topic: 'mcp' });
  const formCard = page.locator('[data-mcp-pending="p-form"]');
  await formCard.waitFor();
  await formCard.getByLabel('City *').fill('Lisbon');
  await formCard.getByLabel('days').fill('3');
  await formCard.getByLabel('metric').check();
  await formCard.getByRole('button', { name: 'Send', exact: true }).click();
  await until(() => mcpLog.some((l) => l.id === 'p-form'), 'the form answer reaches the kernel');
  assert.deepEqual(mcpLog.find((l) => l.id === 'p-form').body, { action: 'accept', content: { city: 'Lisbon', days: 3, metric: true } });
  await formCard.waitFor({ state: 'detached' });
  liveSend({ type: 'tool_end', call_id: 'f1', is_error: false, ms: 900 });
  await gauge.waitFor({ state: 'detached' });
  liveSend({ type: 'end', error: null, turn: { input_tokens: 1, output_tokens: 1 }, next: false });
  liveSend({ type: 'idle' });

  // The composer's connector button: a prompt with arguments (completed as typed), then a resource.
  await page.reload();
  const mbox2 = page.getByRole('textbox', { name: 'message' });
  await mbox2.fill('Before:');
  await page.locator('[data-mcp-picker]').click();
  const pop = page.locator('[data-mcp-pop]');
  await pop.locator('[data-pick-prompt="daily"]').waitFor();
  await pop.locator('[data-pick-resource="weather://cities"]').waitFor();
  await pop.locator('[data-pick-template="weather://city/{name}"]').waitFor();
  if (mcpShots) await page.screenshot({ path: `${mcpShots}/composer-picker.png` });
  await pop.locator('[data-pick-prompt="review"]').click();
  const fileArg = pop.locator('[data-arg="file"]');
  await fileArg.fill('src/m');
  await until(() => mcpLog.some((l) => l.route === 'complete'), 'completion is asked as the owner types');
  const completeBody = mcpLog.find((l) => l.route === 'complete').body;
  const chatSid = completeBody.session;
  assert.ok(chatSid, 'a connector request names the session the chat is in (what it turned off is refused)');
  assert.deepEqual(completeBody, { ref: { type: 'ref/prompt', name: 'review' }, argument: { name: 'file', value: 'src/m' }, context: {}, session: chatSid });
  await untilAsync(async () => (await pop.locator('datalist option').count()) === 2, 'the suggestions fill the list');
  await fileArg.fill('src/main.rs');
  await pop.getByRole('button', { name: 'Insert', exact: true }).click();
  await untilAsync(async () => (await mbox2.inputValue()) === 'Before:\n\nPlease review src/main.rs.', 'the expanded prompt lands after what was typed');
  assert.deepEqual(mcpLog.find((l) => l.route === 'prompt').body, { name: 'review', arguments: { file: 'src/main.rs' }, session: chatSid });
  assert.equal(await pop.count(), 0, 'the picker closes');
  assert.equal(prompts.at(-1) !== 'Before:\n\nPlease review src/main.rs.', true, 'nothing is sent until the owner sends it');
  await page.locator('[data-mcp-picker]').click();
  await pop.locator('[data-pick-resource="weather://cities"]').click();
  await untilAsync(async () => (await mbox2.inputValue()).endsWith('<mcp-resource uri="weather://cities" external="true">\nRead it\n</mcp-resource>'), 'a resource is read into the message');
  assert.deepEqual(mcpLog.find((l) => l.route === 'read').body, { uri: 'weather://cities', session: chatSid });
  await page.locator('[data-mcp-picker]').click();
  await pop.locator('[data-pick-template="weather://city/{name}"]').click();
  await pop.locator('[data-arg="name"]').fill('Porto');
  await pop.getByRole('button', { name: 'Insert', exact: true }).click();
  await untilAsync(async () => (await mbox2.inputValue()).includes('uri="weather://city/Porto"'), 'a template is read with its arguments');
  assert.deepEqual(mcpLog.filter((l) => l.route === 'read').at(-1).body, { template: 'weather://city/{name}', arguments: { name: 'Porto' }, session: chatSid });

  // The composer's tools button: this session turns servers and tools off, never on what Settings left off.
  await mbox2.fill('');
  const count = page.locator('[data-tools-count]');
  await untilAsync(async () => (await count.innerText()) === '4 tools', 'the button counts the tools that are on (radar is off in Settings)');
  const tpop = page.locator('[data-tools-pop]');
  const putsFor = () => selectionPuts.filter((p) => p.session === chatSid).map((p) => p.body);
  const openTools = async () => { if (!(await tpop.count())) await page.locator('[data-tools-btn]').click(); await tpop.waitFor(); };
  await openTools();
  await tpop.locator('[data-server="weather"]').waitFor();
  await tpop.locator('[data-expand="weather"]').click();
  await tpop.locator('[data-tool="radar"]').waitFor();
  assert.equal(await tpop.locator('[data-switch-tool="radar"]').isDisabled(), true, 'a tool that is off in Settings can\'t be switched on here');
  assert.ok((await tpop.locator('[data-tool="radar"]').innerText()).includes('off in Settings'), 'and says why');
  if (mcpShots) await page.screenshot({ path: `${mcpShots}/tools-desktop.png` });
  await tpop.locator('[data-switch-tool="forecast"]').click();
  await untilAsync(async () => (await count.innerText()) === '3 tools', 'turning a tool off lowers the count');
  assert.deepEqual(putsFor().at(-1), { server: 'weather', tool: 'forecast', on: false }, 'one tool: one request naming server and tool');
  assert.equal(await tpop.locator('[data-switch-tool="forecast"]').getAttribute('aria-checked'), 'false');
  await tpop.locator('[data-switch-server="notes"]').click();
  await untilAsync(async () => (await count.innerText()) === '1 tool', 'turning a server off takes its tools');
  assert.deepEqual(putsFor().at(-1), { server: 'notes', on: false }, 'one server: one request');
  assert.ok((await tpop.locator('[data-server="notes"]').innerText()).includes('off'), 'the server says it is off');
  // Phone width: the dropdown fits the screen.
  await page.setViewportSize({ width: 390, height: 844 });
  await openTools();
  const tbox = await tpop.boundingBox();
  assert.ok(tbox && tbox.x >= 0 && tbox.x + tbox.width <= 390 + 1 && tbox.y >= 0, `the dropdown fits a phone: ${JSON.stringify(tbox)}`);
  assert.equal(await tpop.evaluate((e) => e.scrollWidth <= e.clientWidth), true, 'and nothing spills sideways');
  if (mcpShots) await page.screenshot({ path: `${mcpShots}/tools-phone.png` });
  await page.setViewportSize({ width: 1280, height: 900 });
  await openTools();
  await tpop.locator('[data-tools-reset]').click();
  await untilAsync(async () => (await count.innerText()) === '4 tools', 'reset turns everything that is on in Settings back on');
  assert.deepEqual(putsFor().at(-1), { reset: true });
  // Esc closes it.
  await page.keyboard.press('Escape');
  await tpop.waitFor({ state: 'detached' });
  // `/tools` with no argument opens it; with arguments it is the shared command (the same text everywhere).
  await mbox2.fill('/tools');
  await mbox2.press('Enter');
  await tpop.waitFor();
  await page.keyboard.press('Escape');
  await mbox2.fill('/tools off weather/alerts');
  await mbox2.press('Enter');
  await untilAsync(async () => putsFor().at(-1)?.tool === 'alerts', 'the shared command switches the tool for this session');
  assert.deepEqual(putsFor().at(-1), { server: 'weather', tool: 'alerts', on: false });
  await untilAsync(async () => (await count.innerText()) === '3 tools', 'and the button follows it');
  // The version watch: nothing on a first visit; after a restart onto a new version, one notice; while
  // main is ahead, an Update notice once per running version (it starts the upgrade).
  const toast = page.locator('.toast');
  assert.equal(await page.evaluate(() => localStorage.getItem('zen.version.seen')), 'aaa1111', 'the first visit only notes the version');
  kernelVersion = { running: 'bbb2222', latest: 'ccc3333', behind: 2, available: true };
  await page.reload();
  await toast.getByText('zenbot updated to bbb2222').waitFor();
  await toast.getByRole('button', { name: "What's new" }).click();
  await page.getByRole('heading', { name: 'Updates' }).first().waitFor();
  await page.reload();
  await toast.getByText('zenbot update available: 2 new changes').waitFor();
  await toast.getByRole('button', { name: 'Update', exact: true }).click();
  await toast.getByText('Updating: zenbot restarts once no session is working').waitFor();
  assert.equal(upgrades, 1, 'Update starts the upgrade');
  await page.reload();
  await page.waitForTimeout(800);
  assert.equal(await toast.getByText(/update available/).count(), 0, 'told once per running version');

  assert.deepEqual(errors, []);
  console.log('zen e2e: all passed');
} finally {
  await browser.close();
  server.kill();
  kernel.close();
  vmBrowser.kill();
  testPage.close();
}
