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
// - Downloads land in `~/Downloads` (`DOWNLOADS`, setting ZEN_BROWSER_DOWNLOADS): before Chromium
//   starts, the folder is made and its three download preferences are merged into the profile's
//   `Default/Preferences` (`downloadPrefs`; every other key kept, written atomically, a file that
//   isn't JSON left alone). Chromium itself then never overwrites: a clash becomes `name (1).ext`.

import { spawn, spawnSync } from 'node:child_process';
import { chmodSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { CDP_PORT, DIR, DOWNLOADS } from './browser-config.ts';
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

/**
 * The profile's Preferences text with the download folder set, or null when `text` is not a JSON
 * object (a damaged file is not overwritten). `text` is null for a profile that has none yet.
 */
export function downloadPrefs(text: string | null, dir: string): string | null {
  let prefs: Record<string, any> = {};
  if (text !== null) {
    try {
      const v = JSON.parse(text);
      if (!v || typeof v !== 'object' || Array.isArray(v)) return null;
      prefs = v;
    } catch {
      return null;
    }
  }
  const download = prefs.download && typeof prefs.download === 'object' && !Array.isArray(prefs.download) ? prefs.download : {};
  prefs.download = { ...download, default_directory: dir, prompt_for_download: false, directory_upgrade: true };
  return JSON.stringify(prefs);
}

/** Make the downloads folder and point the profile at it; failures are logged, the browser still starts. */
function setupDownloads(profile: string, dir: string) {
  try {
    mkdirSync(dir, { recursive: true });
    const file = path.join(profile, 'Default', 'Preferences');
    let text: string | null = null;
    try {
      text = readFileSync(file, 'utf8');
    } catch (e: any) {
      if (e?.code !== 'ENOENT') throw e;
    }
    const next = downloadPrefs(text, dir);
    if (next === null) return console.error(`${file} is not JSON: downloads keep Chromium's default folder`);
    mkdirSync(path.dirname(file), { recursive: true, mode: 0o700 });
    const tmp = `${file}.${process.pid}.tmp`;
    writeFileSync(tmp, next, { mode: 0o600 });
    renameSync(tmp, file);
  } catch (e) {
    console.error('could not set the downloads folder:', String(e instanceof Error ? e.message : e));
  }
}

async function main() {
  const chrome = process.env.ZEN_BROWSER_EXECUTABLE || await findChromium(process.env, undefined, true);
  if (!chrome) throw new Error('no Chromium on this machine (npx playwright install chromium)');
  const profile = path.join(DIR, 'profile');
  mkdirSync(profile, { recursive: true, mode: 0o700 });
  chmodSync(DIR, 0o700);
  chmodSync(profile, 0o700);
  setupDownloads(profile, DOWNLOADS);
  const version = spawnSync(chrome, ['--version'], { encoding: 'utf8' }).stdout ?? '';
  const proc = spawn(chrome, chromeArgs(profile, CDP_PORT, userAgent(version)), { stdio: 'inherit' });
  for (const sig of ['SIGTERM', 'SIGINT'] as const) process.on(sig, () => proc.kill(sig));
  proc.on('error', (e) => { console.error(e); process.exit(1); });
  proc.on('exit', (code, sig) => process.exit(code ?? (sig ? 1 : 0)));
}

if (import.meta.main) main().catch((e) => { console.error(String(e instanceof Error ? e.message : e)); process.exit(1); });
