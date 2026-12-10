// The chat's conversation as entries, kept as their source (as the terminal's transcript.rs):
// owner and kernel prompts, assistant Markdown, runs of tool calls ("Work") with their results,
// questions, command output and dim notes. Pure helpers; Chat.svelte holds the state.

import type { AppCard, Block, Message, ToolResult, TurnRecord } from '../api.ts';

export interface Step {
  name: string;
  args: Record<string, unknown>;
  /** The tool call's id, to match its result. */
  id?: string;
  result?: Result;
}

export interface Result {
  /** All non-empty lines (the first 3 show; a click shows the rest). */
  lines: string[];
  error: boolean;
  /** The MCP App the call opened, drawn inline under its Work line. */
  ui?: AppCard;
}

export type Sty = 'dim' | 'warn' | 'err' | 'accent' | 'plain';

export type Entry =
  | { k: 'user'; key: number; text: string; kernel: boolean }
  | { k: 'md'; key: number; text: string }
  | { k: 'work'; key: number; steps: Step[]; open: boolean | null }
  | { k: 'result'; key: number; result: Result; id?: string }
  | { k: 'line'; key: number; text: string; sty: Sty }
  | { k: 'mono'; key: number; text: string; title?: string }
  | { k: 'link'; key: number; text: string; url: string }
  | { k: 'questions'; key: number; questions: Question[]; id?: string }
  | { k: 'help'; key: number; rows: [string, string][]; keys: [string, string][] };

export type Question = { question: string; options: string[] };

/** The questions of an `ask` call (the kernel's tool, `ask` or `<server>__ask`), or null for another call. */
export function askOf(c: Block): Question[] | null {
  if ((c.name ?? '').split('__').pop() !== 'ask') return null;
  const qs = (c.arguments as { questions?: unknown } | undefined)?.questions;
  if (!Array.isArray(qs)) return null;
  const out = qs
    .filter((q): q is { question: string; options?: unknown } => typeof q?.question === 'string')
    .map((q) => ({ question: clean(q.question), options: Array.isArray(q.options) ? q.options.filter((o): o is string => typeof o === 'string').map(clean) : [] }));
  return out.length ? out : null;
}

/** Whether the conversation since the owner's latest prompt already shows these questions (the
 *  live `questions` event repeats the `ask` call the message carried). */
export function asked(list: Entry[], qs: Question[]): boolean {
  for (let i = list.length - 1; i >= 0; i--) {
    const e = list[i];
    if (e.k === 'user' && !e.kernel) return false;
    if (e.k === 'questions' && e.questions[0]?.question === qs[0]?.question) return true;
  }
  return false;
}

/** What a running MCP tool call reports (live `mcp_progress` and `mcp_task` events, never on the tape):
 *  its progress (`progress` of `total`, a `message`) and, when the server made it a task, the task's state. */
export interface Gauge {
  server: string;
  tool: string;
  progress?: number;
  total?: number;
  message?: string;
  task?: { id: string; status: string; message?: string };
}

type McpEvent =
  | { type: 'mcp_progress'; server: string; tool: string; progress: number; total?: number; message?: string }
  | { type: 'mcp_task'; server: string; tool: string; task_id: string; status: string; message?: string };

const num = (v: unknown) => (typeof v === 'number' && Number.isFinite(v) ? v : undefined);

/** The gauges after a live MCP event: the call's own is updated, or added. Texts are cleaned (they come from a server). */
export function gaugeAfter(list: Gauge[], e: McpEvent): Gauge[] {
  if (typeof e.server !== 'string' || typeof e.tool !== 'string') return list;
  const at = list.findIndex((g) => g.server === e.server && g.tool === e.tool);
  const g: Gauge = at >= 0 ? { ...list[at] } : { server: e.server, tool: e.tool };
  if (e.type === 'mcp_progress') {
    g.progress = num(e.progress);
    g.total = num(e.total);
    g.message = typeof e.message === 'string' ? clean(e.message) : undefined;
  } else {
    g.task = { id: String(e.task_id), status: clean(String(e.status)), ...(typeof e.message === 'string' ? { message: clean(e.message) } : {}) };
  }
  return at >= 0 ? list.map((x, i) => (i === at ? g : x)) : [...list, g];
}

/** Whether a tool call named `name` (`<server>__<tool>`, or the engine's own prefix before that) is this gauge's call. */
export const gaugeOf = (g: Gauge, name: string) => name === g.tool || name.endsWith(`__${g.tool}`);

/** A gauge as a line: the message, then `3 of 10` or a percentage; and its task state. */
export function gaugeText(g: Gauge): { text: string; pct: number | null; task: string } {
  const pct = g.progress !== undefined && g.total ? Math.max(0, Math.min(100, (g.progress / g.total) * 100)) : null;
  const count = g.progress === undefined ? '' : g.total ? `${g.progress} of ${g.total}` : String(g.progress);
  const task = g.task ? `task ${g.task.status.replace(/_/g, ' ')}${g.task.message ? `: ${g.task.message}` : ''}` : '';
  return { text: [g.message, count].filter(Boolean).join(' · '), pct, task };
}

/** An entry without its key (the list adds one). */
export type New = Entry extends infer E ? (E extends { key: number } ? Omit<E, 'key'> : never) : never;

let next = 1;
export const keyed = (e: New): Entry => ({ ...e, key: next++ }) as Entry;

/** Invisible format characters that can hide or reorder text (bidi controls, zero-width), and control characters. */
// eslint-disable-next-line no-control-regex
const HIDDEN = /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f؜​‎‏‪-‮⁠-⁤⁦-⁩﻿]/g;
export const clean = (s: string) => s.replace(HIDDEN, '');

export function textOf(content: Message['content']): string {
  if (typeof content === 'string') return content;
  return (content ?? []).filter((b) => b.type === 'text' && typeof b.text === 'string').map((b) => b.text).join('\n');
}

export function assistantText(m: Message): string {
  if (typeof m.content === 'string') return m.content;
  return (m.content ?? []).filter((b) => b.type === 'text').map((b) => b.text ?? '').join('');
}

export function toolCalls(m: Message): Block[] {
  return typeof m.content === 'string' ? [] : (m.content ?? []).filter((b) => b.type === 'toolCall');
}

export function resultOf(m: Message): Result {
  const lines = clean(textOf(m.content)).split('\n').filter((l) => l.trim() !== '');
  const ui = m.isError === true ? null : appCardOf(m.ui);
  return { lines, error: m.isError === true, ...(ui ? { ui } : {}) };
}

/** The MCP App on a tool-result message, if it is well formed: a plugin's own `ui://<plugin>/…`, or a
 * connector's `ui://…` (the kernel only draws the one its tool declares, and only reads that one). */
export function appCardOf(v: unknown): AppCard | null {
  const c = v as Partial<AppCard> | null | undefined;
  if (!c || typeof c !== 'object') return null;
  const { plugin, server, tool, uri, result } = c;
  if (typeof tool !== 'string' || typeof uri !== 'string' || uri.length > 512) return null;
  const name = typeof plugin === 'string' ? plugin : server;
  if (typeof name !== 'string' || (plugin !== undefined) === (server !== undefined)) return null;
  if (typeof plugin === 'string' ? !uri.startsWith(`ui://${plugin}/`) : !uri.startsWith('ui://') || !/^[A-Za-z0-9_-]{1,40}$/.test(name)) return null;
  if (!result || typeof result !== 'object' || Array.isArray(result)) return null;
  const args = c.arguments && typeof c.arguments === 'object' && !Array.isArray(c.arguments) ? c.arguments : {};
  return { ...(typeof plugin === 'string' ? { plugin } : { server: name }), tool, uri, arguments: args, result: result as ToolResult };
}

/** Tokens of one model call (cache reads and writes included). */
export const usageTotal = (u: Message['usage']) => (u?.input ?? 0) + (u?.output ?? 0) + (u?.cacheRead ?? 0) + (u?.cacheWrite ?? 0);
/** Tokens of a whole turn, from the kernel's record of it. */
export const recordTotal = (r: TurnRecord | undefined) => (r?.input_tokens ?? 0) + (r?.output_tokens ?? 0) + (r?.cache_read ?? 0) + (r?.cache_write ?? 0);

export function fmtTokens(n: number): string {
  if (n >= 10_000) return `${Math.floor(n / 1000)}k`;
  if (n >= 1000) return `${(n / 1000).toFixed(1)}k`;
  return String(n);
}

/** Fold a tool call or result into a trailing Work run; anything else is added as is. */
export function absorb(list: Entry[], e: New) {
  const last = list[list.length - 1];
  if (e.k === 'work') {
    if (last?.k === 'work') last.steps.push(...e.steps);
    else list.push(keyed(e));
    return;
  }
  if (e.k === 'result' && e.id) {
    // An `ask` call's result: its card stands for it, unless the call failed (then the error shows instead).
    const at = list.findIndex((w) => w.k === 'questions' && w.id === e.id);
    if (at >= 0) {
      if (!e.result.error) return;
      list.splice(at, 1);
    }
  }
  if (e.k === 'questions' && asked(list, e.questions)) return;
  if (e.k === 'result') {
    // The run it belongs to: the latest, past questions or notes shown since (not past text or a prompt).
    for (let i = list.length - 1; i >= 0; i--) {
      const w = list[i];
      if (w.k === 'md' || w.k === 'user') break;
      if (w.k !== 'work') continue;
      const step = (e.id && w.steps.find((s) => s.id === e.id && !s.result)) || w.steps.find((s) => !s.result);
      if (step) {
        step.result = e.result;
        return;
      }
      break;
    }
  }
  list.push(keyed(e));
}

/** A stored message as entries (its tool calls as Work steps). */
export function messageEntries(m: Message, opts: { aborting?: boolean; streamed?: string } = {}): New[] {
  if (m.role === 'user') return [{ k: 'user', text: clean(textOf(m.content)), kernel: m.kernel === true }];
  if (m.role === 'toolResult') return [{ k: 'result', result: resultOf(m), id: m.toolCallId }];
  if (m.role !== 'assistant') return [];
  const out: New[] = [];
  const full = clean(assistantText(m));
  const text = full.trim() ? full : (opts.streamed ?? '');
  if (text.trim()) out.push({ k: 'md', text });
  for (const c of toolCalls(m)) {
    // An `ask` call is its question card, so a session opened (or reloaded) after it still shows it.
    const qs = askOf(c);
    if (qs) out.push({ k: 'questions', questions: qs, id: c.id });
    else out.push({ k: 'work', steps: [{ name: c.name ?? '', args: c.arguments ?? {}, id: c.id }], open: null });
  }
  if (m.stopReason === 'error' && !opts.aborting) out.push({ k: 'line', text: clean(m.errorMessage ?? 'error'), sty: 'err' });
  return out;
}

export function build(messages: Message[]): Entry[] {
  const list: Entry[] = [];
  for (const m of messages) for (const e of messageEntries(m)) absorb(list, e);
  return list;
}

/** Whether `m` is the kernel's echo of prompt `p` (an owner's message with the same text). */
export const echoes = (m: Message, p: string) => m.role === 'user' && m.kernel !== true && textOf(m.content).trim() === p.trim();

// ---- prompt history (localStorage, ≤1000) ----

const HIST = 'zen.chat.history';
export function loadHistory(): string[] {
  try {
    const h = JSON.parse(localStorage.getItem(HIST) ?? '[]');
    return Array.isArray(h) ? h.filter((x) => typeof x === 'string') : [];
  } catch {
    return [];
  }
}
export function saveHistory(text: string) {
  const h = loadHistory();
  if (h[h.length - 1] !== text) h.push(text);
  try {
    localStorage.setItem(HIST, JSON.stringify(h.slice(-1000)));
  } catch {}
}

// ---- unsent text, per session ('new' for a chat not started), kept across tabs, sessions and reloads ----

const DRAFTS = 'zen.drafts';
/** The most drafts kept: the oldest go first. */
const DRAFTS_MAX = 50;

function drafts(): Record<string, string> {
  try {
    const d = JSON.parse(localStorage.getItem(DRAFTS) ?? '{}');
    return d && typeof d === 'object' && !Array.isArray(d) ? d : {};
  } catch {
    return {};
  }
}
/** The text the owner typed in session `key` and didn't send ('' when none). */
export function loadDraft(key: string): string {
  const t = drafts()[key];
  return typeof t === 'string' ? t : '';
}
/** Keep (or, when blank, forget) session `key`'s unsent text; the latest kept moves last. */
export function saveDraft(key: string, text: string) {
  const d = drafts();
  if (d[key] === text || (!text.trim() && !(key in d))) return;
  delete d[key];
  if (text.trim()) d[key] = text;
  const keys = Object.keys(d);
  for (const k of keys.slice(0, Math.max(0, keys.length - DRAFTS_MAX))) delete d[k];
  try {
    localStorage.setItem(DRAFTS, JSON.stringify(d));
  } catch {}
}

// ---- the first prompt of a new chat, handed to the chat re-created with the session's id ----

export interface Handoff {
  id: string;
  text: string;
  message: Record<string, unknown>;
}
let handoff: Handoff | null = null;
export function handOver(h: Handoff) {
  handoff = h;
}
/** The pending first prompt for session `id`, once. */
export function takeHandoff(id: string): Handoff | null {
  if (handoff?.id !== id) return null;
  const h = handoff;
  handoff = null;
  return h;
}

/** How a session can end (`/archive [outcome] [1-10] [note]`); `-` archives without saying. */
export const OUTCOMES: [string, string][] = [
  ['done', 'the job is done'],
  ['partial', 'part done: continue in a new session with a handoff'],
  ['not-done', 'not done: stop here'],
  ['-', 'just archive'],
];

/**
 * `/archive`'s arguments as the shared command table reads them (zen-client commands.rs): `[outcome]
 * [1-10] [note]`, where a bare whole number right after the outcome (or first) is the rating. Null
 * when the shape is wrong: an unknown word first, 0 or 11+ as the number, a note with neither.
 */
export function parseArchive(arg: string): { outcome: string | null; rating: number | null; note: string } | null {
  let rest = arg.trim();
  const take = () => {
    const m = /^(\S*)\s*([\s\S]*)$/.exec(rest)!;
    return [m[1], m[2]] as const;
  };
  let outcome: string | null = null;
  const [first, afterFirst] = take();
  if (OUTCOMES.some(([v]) => v === first.toLowerCase() && v !== '-')) {
    outcome = first.toLowerCase();
    rest = afterFirst;
  }
  let rating: number | null = null;
  const [next, afterNext] = take();
  if (/^[0-9]+$/.test(next)) {
    const n = Number(next);
    if (n < 1 || n > 10) return null;
    rating = n;
    rest = afterNext;
  }
  const note = rest.trim();
  if (!outcome && rating === null && note) return null;
  return { outcome, rating, note };
}

export const KEYS: [string, string][] = [
  ['enter', 'send'],
  ['shift+enter', 'new line (also alt+enter, ctrl+enter)'],
  ['esc', 'interrupt zenbot; with a /command, clear it; on an empty input, back to the board'],
  ['tab', 'take the suggested next prompt (grey); in the / menu, complete the command'],
  ['↑ ↓', 'previous prompts (at the first/last line); in the / menu, choose a command'],
  ['ctrl+c', 'interrupt zenbot (when nothing is selected); otherwise copy'],
  ['ctrl+o', 'show or fold the steps of every tool run (a click folds one)'],
  ['ctrl+b', 'open or close the side panel; shift+tab moves the keys between chat and panel'],
  ['PgUp/PgDn', 'scroll the conversation'],
];
