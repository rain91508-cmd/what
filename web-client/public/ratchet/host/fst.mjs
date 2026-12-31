// Vendored from the ratchet repository, frontend/host/fst.mjs,
// commit f9eed09722def02feea420c0bb8be7a4187bb47f (pin: ../PIN.json), license MIT OR Apache-2.0
// (full texts in ../THIRD-PARTY-NOTICES.txt). WHAT browser
// patches, applied by tools/ratchet-frontend/patch-host.py (see
// that script for the exact list): in-memory FST bytes instead
// of node:fs/zlib/Buffer. Do not edit by hand; re-vendor with
// tools/ratchet-frontend/build.sh.
// FST trace support for the JS host (batch 12b/12c).
//
// leafValue interprets one descriptor trace leaf
// (batch 10c) over arena memory, mirroring
// ratchet::trace::raw_leaf_sample: values are ASCII
// bits, MSB first, exactly `width` chars of 0/1/x.
// FstWriter writes the FST file (header scopes/vars in
// scope-sorted order, value-change sections), mirroring
// Sim::trace_fst_filtered_inner + fst-writer 0.3.2.

// WHAT browser patch: no node:fs/zlib/Buffer here (see the
// vendored-file header). FstWriter is in-memory and finish()
// returns the FST bytes; the time table is stored raw (the
// writer's own not-smaller fallback form, which fst-writer
// readers accept).

const BITS = Array.from({ length: 256 }, (_, i) =>
  i.toString(2).padStart(8, '0'));
const X_CACHE = new Map();
export function leafX(width) {
  let v = X_CACHE.get(width);
  if (v === undefined) {
    v = 'x'.repeat(width);
    X_CACHE.set(width, v);
  }
  return v;
}
export function leafBool(v) {
  return v ? '1' : '0';
}

function condHolds(mem, base, conds) {
  for (const [off, val, kind] of conds) {
    if (kind === 0) {
      if (mem[base + off] !== val) return false;
    } else if (kind === 1) {
      if (mem[base + off] === val) return false;
    } else if (kind === 2) {
      const a = base + off;
      const tag = mem[a] | (mem[a + 1] << 8) | (mem[a + 2] << 16) |
        (mem[a + 3] << 24);
      if ((tag >>> 0) !== val) return false;
    } else {
      // Batch entry presence: written word > index.
      const a = base + off;
      let w = 0n;
      for (let i = 7; i >= 0; i--) w = (w << 8n) | BigInt(mem[a + i]);
      if (!(w > BigInt(val))) return false;
    }
  }
  return true;
}

/// Sample one leaf at value base `base` (mirrors
/// ratchet::trace::raw_leaf_sample). Null base reads as
/// zero bytes.
export function leafValue(host, leaf, base) {
  const mem = host.u8();
  if (leaf.conds?.length && !condHolds(mem, base, leaf.conds)) {
    return leafX(leaf.width);
  }
  const a = base + leaf.offset;
  switch (leaf.mode) {
    case 5:
      return leafX(leaf.width);
    case 3:
      return leafBool(base !== 0 && mem[a] === 1);
    case 4:
      return leafBool(base !== 0 && mem[a] !== 0);
    case 2: {
      const tag = base === 0 ? 0
        : mem[a] | (mem[a + 1] << 8) | (mem[a + 2] << 16) | (mem[a + 3] << 24);
      let idx = leaf.tag_map.indexOf(tag);
      if (idx < 0) idx = 0;
      return idx.toString(2).padStart(leaf.width, '0').slice(-leaf.width);
    }
    case 1:
    case 7: {
      // Opaque image: MSB byte first, each byte MSB
      // bit first; width == byte_len * 8.
      let out = '';
      if (base === 0) {
        out = '0'.repeat(leaf.byte_len * 8);
      } else {
        for (let i = leaf.byte_len - 1; i >= 0; i--) out += BITS[mem[a + i]];
      }
      return out.slice(0, leaf.width).padEnd(leaf.width, '0');
    }
    default: {
      // Little-endian integer: low `width` bits.
      let out = '';
      if (base === 0) {
        out = '0'.repeat(leaf.byte_len * 8);
      } else {
        for (let i = leaf.byte_len - 1; i >= 0; i--) out += BITS[mem[a + i]];
      }
      if (out.length > leaf.width) return out.slice(out.length - leaf.width);
      return out.padStart(leaf.width, '0');
    }
  }
}

// FST writer: faithful port of fst-writer 0.3.2
// (header/hierarchy/geometry/value-change sections,
// SignalBuffer dedup + frame semantics, LZ4 block
// compression via a port of lz4_flex 0.13.2, zlib
// time table) as driven by Sim::trace_fst_filtered_inner
// + trace_sample (flush after 1024 samples or >8 MiB
// buffered). Byte-identical to the typed writer given
// identical defs/samples, modulo the header date string
// and the zlib encoder (Node zlib level 3 vs miniz_oxide
// level 3; verified against the typed writer in batch
// 12c differential).
export class FstWriter {
  constructor(path, defs, opts = {}) {
    this.path = path;
    this.defs = defs;
    this.startTime = opts.startTime ?? 0;
    this.version = opts.version ?? 'ratchet 0.1.0';
    this.date = opts.date ??
      `${Math.floor(Date.now() / 1000)}s since epoch`;
    this.scopeComponent = opts.scopeComponent ?? new Map();
    this.exclude = opts.exclude ?? [];
    this.twoStateNonEnum = opts.twoStateNonEnum ?? true;
    this.data = new Uint8Array(1 << 16);
    this.pos = 0;
    this.ids = new Array(defs.length).fill(null);
    this.scopeCount = 0;
    this.varCount = 0;
    this.numSections = 0;
    this.samplesSinceFlush = 0;
    this.finished = false;
    this.writeHeader();
  }

  write(buf) {
    this.writeAt(buf, this.pos);
    this.pos += buf.length;
  }
  writeAt(buf, pos) {
    const end = pos + buf.length;
    if (end > this.data.length) {
      let cap = this.data.length;
      while (cap < end) cap *= 2;
      const grown = new Uint8Array(cap);
      grown.set(this.data);
      this.data = grown;
    }
    this.data.set(buf, pos);
  }

  writeHeader() {
    // Header metadata block (329 bytes total).
    const head = new ByteWriter();
    head.u8(0); // BlockType::Header
    head.u64be(329);
    head.u64be(0); // start time always zero
    head.u64be(0); // dummy end time
    head.f64le(Math.E);
    head.u64be(0); // writer memory
    head.u64be(0); // dummy scope count
    head.u64be(0); // dummy var count
    head.u64be(0); // dummy num signals
    head.u64be(0); // dummy num vc sections
    head.i8(-9); // timescale exponent
    head.cstrFixed(this.version, 128);
    head.cstrFixed(this.date, 119);
    head.u8(0); // FstFileType::Verilog
    head.u64be(this.startTime);
    this.write(head.bytes());

    // Selected signals in scope-sorted order.
    const selected = this.defs
      .map((def, i) => i)
      .filter((i) => !traceExcluded(this.exclude, this.defs[i].path.join('.')));
    selected.sort((a, b) => comparePath(this.defs[a].path, this.defs[b].path));
    this.selected = selected;

    const hier = new ByteWriter();
    const scopeStack = [];
    const signals = []; // widths in id order
    for (const i of selected) {
      const def = this.defs[i];
      const varName = def.path[def.path.length - 1];
      const scopePath = def.path.slice(0, -1);
      let common = 0;
      while (common < scopeStack.length && common < scopePath.length &&
             scopeStack[common] === scopePath[common]) common++;
      while (scopeStack.length > common) {
        hier.u8(255); // up scope
        scopeStack.pop();
      }
      while (scopeStack.length < scopePath.length) {
        const seg = scopePath[scopeStack.length];
        scopeStack.push(seg);
        const component =
          this.scopeComponent.get(scopeStack.join('\0')) ?? '';
        hier.u8(254); // scope
        hier.u8(component ? 0 : 6); // Module : Struct
        hier.cstr(seg);
        hier.cstr(component);
        this.scopeCount += 1;
      }
      const fstName = def.width > 1 ? `${varName}[${def.width - 1}:0]` : varName;
      hier.u8(varTypeOf(def.kind, this.twoStateNonEnum));
      hier.u8(0); // Implicit direction
      hier.cstr(fstName);
      hier.varU64(def.width);
      hier.varU64(0); // no alias
      this.varCount += 1;
      signals.push(def.width);
      this.ids[i] = signals.length; // 1-based id
    }
    while (scopeStack.length) {
      hier.u8(255);
      scopeStack.pop();
    }
    this.signals = signals;

    // Hierarchy block (LZ4).
    const hierBytes = hier.bytes();
    const compressed = lz4Compress(hierBytes);
    const hb = new ByteWriter();
    hb.u8(6); // HierarchyLZ4
    const hierStart = this.pos + 1;
    hb.u64be(0); // dummy section length
    hb.u64be(hierBytes.length);
    this.write(hb.bytes());
    this.write(compressed);
    const lenBuf = new ByteWriter();
    lenBuf.u64be(this.pos - hierStart);
    this.writeAt(lenBuf.bytes(), hierStart);

    // Geometry block.
    const geo = new ByteWriter();
    geo.u8(3); // Geometry
    const geoStart = this.pos + 1;
    geo.u64be(0);
    geo.u64be(0);
    geo.u64be(signals.length);
    for (const w of signals) {
      // FstSignalType::bit_vec(w).to_file_format()
      geo.varU64(w === 0 ? 0xffffffff : w);
    }
    this.write(geo.bytes());
    const geoLen = this.pos - geoStart;
    const geoFix = new ByteWriter();
    geoFix.u64be(geoLen);
    geoFix.u64be(geoLen - 24);
    this.writeAt(geoFix.bytes(), geoStart);

    // Signal buffer state.
    this.bufStartTime = 0;
    this.bufEndTime = 0;
    this.offsets = [];
    let off = 0;
    for (const w of signals) {
      this.offsets.push(off);
      off += w;
    }
    this.frame = new Uint8Array(off).fill(0x78); // 'x'
    this.values = new Uint8Array(off).fill(0x78);
    this.prevIndex = new Uint32Array(signals.length);
    this.changes = signals.map(() => []); // encoded chunks
    this.changesSize = 0; // SingleVecLists data len
    this.timeTable = new ByteWriter();
    this.timeTableIndex = 0;
    this.firstBuffer = true;
    this.lastWriteBufLen = 0;
  }

  bufferSize() {
    return this.timeTable.length + this.lastWriteBufLen +
      this.signals.length * 4 + this.changesSize;
  }

  sample(cycle, values) {
    if (values.length !== this.defs.length) {
      throw new Error(
        `trace: sampled ${values.length} leaves for ${this.defs.length} signals (a frozen vec field changed length?)`);
    }
    this.timeChange(cycle);
    values.forEach((value, i) => {
      const id = this.ids[i];
      if (id !== null) this.signalChange(id, value);
    });
    this.samplesSinceFlush += 1;
    if (this.samplesSinceFlush >= 1024 || this.bufferSize() > 8 * 1024 * 1024) {
      this.flushSection();
      this.samplesSinceFlush = 0;
    }
  }

  timeChange(newTime) {
    if (newTime < this.bufEndTime) {
      throw new Error(`time decreased from ${this.bufEndTime} to ${newTime}`);
    }
    if (newTime === this.bufEndTime) return;
    const firstStep = this.timeTable.length === 0;
    if (firstStep) {
      this.frame = this.values.slice();
    } else {
      this.timeTableIndex += 1;
    }
    const deltaTo = firstStep ? 0 : this.bufEndTime;
    this.timeTable.varU64(newTime - deltaTo);
    this.bufEndTime = newTime;
  }

  signalChange(id, value) {
    const idx = id - 1;
    const len = this.signals[idx];
    const start = this.offsets[idx];
    if (value.length !== len) {
      throw new Error(
        `trace: leaf width ${value.length} for signal of size ${len}`);
    }
    const firstStep = this.timeTable.length === 0;
    if (firstStep && this.firstBuffer) {
      for (let i = 0; i < len; i++) this.values[start + i] = value.charCodeAt(i);
      return;
    }
    let same = true;
    for (let i = 0; i < len; i++) {
      if (this.values[start + i] !== value.charCodeAt(i)) { same = false; break; }
    }
    if (same) return; // deduplicate
    for (let i = 0; i < len; i++) this.values[start + i] = value.charCodeAt(i);
    const delta = this.timeTableIndex - this.prevIndex[idx];
    const enc = new ByteWriter();
    if (len === 1) {
      writeOneBit(enc, delta, value.charCodeAt(0));
    } else {
      writeMultiBit(enc, delta, value);
    }
    const chunk = enc.bytes();
    this.changes[idx].push(chunk);
    this.changesSize += 4 + varU64Len(chunk.length) + chunk.length;
    this.lastWriteBufLen = chunk.length;
    this.prevIndex[idx] = this.timeTableIndex;
  }

  flushSection() {
    // Value-change section (VcDataDynamicAlias2).
    const start = this.pos + 1;
    const head = new ByteWriter();
    head.u8(8);
    head.u64be(0); // dummy section length
    head.u64be(this.bufStartTime);
    head.u64be(this.bufEndTime);
    head.u64be(0); // dummy memory required
    this.write(head.bytes());
    // Frame.
    const frameHead = new ByteWriter();
    frameHead.varU64(this.frame.length);
    frameHead.varU64(this.frame.length);
    frameHead.varU64(this.signals.length);
    this.write(frameHead.bytes());
    this.write(this.frame);
    // Value changes per signal.
    let memoryRequired = 0;
    const vcHead = new ByteWriter();
    vcHead.varU64(this.signals.length);
    vcHead.u8(0x34); // '4' LZ4 pack type
    this.write(vcHead.bytes());
    const offsets = new ByteWriter();
    let zeroCount = 0;
    let prevOffset = this.pos - 1;
    const flushZeros = () => {
      if (zeroCount > 0) {
        offsets.varU64(zeroCount << 1);
        zeroCount = 0;
      }
    };
    for (let idx = 0; idx < this.signals.length; idx++) {
      const chunks = this.changes[idx];
      if (!chunks.length) {
        zeroCount += 1;
        continue;
      }
      flushZeros();
      const data = concatBytes(chunks);
      const dataStart = this.pos;
      memoryRequired += data.length;
      if (data.length < 32) {
        const w = new ByteWriter();
        w.varU64(0);
        this.write(w.bytes());
        this.write(data);
      } else {
        const compressed = lz4Compress(data);
        if (compressed.length < data.length) {
          const w = new ByteWriter();
          w.varU64(data.length);
          this.write(w.bytes());
          this.write(compressed);
        } else {
          const w = new ByteWriter();
          w.varU64(0);
          this.write(w.bytes());
          this.write(data);
        }
      }
      const offsetDelta = dataStart - prevOffset;
      offsets.varI64((offsetDelta << 1) | 1);
      prevOffset = dataStart;
    }
    flushZeros();
    const offsetBytes = offsets.bytes();
    this.write(offsetBytes);
    const tail = new ByteWriter();
    tail.u64be(offsetBytes.length);
    this.write(tail.bytes());
    // Time table (zlib if smaller).
    const tt = this.timeTable.bytes();
    const compressed = tt; // raw time table (browser patch)
    const ttTail = new ByteWriter();
    if (compressed.length >= tt.length) {
      this.write(tt);
      ttTail.u64be(tt.length);
      ttTail.u64be(tt.length);
    } else {
      this.write(compressed);
      ttTail.u64be(tt.length);
      ttTail.u64be(compressed.length);
    }
    ttTail.u64be(this.timeTable.length === 0 ? 0 : this.timeTableIndex + 1);
    this.write(ttTail.bytes());
    // Fix section length + memory required.
    const fix = new ByteWriter();
    fix.u64be(this.pos - start);
    this.writeAt(fix.bytes(), start);
    const memFix = new ByteWriter();
    memFix.u64be(memoryRequired);
    this.writeAt(memFix.bytes(), start + 24);
    this.numSections += 1;
    // Reset buffer.
    this.timeTableIndex = 0;
    this.prevIndex.fill(0);
    this.bufStartTime = this.bufEndTime;
    this.timeTable = new ByteWriter();
    this.changes = this.signals.map(() => []);
    this.changesSize = 0;
    this.firstBuffer = false;
    return this.bufEndTime;
  }

  finish() {
    if (this.finished) return this.data.slice(0, this.pos);
    this.finished = true;
    const endTime = this.flushSection();
    // Update header.
    const fix = new ByteWriter();
    fix.u64be(endTime);
    this.writeAt(fix.bytes(), 17);
    const counts = new ByteWriter();
    counts.u64be(this.scopeCount);
    counts.u64be(this.varCount);
    counts.u64be(this.signals.length);
    counts.u64be(this.numSections);
    this.writeAt(counts.bytes(), 41);
    return this.data.slice(0, this.pos);
  }
}

class ByteWriter {
  constructor() {
    this.chunks = [];
    this.length = 0;
  }
  push(buf) {
    this.chunks.push(buf);
    this.length += buf.length;
  }
  u8(v) {
    this.push(Uint8Array.of(v & 0xff));
  }
  i8(v) {
    this.push(Uint8Array.of(v & 0xff));
  }
  u64be(v) {
    const b = new Uint8Array(8);
    new DataView(b.buffer).setBigUint64(0, BigInt(v), false);
    this.push(b);
  }
  f64le(v) {
    const b = new Uint8Array(8);
    new DataView(b.buffer).setFloat64(0, v, true);
    this.push(b);
  }
  cstr(s) {
    this.push(new TextEncoder().encode(s));
    this.u8(0);
  }
  cstrFixed(s, maxLen) {
    const bytes = new TextEncoder().encode(s);
    if (bytes.length >= maxLen) {
      throw new Error(`FST header string too long (max ${maxLen}): ${s}`);
    }
    this.push(bytes);
    this.push(new Uint8Array(maxLen - bytes.length));
  }
  varU64(v) {
    let value = BigInt(v);
    const bytes = [];
    do {
      let byte = Number(value & 0x7fn);
      value >>= 7n;
      if (value !== 0n) byte |= 0x80;
      bytes.push(byte);
    } while (value !== 0n);
    this.push(Uint8Array.from(bytes));
  }
  varI64(v) {
    let value = BigInt(v);
    if (value >= -64n && value <= 63n) {
      this.u8(Number(value & 0x7fn));
      return;
    }
    const bits = value >= 0n
      ? value.toString(2).length + 1
      : (~value).toString(2).length + 1;
    const numBytes = Math.ceil(bits / 7);
    const bytes = [];
    for (let i = 0; i < numBytes; i++) {
      let byte = Number(value & 0x7fn);
      value >>= 7n;
      if (i !== numBytes - 1) byte |= 0x80;
      bytes.push(byte);
    }
    this.push(Uint8Array.from(bytes));
  }
  bytes() {
    return concatBytes(this.chunks, this.length);
  }
}

function varU64Len(v) {
  let n = 1;
  while (v >= 0x80) {
    v >>= 7;
    n += 1;
  }
  return n;
}

function concatBytes(chunks, length) {
  const total = length ??
    chunks.reduce((n, c) => n + c.length, 0);
  const out = new Uint8Array(total);
  let off = 0;
  for (const c of chunks) {
    out.set(c, off);
    off += c.length;
  }
  return out;
}

function writeOneBit(out, timeDelta, value) {
  if (value === 0x30 || value === 0x31) { // '0' | '1'
    const bit = value - 0x30;
    out.varU64((timeDelta << 2) | (bit << 1));
    return;
  }
  const enc = { x: 0, z: 1, h: 2, u: 3, w: 4, l: 5, '-': 6 }[
    String.fromCharCode(value).toLowerCase()];
  if (enc === undefined) {
    throw new Error(`invalid FST value character: ${String.fromCharCode(value)}`);
  }
  out.varU64((timeDelta << 4) | (enc << 1) | 1);
}

function writeMultiBit(out, timeDelta, values) {
  let digital = true;
  for (let i = 0; i < values.length; i++) {
    const c = values.charCodeAt(i);
    if (c !== 0x30 && c !== 0x31) { digital = false; break; }
  }
  out.varU64((timeDelta << 1) | (digital ? 0 : 1));
  if (digital) {
    let wip = 0;
    for (let i = 0; i < values.length; i++) {
      const bit = values.charCodeAt(i) - 0x30;
      const bitId = 7 - (i & 7);
      wip |= bit << bitId;
      if (bitId === 0) {
        out.u8(wip);
        wip = 0;
      }
    }
    if (values.length % 8 !== 0) out.u8(wip);
  } else {
    out.push(Uint8Array.from(values, (c) => c.charCodeAt(0) & 0xff));
  }
}

// LZ4 block compression, port of lz4_flex 0.13.2
// compress_internal (no dict). Inputs < 64 KiB use the
// 4K-entry u16 table with the 4-byte hash; larger use
// the 4K-entry u32 table with the 5-byte (64-bit) hash.
export function lz4Compress(input) {
  const MFLIMIT = 12;
  const END_OFFSET = 6;
  const MINMATCH = 4;
  const MAX_DISTANCE = 65535;
  const out = new ByteWriter();
  const writeInteger = (n) => {
    while (n >= 0xff) {
      n -= 0xff;
      out.u8(0xff);
    }
    out.u8(n);
  };
  const lastLiterals = (start) => {
    const litLen = input.length - start;
    out.u8(litLen < 0xf ? litLen << 4 : 0xf0);
    if (litLen >= 0xf) writeInteger(litLen - 0xf);
    out.push(input.slice(start));
  };
  if (input.length < MFLIMIT + 1) {
    lastLiterals(0);
    return out.bytes();
  }
  const useU16 = input.length < 65535;
  const table = new Uint32Array(4096);
  const dv = new DataView(input.buffer, input.byteOffset, input.byteLength);
  const hashAt = (pos) => {
    if (useU16) {
      const seq = dv.getUint32(pos, true);
      return ((Math.imul(seq, 2654435761) >>> 16) >> 4) & 4095;
    }
    const seq = dv.getBigUint64(pos, true);
    const h = Number((((seq << 24n) & 0xffffffffffffffffn) *
      889523592379n & 0xffffffffffffffffn) >> 48n);
    return (h >> 4) & 4095;
  };
  const endPosCheck = input.length - MFLIMIT;
  let literalStart = 0;
  let cur = 0;
  table[hashAt(0)] = 0;
  cur = 1;
  for (;;) {
    let candidate = 0;
    let offset = 0;
    let nonMatchCount = 1 << 5;
    let nextCur = cur;
    for (;;) {
      const stepSize = nonMatchCount >> 5;
      nonMatchCount += 1;
      cur = nextCur;
      nextCur += stepSize;
      if (cur > endPosCheck) {
        lastLiterals(literalStart);
        return out.bytes();
      }
      const hash = hashAt(cur);
      candidate = table[hash];
      table[hash] = useU16 ? cur & 0xffff : cur;
      if (cur - candidate > MAX_DISTANCE) continue;
      offset = cur - candidate;
      if (dv.getUint32(candidate, true) === dv.getUint32(cur, true)) break;
    }
    // Backtrack.
    while (candidate > 0 && cur > literalStart &&
           input[cur - 1] === input[candidate - 1]) {
      cur -= 1;
      candidate -= 1;
    }
    const litLen = cur - literalStart;
    cur += MINMATCH;
    candidate += MINMATCH;
    // Count same bytes (last END_OFFSET stay literal).
    const maxMatch = Math.min(
      input.length - (cur + END_OFFSET), input.length - candidate);
    let dupLen = 0;
    while (dupLen < maxMatch && input[cur + dupLen] === input[candidate + dupLen]) {
      dupLen += 1;
    }
    cur += dupLen;
    table[hashAt(cur - 2)] = useU16 ? (cur - 2) & 0xffff : cur - 2;
    let token = litLen < 0xf ? litLen << 4 : 0xf0;
    token |= dupLen < 0xf ? dupLen : 0xf;
    out.u8(token);
    if (litLen >= 0xf) writeInteger(litLen - 0xf);
    out.push(input.slice(literalStart, literalStart + litLen));
    out.push(Uint8Array.of(offset & 0xff, (offset >> 8) & 0xff));
    if (dupLen >= 0xf) writeInteger(dupLen - 0xf);
    literalStart = cur;
  }
}

export function traceExcluded(patterns, dotted) {
  return patterns.some((pat) => {
    if (pat.includes('*')) {
      const re = new RegExp(
        '^' + pat.split('*').map(escapeRe).join('.*') + '$');
      return re.test(dotted);
    }
    return dotted === pat || dotted.startsWith(`${pat}.`) ||
      dotted.startsWith(`${pat}[`);
  });
}
function escapeRe(s) {
  return s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}
function comparePath(a, b) {
  const n = Math.min(a.length, b.length);
  for (let i = 0; i < n; i++) {
    if (a[i] < b[i]) return -1;
    if (a[i] > b[i]) return 1;
  }
  return a.length - b.length;
}

// FST var types (fst-writer types.rs).
function varTypeOf(kind, twoStateNonEnum) {
  // kind: 0 Logic, 1 Bit, 2 Signed, 3 Enum.
  if (kind === 3) return 28; // Enum
  if (kind === 1) return 22; // Bit
  if (kind === 2) return twoStateNonEnum ? 22 : 26; // Bit : LongInt
  return twoStateNonEnum ? 22 : 23; // Bit : Logic
}
