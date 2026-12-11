import { describe, expect, it } from 'vitest';
import { chromeArgs, downloadPrefs, userAgent } from './browser-launch.ts';

describe('the browser process', () => {
  it('has a desktop user agent and keeps DevTools on loopback', () => {
    expect(userAgent('Chromium 147.0.7727.15')).toBe('Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/147.0.0.0 Safari/537.36');
    const args = chromeArgs('/p', 19222, 'UA', {});
    expect(args).toContain('--remote-debugging-address=127.0.0.1');
    expect(args).toContain('--remote-debugging-port=19222');
    expect(args).toContain('--user-data-dir=/p');
    expect(args.join(' ')).not.toMatch(/HeadlessChrome|--no-sandbox/);
    expect(chromeArgs('/p', 1, 'UA', { ZEN_BROWSER_NO_SANDBOX: '1' })).toContain('--no-sandbox');
  });
});

describe('the download preferences', () => {
  const want = { default_directory: '/h/Downloads', prompt_for_download: false, directory_upgrade: true };
  it('creates them for a fresh profile', () => {
    expect(JSON.parse(downloadPrefs(null, '/h/Downloads')!)).toEqual({ download: want });
  });
  it('keeps every other key and the other download keys', () => {
    const old = JSON.stringify({ browser: { x: 1 }, download: { default_directory: '/old', extensions_to_open: 'pdf' } });
    expect(JSON.parse(downloadPrefs(old, '/h/Downloads')!)).toEqual({ browser: { x: 1 }, download: { ...want, extensions_to_open: 'pdf' } });
  });
  it('replaces a download key that is not an object', () => {
    expect(JSON.parse(downloadPrefs('{"download":5}', '/d')!).download.default_directory).toBe('/d');
  });
  it('leaves a damaged or non-object file alone', () => {
    for (const bad of ['{"browser":', '', '[]', 'null', '"x"']) expect(downloadPrefs(bad, '/d')).toBeNull();
  });
});
