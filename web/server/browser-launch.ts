// The VM browser's process: one persistent Chromium (the user unit `zen-browser`, installed by
// scripts/web-install.sh) that the Browser tab streams (`browser.ts`) and the agent drives through
// Playwright's MCP (`--cdp-endpoint`, see README.md). This file only starts it and stays in front
// of it, so systemd restarts it when it dies: `node server/browser-launch.ts`.
//
// - Playwright's full Chromium (`findChromium`, the headless shell can't keep a profile), in the new
//   headless mode, with a normal desktop Chrome user agent (headless says "HeadlessChrome", which
//   sites turn away).
// - The DevTools port is on loopback only (`CDP_PORT`, 19222, outside Preview's range) and is never
//   given to the gateway: whoever reaches it controls the browser, signed-in sites included.
// - The profile (`~/.zenbot/browser/profile`, 0700) keeps the owner's logins between restarts; it
//   is private like the token (Files never shows it).

import { spawn, spawnSync } from 'node:child_process';
import { chmodSync, mkdirSync } from 'node:fs';
import path from 'node:path';
import { CDP_PORT, DIR } from './browser-config.ts';
import { findChromium } from './shot.ts';

/** `Chrome/<major>.0.0.0` on a Linux desktop, from `chrome --version` ("Chromium 147.0.7727.15"). */
export function userAgent(version: string): string {
  const major = /(\d+)\.\d+\.\d+\.\d+/.exec(version)?.[1] ?? '130';
  return `Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/${major}.0.0.0 Safari/537.36`;
}

export function chromeArgs(profile: string, port: number, ua: string, env = process.env): string[] {
  return [
    '--headless=new', '--remote-debugging-address=127.0.0.1', `--remote-debugging-port=${port}`,
    `--user-data-dir=${profile}`, `--user-agent=${ua}`, '--window-size=1280,800',
    '--no-first-run', '--no-default-browser-check', '--disable-gpu', '--mute-audio', '--password-store=basic',
    '--disable-search-engine-choice-screen', '--disable-features=Translate',
    ...(env.ZEN_BROWSER_NO_SANDBOX === '1' ? ['--no-sandbox'] : []),
    'about:blank',
  ];
}

async function main() {
  const chrome = process.env.ZEN_BROWSER_EXECUTABLE || await findChromium(process.env, undefined, true);
  if (!chrome) throw new Error('no Chromium on this machine (npx playwright install chromium)');
  const profile = path.join(DIR, 'profile');
  mkdirSync(profile, { recursive: true, mode: 0o700 });
  chmodSync(DIR, 0o700);
  chmodSync(profile, 0o700);
  const version = spawnSync(chrome, ['--version'], { encoding: 'utf8' }).stdout ?? '';
  const proc = spawn(chrome, chromeArgs(profile, CDP_PORT, userAgent(version)), { stdio: 'inherit' });
  for (const sig of ['SIGTERM', 'SIGINT'] as const) process.on(sig, () => proc.kill(sig));
  proc.on('error', (e) => { console.error(e); process.exit(1); });
  proc.on('exit', (code, sig) => process.exit(code ?? (sig ? 1 : 0)));
}

if (import.meta.main) main().catch((e) => { console.error(String(e instanceof Error ? e.message : e)); process.exit(1); });
