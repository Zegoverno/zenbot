import { describe, expect, it } from 'vitest';
import { mkdirSync, mkdtempSync, readFileSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import os from 'node:os';
import { promises as fsp } from 'node:fs';
import path from 'node:path';
import { changeAgentIds, changeLists, isAgentUrl, placeDownload, keyParams, mergeAgentIds, mouseParams, readAgentIds, readLists, resolveUrl, shownPath, splitTargets } from './browser.ts';
import { acceptKey, frame, parse } from './websocket.ts';

describe('the address bar', () => {
  it('opens addresses, localhost and searches, and nothing else', () => {
    expect(resolveUrl('example.com')).toBe('https://example.com/');
    expect(resolveUrl('  https://example.com/a?b=1 ')).toBe('https://example.com/a?b=1');
    expect(resolveUrl('docs.rs/serde')).toBe('https://docs.rs/serde');
    expect(resolveUrl('localhost:5173')).toBe('http://localhost:5173/');
    expect(resolveUrl('localhost:5173/app?x=1')).toBe('http://localhost:5173/app?x=1');
    expect(resolveUrl('127.0.0.1:3000')).toBe('http://127.0.0.1:3000/');
    expect(resolveUrl('godot.local:8060')).toBe('http://godot.local:8060/');
    expect(resolveUrl('about:blank')).toBe('about:blank');
    expect(resolveUrl('what is a FIDC')).toBe('https://duckduckgo.com/?q=what+is+a+FIDC');
    expect(resolveUrl('fidc')).toBe('https://duckduckgo.com/?q=fidc');
    expect(resolveUrl('a.b c')).toBe('https://duckduckgo.com/?q=a.b+c');
    for (const bad of ['javascript:alert(1)', 'file:///etc/passwd', 'data:text/html,x', 'chrome://settings', 'view-source:https://a.b', 'ftp://a.b/', '', '   ', 'a\nb.com', 7, null]) {
      expect(resolveUrl(bad as string), String(bad)).toBeNull();
    }
  });
});

describe('the lists', () => {
  it('add, dedupe, remove and keep to disk; only web addresses', async () => {
    const dir = mkdtempSync(path.join(tmpdir(), 'zen-lists-'));
    expect(await readLists(dir)).toEqual({ favorites: [], toread: [] });
    await changeLists({ list: 'favorites', action: 'add', url: 'https://example.com/', title: ' Example\n Domain ' }, dir);
    await changeLists({ list: 'favorites', action: 'add', url: 'https://example.com/', title: 'Example' }, dir);
    const l = await changeLists({ list: 'toread', action: 'add', url: 'https://a.example/x', title: 'A' }, dir);
    expect(l.favorites).toHaveLength(1);
    expect(l.favorites[0]).toMatchObject({ url: 'https://example.com/', title: 'Example' });
    expect(l.toread[0].added).toMatch(/^\d{4}-\d\d-\d\dT/);
    expect(JSON.parse(readFileSync(path.join(dir, 'lists.json'), 'utf8')).toread[0].url).toBe('https://a.example/x');
    expect((await changeLists({ list: 'favorites', action: 'remove', url: 'https://example.com/' }, dir)).favorites).toEqual([]);
    expect((await readLists(dir)).toread).toHaveLength(1);
    for (const bad of [{ list: 'x', action: 'add', url: 'https://a.b/' }, { list: 'toread', action: 'add', url: 'javascript:1' }, { list: 'toread', action: 'drop', url: 'https://a.b/' }, null]) {
      expect(() => changeLists(bad, dir)).toThrow();
    }
  });
});

describe('input', () => {
  it('types printable keys, raw-presses the rest, and gives editing chords their command', () => {
    expect(keyParams({ kind: 'down', key: 'a', code: 'KeyA', mods: 0 })).toEqual([{ type: 'keyDown', key: 'a', code: 'KeyA', windowsVirtualKeyCode: 65, modifiers: 0, text: 'a', unmodifiedText: 'a' }]);
    expect(keyParams({ kind: 'down', key: 'Enter', code: 'Enter' })[0]).toMatchObject({ type: 'keyDown', text: '\r', windowsVirtualKeyCode: 13 });
    expect(keyParams({ kind: 'down', key: 'ArrowDown', code: 'ArrowDown' })[0]).toMatchObject({ type: 'rawKeyDown', windowsVirtualKeyCode: 40 });
    expect(keyParams({ kind: 'down', key: 'a', code: 'KeyA', mods: 2 })[0]).toMatchObject({ type: 'rawKeyDown', commands: ['selectAll'] });
    expect(keyParams({ kind: 'up', key: 'a', code: 'KeyA' })[0]).toMatchObject({ type: 'keyUp' });
    expect(keyParams({ kind: 'down', key: '' })).toEqual([]);
    expect(keyParams({ kind: 'sideways', key: 'a' })).toEqual([]);
  });
  it('bounds the mouse', () => {
    expect(mouseParams({ type: 'mouse', kind: 'down', x: 10, y: 20, button: 0, buttons: 1, clicks: 2 })).toMatchObject({ type: 'mousePressed', button: 'none', clickCount: 2 });
    expect(mouseParams({ type: 'mouse', kind: 'down', x: 10, y: 20, button: 1, buttons: 1 })).toMatchObject({ button: 'left' });
    expect(mouseParams({ type: 'wheel', x: 1, y: 2, dx: 0, dy: 99999 })).toMatchObject({ type: 'mouseWheel', deltaY: 5000 });
    expect(mouseParams({ type: 'mouse', kind: 'move', x: 'a', y: 2 })).toBeNull();
    expect(mouseParams({ type: 'mouse', kind: 'fly', x: 1, y: 2 })).toBeNull();
  });
});

describe('the socket', () => {
  it('answers the handshake and reads masked frames', () => {
    expect(acceptKey('dGhlIHNhbXBsZSBub25jZQ==')).toBe('s3pPLMBiTxaQ9kYGzzhZRbK+xOo=');
    const payload = Buffer.from('{"type":"ack"}');
    const mask = Buffer.from([1, 2, 3, 4]);
    const masked = Buffer.from(payload.map((b, i) => b ^ mask[i & 3]));
    const f = Buffer.concat([Buffer.from([0x81, 0x80 | payload.length]), mask, masked]);
    const p = parse(Buffer.concat([f, Buffer.from([0x81])]))!;
    expect(p).toMatchObject({ fin: true, opcode: 1, used: f.length });
    expect(p.payload.toString()).toBe('{"type":"ack"}');
    expect(parse(f.subarray(0, 5))).toBeNull();
    expect(() => parse(Buffer.from([0x81, 0x02, 1, 2]))).toThrow(/masked/);
  });
  it('frames messages of any size', () => {
    expect(frame(1, Buffer.from('hi'))).toEqual(Buffer.from([0x81, 2, 104, 105]));
    const mid = frame(2, Buffer.alloc(300));
    expect([mid[1], mid.readUInt16BE(2), mid.length]).toEqual([126, 300, 304]);
    const big = frame(2, Buffer.alloc(70000));
    expect([big[1], Number(big.readBigUInt64BE(2)), big.length]).toEqual([127, 70000, 70010]);
  });
});

describe('downloads', () => {
  it('moves a staged download in, never overwriting', async () => {
    const root = await fsp.mkdtemp(path.join(os.tmpdir(), 'zen-dl-'));
    const dir = path.join(root, 'Downloads');
    const stage = async (g: string, body: string) => { await fsp.writeFile(path.join(root, g), body); return path.join(root, g); };
    expect(await placeDownload(await stage('g1', 'one'), 'report.pdf', dir)).toBe(path.join(dir, 'report.pdf'));
    expect(await placeDownload(await stage('g2', 'two'), 'report.pdf', dir)).toBe(path.join(dir, 'report (1).pdf'));
    expect(await fsp.readFile(path.join(dir, 'report.pdf'), 'utf8')).toBe('one');
    expect(await fsp.readFile(path.join(dir, 'report (1).pdf'), 'utf8')).toBe('two');
    await expect(fsp.access(path.join(root, 'g2'))).rejects.toThrow();
    expect(path.dirname(await placeDownload(await stage('g3', 'x'), '../../.ssh/authorized_keys', dir))).toBe(dir);
    expect(await placeDownload(await stage('g4', 'x'), '', dir)).toBe(path.join(dir, 'download'));
    await fsp.rm(root, { recursive: true });
  });
  it('shows a home path with ~', () => {
    expect(shownPath('/h/Downloads/a.pdf', '/h')).toBe('~/Downloads/a.pdf');
    expect(shownPath('/mnt/x/a.pdf', '/h')).toBe('/mnt/x/a.pdf');
  });
});

describe("the agent's hidden pages", () => {
  it('knows the marker by its fragment', () => {
    expect(isAgentUrl('about:blank#zen-agent')).toBe(true);
    expect(isAgentUrl('https://www.linkedin.com/feed/#zen-agent')).toBe(true);
    for (const u of ['about:blank', 'about:blank#zen-agents', 'https://x.com/zen-agent', '', 'not a url', null, 5]) expect(isAgentUrl(u)).toBe(false);
  });
  it('splits the targets: the marker, a saved id, or a page; an opened popup is never hidden', () => {
    const t = (targetId: string, url: string, extra = {}) => ({ targetId, type: 'page', url, title: '', ...extra });
    const { pages, agents } = splitTargets([
      t('a', 'https://example.com/'), t('b', 'about:blank#zen-agent'), t('c', 'https://www.linkedin.com/'), t('d', 'about:blank#zen-agent', { openerId: 'a' }),
      { targetId: 'w', type: 'service_worker', url: 'about:blank#zen-agent' },
    ], ['c', 'gone']);
    expect(pages.map((p) => p.targetId)).toEqual(['a', 'd']);
    expect(agents).toEqual(['b', 'c']);
  });
  it('merges ids: adds and drops against what is on disk, no repeats', () => {
    expect(mergeAgentIds(['a', 'b'], ['b', 'c'], ['a'])).toEqual(['b', 'c']);
    expect(mergeAgentIds([], [], ['x'])).toEqual([]);
    expect(mergeAgentIds(['a', 'b'])).toEqual(['a', 'b']);
    expect(mergeAgentIds(Array.from({ length: 250 }, (_, i) => `i${i}`)).length).toBe(200);
    expect(mergeAgentIds(Array.from({ length: 250 }, (_, i) => `i${i}`)).at(-1)).toBe('i249');
  });
  it('keeps the ids in a small file, changed by read-modify-write; a missing or broken one reads as none', async () => {
    const dir = mkdtempSync(path.join(tmpdir(), 'zen-agents-'));
    expect(await readAgentIds(dir)).toEqual([]);
    await changeAgentIds({ add: ['x', 'y'] }, dir);
    expect(await readAgentIds(dir)).toEqual(['x', 'y']);
    // The agent adds its own id by hand; a later Hub write (another id, a prune) keeps it.
    writeFileSync(path.join(dir, 'agent-pages.json'), '["x","y","mine"]\n');
    await changeAgentIds({ add: ['z'], drop: ['y', 'unknown'] }, dir);
    expect(await readAgentIds(dir)).toEqual(['x', 'mine', 'z']);
    await Promise.all([changeAgentIds({ add: ['p'] }, dir), changeAgentIds({ add: ['q'] }, dir), changeAgentIds({ drop: ['x'] }, dir)]);
    expect(await readAgentIds(dir)).toEqual(['mine', 'z', 'p', 'q']);
    writeFileSync(path.join(dir, 'agent-pages.json'), '{broken');
    expect(await readAgentIds(dir)).toEqual([]);
    await fsp.rm(dir, { recursive: true });
  });
});
