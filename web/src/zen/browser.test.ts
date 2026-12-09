import { describe, expect, it } from 'vitest';
import { decodeFrame, discussContext, modsOf, shown, wheelPixels } from './browser.ts';

describe('Discuss page context', () => {
  it('includes the title and HTTP(S) address, with a single-line title', () => {
    expect(discussContext('https://example.com/path', '  A page\n title  ')).toBe('Title: A page title\nURL: https://example.com/path');
  });
  it('strips credentials, query and fragment, and omits titles that could echo them', () => {
    for (const raw of [
      'https://user:password@example.com/path',
      'https://example.com/path?token=secret',
      'http://example.com/path#private',
    ]) {
      expect(discussContext(raw, raw)).toBe('URL: ' + new URL(raw).origin + '/path');
    }
  });
  it('refuses non-web schemes and malformed URLs', () => {
    for (const raw of ['', 'about:blank', 'file:///tmp/page', 'javascript:void(0)', 'https://']) {
      expect(discussContext(raw, 'Test')).toBeNull();
    }
  });
});

const message = (head: object, jpeg: number[]) => {
  const h = new TextEncoder().encode(JSON.stringify(head));
  const out = new Uint8Array(4 + h.length + jpeg.length);
  new DataView(out.buffer).setUint32(0, h.length);
  out.set(h, 4);
  out.set(jpeg, 4 + h.length);
  return out.buffer;
};

describe('the stream', () => {
  it('reads a frame: header, then the JPEG', () => {
    const f = decodeFrame(message({ n: 3, w: 800, h: 500, top: 0 }, [0xff, 0xd8, 1, 2]))!;
    expect(f.head).toEqual({ n: 3, w: 800, h: 500 });
    expect([...f.jpeg]).toEqual([0xff, 0xd8, 1, 2]);
  });
  it('refuses what is not a frame', () => {
    expect(decodeFrame(new ArrayBuffer(3))).toBeNull();
    expect(decodeFrame(message({ n: 1, w: 0, h: 5 }, [1]))).toBeNull();
    const bad = new Uint8Array(12);
    new DataView(bad.buffer).setUint32(0, 900);
    expect(decodeFrame(bad.buffer)).toBeNull();
  });
  it('has the helpers', () => {
    expect(modsOf({ altKey: true, ctrlKey: false, metaKey: false, shiftKey: true })).toBe(9);
    expect(shown('about:blank')).toBe('');
    expect(shown('https://a.b/')).toBe('https://a.b/');
    expect(wheelPixels(3, 1, 800)).toBe(120);
    expect(wheelPixels(1, 2, 800)).toBe(800);
  });
});
