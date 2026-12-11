// Where the VM browser lives, shared by its process (`browser-launch.ts`) and its stream
// (`browser.ts`): the DevTools port (loopback only, outside Preview's 3000–9999) and the folder with
// its private profile and the Favorites / To-read lists, and the folder its downloads land in
// (`~/Downloads`). Settings for tests and odd machines.

import os from 'node:os';
import path from 'node:path';

export const CDP_PORT = Number(process.env.ZEN_BROWSER_PORT ?? 19222);
export const DIR = process.env.ZEN_BROWSER_DIR ?? path.join(process.env.ZEN_WEB_HOME ?? os.homedir(), '.zenbot/browser');
export const DOWNLOADS = path.resolve(process.env.ZEN_BROWSER_DOWNLOADS ?? path.join(process.env.ZEN_WEB_HOME ?? os.homedir(), 'Downloads'));
