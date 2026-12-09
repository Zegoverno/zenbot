// Both Browser modes feed the original Preview chat chip and share its #1, #2… sequence.
import { app, notice } from './app.svelte.ts';
import { contexts, keepContext, chat } from './plugins.svelte.ts';
import { upload } from './api.ts';
import { pinsText, where, type Pin } from './preview.ts';

const NAME = 'Preview (zen)';
const MAX_PINS = 8;
const pending = new Map<string, { origin: string; mixed: boolean; pins: Pin[] }>();

export function savePinImage(image: string, filename: string) {
  const bytes = Uint8Array.from(atob(image.split(',')[1]), (ch) => ch.charCodeAt(0));
  return upload(new File([bytes as BlobPart], filename, { type: 'image/png' }), () => {}).done;
}

export function addBrowserPin(pin: Pin, origin: string, save?: () => Promise<void>) {
  const sid = app.session;
  if (!sid) return notice('Open a chat to send what you point at');
  const entry = (contexts[sid]?.[NAME] && pending.get(sid)) || { origin, mixed: false, pins: [] as Pin[] };
  if (entry.pins.length >= MAX_PINS) return notice(`${MAX_PINS} pins at most: send these first`);
  entry.mixed ||= entry.origin !== origin;
  entry.pins.push(pin);
  pending.set(sid, entry);
  const show = () => {
    const images = entry.pins.filter((p) => p.image).map((p) => ({ mimeType: 'image/png', data: p.image!.split(',')[1], ...p.saved }));
    keepContext(sid, NAME, pinsText(entry.mixed ? null : entry.origin, entry.pins), images);
  };
  show();
  if (save) void Promise.resolve().then(save).catch(() => {
    pin.image = null;
    pin.saved = undefined;
    notice('Could not save the screenshot; the element details are still attached.');
  }).finally(() => {
    if (pending.get(sid) === entry && contexts[sid]?.[NAME]) show();
  });
  notice(`#${entry.pins.length} ${pin.tag}${pin.source ? ` · ${where(pin.source)}` : ''}: ${app.narrow ? 'back to the chat to write your comment' : 'write your comment'}`, 3000);
  if (!app.narrow) chat.focus?.();
}
