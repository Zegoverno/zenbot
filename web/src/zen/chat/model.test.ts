import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { parseArchive } from './model.ts';
import * as M from './model.ts';

// The same cases as zen-client's commands.rs: the web reads /archive as the other clients do.
describe('parseArchive', () => {
  it('reads [outcome] [rating] [note]', () => {
    expect(parseArchive('')).toEqual({ outcome: null, rating: null, note: '' });
    expect(parseArchive('Partial tests still red')).toEqual({ outcome: 'partial', rating: null, note: 'tests still red' });
    expect(parseArchive('done 8')).toEqual({ outcome: 'done', rating: 8, note: '' });
    expect(parseArchive('done 10 shipped it')).toEqual({ outcome: 'done', rating: 10, note: 'shipped it' });
    expect(parseArchive('not-done 1')).toEqual({ outcome: 'not-done', rating: 1, note: '' });
    expect(parseArchive('7')).toEqual({ outcome: null, rating: 7, note: '' });
    expect(parseArchive('done 5 files changed')).toEqual({ outcome: 'done', rating: 5, note: 'files changed' });
  });
  it('takes a number later, or a decimal, as the note', () => {
    expect(parseArchive('done tests 7 pass')).toEqual({ outcome: 'done', rating: null, note: 'tests 7 pass' });
    expect(parseArchive('done 7.5')).toEqual({ outcome: 'done', rating: null, note: '7.5' });
  });
  it('refuses the wrong shapes', () => {
    for (const bad of ['maybe', 'done 0', 'done 11', '99 note', '0', 'done 300', 'a note without outcome', '-']) expect(parseArchive(bad), bad).toBeNull();
  });
});

describe('drafts', () => {
  const store = new Map<string, string>();
  beforeEach(() => {
    store.clear();
    vi.stubGlobal('localStorage', { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => void store.set(k, v) });
  });
  afterEach(() => vi.unstubAllGlobals());

  it('keeps unsent text per session and forgets a blank one', () => {
    M.saveDraft('s1', 'half a thought');
    M.saveDraft('new', 'a new chat');
    expect(M.loadDraft('s1')).toBe('half a thought');
    expect(M.loadDraft('new')).toBe('a new chat');
    expect(M.loadDraft('s2')).toBe('');
    M.saveDraft('s1', '  ');
    expect(M.loadDraft('s1')).toBe('');
    expect(JSON.parse(store.get('zen.drafts')!)).toEqual({ new: 'a new chat' });
  });

  it('keeps the 50 latest', () => {
    for (let i = 0; i < 55; i++) M.saveDraft(`s${i}`, `t${i}`);
    M.saveDraft('s5', 'touched');
    const kept = Object.keys(JSON.parse(store.get('zen.drafts')!));
    expect(kept.length).toBe(50);
    expect(kept.at(-1)).toBe('s5');
    expect(M.loadDraft('s4')).toBe('');
    expect(M.loadDraft('s54')).toBe('t54');
  });

  it('survives a broken store', () => {
    store.set('zen.drafts', '[not json');
    expect(M.loadDraft('s1')).toBe('');
    M.saveDraft('s1', 'x');
    expect(M.loadDraft('s1')).toBe('x');
  });
});

describe('an agent tool result with an MCP App', () => {
  const ui = { plugin: 'fit', tool: 'today', uri: 'ui://fit/app', arguments: { date: '2026-12-07' }, result: { structuredContent: { a: 1 } } };
  const message = (extra: object) => ({ role: 'toolResult' as const, seq: 3, toolCallId: 'c1', content: [{ type: 'text', text: 'board' }], ...extra });
  it('keeps a well-formed app on the result, and only the plugin\'s own ui://', () => {
    expect(M.resultOf(message({ ui })).ui).toEqual(ui);
    expect(M.resultOf(message({})).ui).toBeUndefined();
    for (const bad of [{ ...ui, uri: 'ui://other/app' }, { ...ui, uri: 'https://x.test/app' }, { ...ui, result: null }, { ...ui, plugin: 3 }, 'x', null]) {
      expect(M.resultOf(message({ ui: bad })).ui, JSON.stringify(bad)).toBeUndefined();
    }
  });
  it('keeps a connector\'s app: any ui://, named by its server and never also a plugin', () => {
    const remote = { server: 'weather', tool: 'forecast', uri: 'ui://weather/app.html', arguments: {}, result: { structuredContent: { a: 1 } } };
    expect(M.resultOf(message({ ui: remote })).ui).toEqual(remote);
    for (const bad of [{ ...remote, uri: 'https://x.test/app' }, { ...remote, server: '../x' }, { ...remote, server: 3 }, { ...remote, plugin: 'fit' }, { ...remote, uri: 'ui://' + 'a'.repeat(600) }]) {
      expect(M.resultOf(message({ ui: bad })).ui, JSON.stringify(bad)).toBeUndefined();
    }
  });
  it('shows no app for a failed call', () => {
    expect(M.resultOf(message({ ui, isError: true })).ui).toBeUndefined();
  });
});

describe('MCP gauges', () => {
  it('follows a call\'s progress and task, and tells the call it belongs to', () => {
    let l: M.Gauge[] = [];
    l = M.gaugeAfter(l, { type: 'mcp_progress', server: 'weather', tool: 'forecast', progress: 3, total: 10, message: 'Fetching' });
    l = M.gaugeAfter(l, { type: 'mcp_task', server: 'weather', tool: 'forecast', task_id: 't1', status: 'input_required' });
    l = M.gaugeAfter(l, { type: 'mcp_progress', server: 'weather', tool: 'forecast', progress: 4, total: 10 });
    expect(l).toHaveLength(1);
    expect(M.gaugeText(l[0])).toEqual({ text: '4 of 10', pct: 40, task: 'task input required' });
    expect(M.gaugeOf(l[0], 'weather__forecast')).toBe(true);
    expect(M.gaugeOf(l[0], 'mcp__weather__forecast')).toBe(true);
    expect(M.gaugeOf(l[0], 'weather__other')).toBe(false);
  });
  it('shows no percentage without a total', () => {
    const l = M.gaugeAfter([], { type: 'mcp_progress', server: 's', tool: 't', progress: 7 });
    expect(M.gaugeText(l[0])).toEqual({ text: '7', pct: null, task: '' });
  });
});
