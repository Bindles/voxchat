#!/usr/bin/env node
// Freebuff Desktop reply watcher for VoxChat.
// Reads the active IndexedDB write-ahead logs of the Freebuff Desktop web app,
// decodes completed assistant replies, and prints one line per new reply:
//   FBREAD <finishedAtMs> <base64(text)>
// It only reads local files. It never changes anything.
'use strict';
const fs = require('fs');
const path = require('path');
const os = require('os');
const v8 = require('v8');

const HOME = process.env.HOME || os.homedir();
const DEBUG = process.argv.includes('--verbose');
const ONCE = process.argv.includes('--once');
const TEXTS = process.argv.includes('--texts');
const POLL_MS = 900;
process.stdout.on('error', () => process.exit(0)); // reader went away: stop quietly

// For --texts: user-typed prompt previews from the run lists, by run id.
const runsOut = new Map();
function collectRuns(obj) {
  if (!obj || typeof obj !== 'object' || typeof obj.key !== 'string') return;
  if (!obj.key.includes(':runs:')) return;
  const items = obj.value && Array.isArray(obj.value.items) ? obj.value.items : null;
  if (!items) return;
  for (const it of items) {
    if (!it || typeof it !== 'object') continue;
    const text = typeof it.promptPreview === 'string' ? it.promptPreview.trim() : '';
    const id = it.id || '';
    if (!text || !id) continue;
    let ms = Number(it.createdAt);
    if (!Number.isFinite(ms)) ms = Date.parse(String(it.createdAt || '')) || 0;
    runsOut.set(String(id), { ms: Number.isFinite(ms) ? ms : 0, text });
  }
}

function logErr(msg) {
  if (DEBUG) process.stderr.write(msg + '\n');
}

function findLogFiles() {
  const files = [];
  const roots = [];
  const partitions = path.join(HOME, '.config', 'Freebuff', 'Partitions');
  try {
    for (const name of fs.readdirSync(partitions)) {
      if (name.startsWith('freebuff-hosted-')) {
        roots.push(path.join(partitions, name, 'IndexedDB'));
      }
    }
  } catch (_) {}
  roots.push(path.join(HOME, '.config', 'Freebuff', 'IndexedDB'));
  for (const root of roots) {
    let dirs = [];
    try { dirs = fs.readdirSync(root); } catch (_) { continue; }
    for (const d of dirs) {
      if (!d.endsWith('.leveldb')) continue;
      const dir = path.join(root, d);
      let entries = [];
      try { entries = fs.readdirSync(dir); } catch (_) { continue; }
      for (const f of entries) {
        if (/\.log$/.test(f)) files.push(path.join(dir, f));
      }
    }
  }
  return files;
}

// IndexedDB stores values as Chromium V8-serialized blobs. The blob carries a
// small wrapper before a ValueSerializer stream (version byte 0x10). Node 22
// reads format version 0x0f, so patch the version byte in a copy.
function decodeValue(val) {
  if (!val || val.length < 8) return null;
  const limit = Math.min(val.length - 2, 48);
  for (let s = 0; s < limit; s++) {
    if (val[s] === 0xff && (val[s + 1] === 0x10 || val[s + 1] === 0x0f)) {
      const buf = Buffer.from(val.subarray(s));
      buf[1] = 0x0f;
      try { return v8.deserialize(buf); } catch (_) { return null; }
    }
  }
  return null;
}

function readVarint(buf, off) {
  let result = 0;
  let shift = 0;
  for (;;) {
    if (off >= buf.length) return null;
    const b = buf[off++];
    result |= (b & 0x7f) << shift;
    if (!(b & 0x80)) return [result >>> 0, off];
    shift += 7;
    if (shift > 35) return null;
  }
}

function extractReply(obj) {
  if (!obj || typeof obj !== 'object') return null;
  if (typeof obj.key !== 'string' || !obj.key.includes(':run:')) return null;
  const v = obj.value;
  if (!v || !Array.isArray(v.parts)) return null;
  if (v.status !== 'completed') return null;
  const text = v.parts
    .filter((p) => p && p.kind === 'text' && typeof p.text === 'string')
    .map((p) => p.text)
    .join('\n')
    .trim();
  if (!text) return null;
  const finishedAt = Number(v.finishedAt || v.savedAt || obj.savedAt || 0);
  if (!finishedAt || !Number.isFinite(finishedAt)) return null;
  return { key: obj.key, finishedAt, text };
}

// Parse one LevelDB write batch and call onReply for each completed assistant reply.
function parseBatch(record, onReply) {
  if (record.length < 12) return;
  const count = record.readUInt32LE(8);
  let off = 12;
  for (let i = 0; i < count && off < record.length; i++) {
    const tag = record[off++];
    const kl = readVarint(record, off);
    if (!kl) return;
    let klen; [klen, off] = kl;
    off += klen;
    if (tag !== 1) continue; // deletion
    const vl = readVarint(record, off);
    if (!vl) return;
    let vlen; [vlen, off] = vl;
    const val = record.subarray(off, off + vlen);
    off += vlen;
    if (vlen < 12) continue;
    // Quick reject: the stored JSON-ish value must mention a run and text.
    if (!val.includes('parts')) continue;
    const obj = decodeValue(val);
    if (!obj) continue;
    if (TEXTS) collectRuns(obj);
    const reply = extractReply(obj);
    if (reply) onReply(reply);
  }
}

class LogReader {
  constructor(file) {
    this.file = file;
    this.offset = 0;
  }
  // Read new complete records since the last call. Returns replies found.
  poll() {
    let stat;
    try { stat = fs.statSync(this.file); } catch (_) { return { replies: [], resets: 1 }; }
    if (stat.size < this.offset) this.offset = 0; // log was replaced
    if (stat.size === this.offset) return { replies: [], resets: 0 };
    const start = this.offset;
    let fd;
    try { fd = fs.openSync(this.file, 'r'); } catch (_) { return { replies: [], resets: 0 }; }
    let chunk;
    try {
      chunk = Buffer.alloc(stat.size - start);
      fs.readSync(fd, chunk, 0, chunk.length, start);
    } catch (_) {
      fs.closeSync(fd);
      return { replies: [], resets: 0 };
    }
    fs.closeSync(fd);

    const replies = [];
    let pos = start; // absolute file offset
    let commit = start;
    let frag = [];
    let recordStart = start;
    const end = start + chunk.length;
    while (pos + 7 <= end) {
      const blockOff = pos % 32768;
      if (blockOff > 32768 - 7) {
        pos += 32768 - blockOff;
        commit = pos;
        continue;
      }
      const rel = pos - start;
      const len = chunk.readUInt16LE(rel + 4);
      const type = chunk[rel + 6];
      if (type === 0 && len === 0) {
        pos += 7;
        commit = pos;
        continue;
      }
      if (rel + 7 + len > chunk.length) break; // wait for more bytes
      const payload = chunk.subarray(rel + 7, rel + 7 + len);
      pos += 7 + len;
      if (type === 1) {
        frag = [];
        recordStart = pos - 7 - len;
        parseBatch(payload, (r) => replies.push(r));
        commit = pos;
      } else if (type === 2) {
        if (frag.length === 0) recordStart = pos - 7 - len;
        frag = [payload];
      } else if (type === 3) {
        frag.push(payload);
      } else if (type === 4) {
        frag.push(payload);
        const rec = Buffer.concat(frag);
        frag = [];
        parseBatch(rec, (r) => replies.push(r));
        commit = pos;
      } else {
        break;
      }
    }
    // If we stopped in the middle of a multi-part record, rewind to its start
    // so it is parsed whole on the next poll.
    if (frag.length > 0) {
      this.offset = recordStart;
    } else {
      this.offset = commit;
    }
    return { replies, resets: 0 };
  }
}

const readers = new Map();
let baselineDone = false;
let lastEmitted = -1;
const emitted = new Set();

function emit(reply) {
  if (emitted.has(reply.key)) return;
  if (reply.finishedAt <= lastEmitted) return;
  emitted.add(reply.key);
  if (emitted.size > 600) {
    const keep = Array.from(emitted).slice(-200);
    emitted.clear();
    for (const k of keep) emitted.add(k);
  }
  lastEmitted = reply.finishedAt;
  process.stdout.write(`FBREAD ${reply.finishedAt} ${Buffer.from(reply.text, 'utf8').toString('base64')}\n`);
}

function scanOnce() {
  const files = findLogFiles();
  const live = new Set(files);
  for (const file of readers.keys()) {
    if (!live.has(file)) readers.delete(file);
  }
  for (const file of files) {
    if (!readers.has(file)) readers.set(file, new LogReader(file));
    const r = readers.get(file);
    const { replies, resets } = r.poll();
    if (resets) {
      // Fresh log file on a long-running watcher: parse from the start, but
      // keep lastEmitted so older compacted records are not re-read.
      logErr(`log reset: ${file}`);
    }
    for (const reply of replies) {
      if (!baselineDone) {
        if (reply.finishedAt > lastEmitted) lastEmitted = reply.finishedAt;
      } else {
        emit(reply);
      }
    }
    if (readers.has(file) && r.offset === 0 && resets) readers.get(file).offset = 0;
  }
  if (!baselineDone) {
    baselineDone = true;
    logErr(`baseline: ${lastEmitted}`);
  }
}

if (TEXTS) {
  // Test helper: print the text Nick typed into Freebuff Desktop (one line
  // per run item) and exit. Format: FBTEXT <id> <createdAtMs> <base64(text)>.
  for (const file of findLogFiles()) {
    new LogReader(file).poll();
  }
  for (const [id, r] of runsOut) {
    const idSafe = id.replace(/[^\w-]/g, '');
    process.stdout.write(`FBTEXT ${idSafe} ${Math.round(r.ms)} ${Buffer.from(r.text, 'utf8').toString('base64')}\n`);
  }
} else if (ONCE) {
  // Test helper: print the newest completed reply text and exit.
  let best = null;
  for (const file of findLogFiles()) {
    const reader = new LogReader(file);
    const { replies } = reader.poll();
    for (const r of replies) {
      if (!best || r.finishedAt > best.finishedAt) best = r;
    }
  }
  if (best) {
    process.stdout.write(best.text + '\n');
  } else {
    process.stderr.write('no completed reply found\n');
    process.exitCode = 1;
  }
} else {
  logErr('watching Freebuff Desktop replies');
  scanOnce();
  setInterval(scanOnce, POLL_MS);
}
