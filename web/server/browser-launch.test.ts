import { describe, expect, it } from 'vitest';
import { chromeArgs, userAgent } from './browser-launch.ts';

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
