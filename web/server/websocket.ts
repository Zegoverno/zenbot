// A small WebSocket server side (RFC 6455) for the one socket zen serves itself, the Browser tab's
// (`browser.ts`): the handshake, masked client frames in, unmasked frames out, ping/pong and close.
// No packages (zen's other sockets, preview.ts and zen.ts, only pass bytes through). Text and
// binary messages up to `MAX_MESSAGE`; a client that breaks the rules is closed with 1002.

import { createHash } from 'node:crypto';
import type { IncomingMessage } from 'node:http';
import type { Duplex } from 'node:stream';

const GUID = '258EAFA5-E914-47DA-95CA-C5AB0DC85B11';
const MAX_MESSAGE = 4 * 1024 * 1024;

export const acceptKey = (key: string) => createHash('sha1').update(key + GUID).digest('base64');

/** One frame's bytes, from the server (never masked). */
export function frame(opcode: number, payload: Buffer): Buffer {
  const n = payload.length;
  const head = n < 126 ? Buffer.from([0x80 | opcode, n]) : n < 65536 ? Buffer.from([0x80 | opcode, 126, n >> 8, n & 255]) : Buffer.concat([Buffer.from([0x80 | opcode, 127]), (() => { const b = Buffer.alloc(8); b.writeBigUInt64BE(BigInt(n)); return b; })()]);
  return Buffer.concat([head, payload]);
}

export type Parsed = { fin: boolean; opcode: number; payload: Buffer; used: number };

/** The first complete client frame in `buf` (unmasked), null when more bytes are needed; throws on a broken one. */
export function parse(buf: Buffer): Parsed | null {
  if (buf.length < 2) return null;
  const fin = (buf[0] & 0x80) !== 0;
  if (buf[0] & 0x70) throw new Error('reserved bits');
  const opcode = buf[0] & 15;
  if (!(buf[1] & 0x80)) throw new Error('client frames are masked');
  let len = buf[1] & 127;
  let at = 2;
  if (len === 126) {
    if (buf.length < 4) return null;
    len = buf.readUInt16BE(2);
    at = 4;
  } else if (len === 127) {
    if (buf.length < 10) return null;
    const big = buf.readBigUInt64BE(2);
    if (big > BigInt(MAX_MESSAGE)) throw new Error('too large');
    len = Number(big);
    at = 10;
  }
  if (len > MAX_MESSAGE) throw new Error('too large');
  if (buf.length < at + 4 + len) return null;
  const mask = buf.subarray(at, at + 4);
  const payload = Buffer.from(buf.subarray(at + 4, at + 4 + len));
  for (let i = 0; i < len; i++) payload[i] ^= mask[i & 3];
  return { fin, opcode, payload, used: at + 4 + len };
}

export type Conn = {
  send(data: string | Buffer): void;
  /** Bytes written but not yet taken by the network: a slow reader's backlog. */
  buffered(): number;
  close(code?: number): void;
  onmessage: (data: string | Buffer) => void;
  onclose: () => void;
};

/** Completes the handshake on an upgrade request already checked (login, origin); null when it isn't a WebSocket one. */
export function accept(req: IncomingMessage, socket: Duplex, head: Buffer): Conn | null {
  const key = req.headers['sec-websocket-key'];
  if (typeof key !== 'string' || !/^[A-Za-z0-9+/=]{16,40}$/.test(key) || req.headers['sec-websocket-version'] !== '13') return null;
  socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${acceptKey(key)}\r\n\r\n`);
  let open = true;
  let buf: Buffer = Buffer.alloc(0);
  let parts: Buffer[] = [];
  let first = 0;
  const conn: Conn = {
    send: (data) => {
      if (open) socket.write(typeof data === 'string' ? frame(1, Buffer.from(data)) : frame(2, data));
    },
    buffered: () => ((socket as { writableLength?: number }).writableLength ?? 0),
    close: (code = 1000) => {
      if (open) {
        open = false;
        const c = Buffer.alloc(2);
        c.writeUInt16BE(code);
        socket.end(frame(8, c));
        conn.onclose();
      }
    },
    onmessage: () => {},
    onclose: () => {},
  };
  const feed = (chunk: Buffer) => {
    buf = buf.length ? Buffer.concat([buf, chunk]) : chunk;
    try {
      for (let f = parse(buf); f; f = parse(buf)) {
        buf = buf.subarray(f.used);
        if (f.opcode === 8) return conn.close();
        if (f.opcode === 9) socket.write(frame(10, f.payload));
        else if (f.opcode === 10) continue;
        else {
          if (f.opcode !== 0) {
            if (parts.length) throw new Error('unfinished message');
            first = f.opcode;
          } else if (!parts.length) throw new Error('stray continuation');
          parts.push(f.payload);
          if (parts.reduce((n, p) => n + p.length, 0) > MAX_MESSAGE) throw new Error('too large');
          if (f.fin) {
            const all = Buffer.concat(parts);
            parts = [];
            conn.onmessage(first === 1 ? all.toString('utf8') : all);
          }
        }
      }
    } catch {
      conn.close(1002);
    }
  };
  socket.on('data', feed);
  socket.on('error', () => conn.close(1006));
  socket.on('close', () => conn.close(1006));
  if (head.length) feed(head);
  return conn;
}
