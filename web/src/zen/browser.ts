// The Browser tab's pure parts: reading a frame from the stream, the modifier bits and the address
// shown or shared. The socket and the input are in views/Browser.svelte; the server side is server/browser.ts.

export type FrameHead = { n: number; w: number; h: number };

/** A binary message from `/browser/ws`: 4-byte header length, a JSON header, then the JPEG. */
export function decodeFrame(buf: ArrayBuffer): { head: FrameHead; jpeg: Uint8Array } | null {
  if (buf.byteLength < 8) return null;
  const len = new DataView(buf).getUint32(0);
  if (len < 2 || 4 + len > buf.byteLength) return null;
  try {
    const h = JSON.parse(new TextDecoder().decode(new Uint8Array(buf, 4, len))) as Partial<FrameHead>;
    if (typeof h.n !== 'number' || !(typeof h.w === 'number' && h.w > 0) || !(typeof h.h === 'number' && h.h > 0)) return null;
    return { head: { n: h.n, w: h.w, h: h.h }, jpeg: new Uint8Array(buf, 4 + len) };
  } catch {
    return null;
  }
}

/** Modifier bits as the server and the DevTools protocol have them: Alt 1, Ctrl 2, Meta 4, Shift 8. */
export const modsOf = (e: { altKey: boolean; ctrlKey: boolean; metaKey: boolean; shiftKey: boolean }) =>
  (e.altKey ? 1 : 0) | (e.ctrlKey ? 2 : 0) | (e.metaKey ? 4 : 0) | (e.shiftKey ? 8 : 0);

/** Keys that are only a modifier: the page hears them as the modifiers on the next key. */
export const MODIFIER_KEYS = new Set(['Shift', 'Control', 'Alt', 'Meta', 'AltGraph', 'CapsLock', 'Dead', 'Process', 'Unidentified']);

/** The address bar's text for a page: nothing for a blank one. */
export const shown = (url: string) => (url === 'about:blank' ? '' : url);

/** Metadata only. Strip URL secrets and omit the title if it could echo the stripped parts. */
export function discussContext(raw: string, title: string): string | null {
  if (!/^https?:\/\//i.test(raw)) return null;
  try {
    const url = new URL(raw);
    const redacted = url.username || url.password || url.search || url.hash;
    url.username = url.password = url.search = url.hash = '';
    if (url.href.length > 2000) return null;
    const label = redacted ? '' : title.replace(/[\p{Cc}\p{Cf}\p{Z}]+/gu, ' ').trim().slice(0, 300);
    return label ? `Title: ${label}\nURL: ${url.href}` : `URL: ${url.href}`;
  } catch {
    return null;
  }
}

/** A wheel event's distance in pixels (lines and pages scaled). */
export const wheelPixels = (delta: number, mode: number, page: number) => delta * (mode === 1 ? 40 : mode === 2 ? page : 1);
