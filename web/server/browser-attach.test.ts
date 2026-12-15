import { afterAll, describe, expect, it } from 'vitest';
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';

// A scratch home, set before home.ts reads it.
const root = mkdtempSync(path.join(tmpdir(), 'zen-attach-'));
const home = path.join(root, 'home');
process.env.ZEN_WEB_HOME = home;
process.env.ZEN_WEB_ROOT = path.join(home, '.zenbot', 'global');
const { attachPaths } = await import('./browser.ts');

const a = path.join(home, 'Downloads', 'a.txt'), b = path.join(home, 'inbox', '2026-12-11', 'b.txt');
mkdirSync(path.dirname(a), { recursive: true });
mkdirSync(path.dirname(b), { recursive: true });
mkdirSync(path.join(home, '.zenbot', 'browser', 'profile'), { recursive: true });
mkdirSync(path.join(home, '.ssh'));
writeFileSync(a, 'a');
writeFileSync(b, 'b');
writeFileSync(path.join(home, '.zenbot', 'token'), 'secret');
writeFileSync(path.join(home, '.zenbot', 'browser', 'profile', 'Cookies'), 'secret');
writeFileSync(path.join(home, '.ssh', 'id_rsa'), 'secret');
writeFileSync(path.join(home, '.env'), 'secret');
writeFileSync(path.join(root, 'outside.txt'), 'x');
symlinkSync(path.join(root, 'outside.txt'), path.join(home, 'escape'));
symlinkSync(root, path.join(home, 'dirlink'));
symlinkSync(path.join(home, '.zenbot', 'token'), path.join(home, 'token-link'));
symlinkSync(a, path.join(home, 'inside-link'));
afterAll(() => rmSync(root, { recursive: true, force: true }));

describe('files for a page\'s file input', () => {
  it('takes regular files anywhere in home, symlinks inside home followed', async () => {
    expect(await attachPaths([a])).toEqual([a]);
    expect(await attachPaths([a, b])).toEqual([a, b]);
    expect(await attachPaths([path.join(home, 'inside-link')])).toEqual([a]);
  });
  it('refuses a directory, a missing file, a file outside home and escapes through symlinks', async () => {
    for (const bad of [[path.join(home, 'Downloads')], [home], [path.join(home, 'nope')], ['/etc/hostname'], ['/etc/passwd'],
      [path.join(home, 'escape')], [path.join(home, 'dirlink', 'outside.txt')], [path.join(home, 'Downloads', '..', '..', 'outside.txt')]])
      expect(await attachPaths(bad), JSON.stringify(bad)).toBeNull();
  });
  it('refuses secrets, also through a symlink', async () => {
    for (const bad of [[path.join(home, '.zenbot', 'token')], [path.join(home, '.zenbot', 'browser', 'profile', 'Cookies')], [path.join(home, '.ssh', 'id_rsa')],
      [path.join(home, '.env')], [path.join(home, 'token-link')], [a, path.join(home, '.zenbot', 'token')]])
      expect(await attachPaths(bad), JSON.stringify(bad)).toBeNull();
  });
  it('refuses what is not a list of absolute paths', async () => {
    for (const bad of [['a.txt'], ['~/Downloads/a.txt'], [5], [a, 5], [], 'x', null, undefined, { 0: a }, [a + '\0'], ['\0']])
      expect(await attachPaths(bad), JSON.stringify(bad)).toBeNull();
  });
  it('bounds the count', async () => {
    expect(await attachPaths([a, b], 1)).toBeNull();
    expect(await attachPaths([a], 1)).toEqual([a]);
    expect(await attachPaths(Array(21).fill(a))).toBeNull();
    expect(await attachPaths(Array(20).fill(a))).toHaveLength(20);
  });
});
