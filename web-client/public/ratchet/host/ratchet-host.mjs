// Vendored from the ratchet repository, frontend/host/ratchet-host.mjs,
// commit c458d77091318aa8075501b29521a26e725183c9 (pin: ../PIN.json), license MIT OR Apache-2.0
// (full texts in ../THIRD-PARTY-NOTICES.txt). WHAT browser
// patches, applied by tools/ratchet-frontend/patch-host.py (see
// that script for the exact list): in-memory FST bytes instead
// of node:fs/zlib/Buffer. Do not edit by hand; re-vendor with
// tools/ratchet-frontend/build.sh.
// JS host driver for frontend-emitted wasm (batch 12b).
// This is the supported host entry: external drivers
// (e.g. WHAT) should use RatchetHost + its container
// helpers (makeVecU32/makeString/makeSlice/plainMethod)
// rather than hand-writing headers. Canonical container
// order is {cap, ptr, len} (std order, u64 words) --
// NOT {ptr, len, cap}; the machine-readable layout is
// sidecar runtime.abi.containers, documented in
// docs/FRONTEND_RUNTIME_EMIT.md "Host ABI".
//
// Implements the fixed host import set (the 14 Nova
// imports: __cl_alloc/__cl_realloc/__cl_free,
// __cl_host_add_named/__cl_host_bind[/_latency]/
// __cl_host_declare_external/__cl_host_elaborate/
// __cl_host_trace_finish/__cl_host_tick,
// __cl_host_env_var, __cl_format_*,
// ratchet_caller_unbound_into, ratchet_sim_new_into,
// ratchet_sim_set_sched_seed, ratchet_sim_tick_reset,
// ratchet_sim_tick_with_ctx) over the sidecar descriptor
// tables (batch 12a), with no rustc in the loop:
// registration copies constructed instances into arena
// storage, bind installs raw binding entries (trampoline
// table indices), elaborate runs the JS port of the pure
// elaboration core (elab.mjs) over descriptor tables +
// binding entries, and tick executes the serial Sim
// phases over exec/hook/probe/latency trampolines
// (reset/once/commit/auto-commit/clear/probe/latency/
// trace sample; parallel mode is not offered — the
// serial schedule is the documented host semantics, and
// conforming models are schedule-invariant, §5).
//
// Layout: the host supplies the descriptor word table
// (canonical values from the sidecar). Types the
// frontend could not cover (opaque `Sim`, structs
// containing it, unspecialized generics) get host
// layouts computed by the canonical rules with
// `Sim` = 64/8 (an id word + magic; identity is
// in-band so compiled moves of the Sim value keep the
// same host state). `io::Error` is likewise host-owned
// (32/8: a String header for the message).
//
// Trace: startTrace() is a host API (compiled code has
// no trace_fst import; trace_finish is). FST writing
// lives in fst.mjs; sampling interprets the descriptor
// leaf tables (batch 10c) plus interface leaves from
// bound caller cells, mirroring Sim::trace_layout.

import { elaborate, decodeSummaryRefs, ElabError } from './elab.mjs';
import { FstWriter, leafValue, leafX, leafBool } from './fst.mjs';
import { emitKdb, designSnapshot } from './kdb.mjs';

const SIM_SIZE = 64;
const SIM_ALIGN = 8;
const IO_ERROR_SIZE = 32;
const ENTRY_OFFSET = 24; // caller cell -> RawBinding
const RAW_BINDING_WORDS = 22;

function alignUp(v, a) {
  return a <= 1 ? v : Math.ceil(v / a) * a;
}

export class RatchetHost {
  constructor(sidecar, opts = {}) {
    this.sidecar = sidecar;
    this.runtime = sidecar.runtime;
    // Fail loud on a sidecar whose container ABI this
    // host does not implement, instead of silently
    // misreading headers. Absent = pre-abi.containers
    // sidecar, same layouts assumed.
    for (const c of this.runtime.abi?.containers ?? []) {
      if (c.name !== 'Vec' && c.name !== 'String') continue;
      const order = c.fields.map((f) => `${f.name}@${f.offset}`).join(',');
      if (order !== 'cap@0,ptr@8,len@16') {
        throw new Error(
          `ratchet-host: unsupported ${c.name} header layout ${order}; ` +
          'this host implements {cap@0,ptr@8,len@16}');
      }
    }
    // Shadow stack: compiled frames are large (64 KiB
    // native frame budget, deep build call chains), so
    // relocate __cl_sp to the top of a host-sized stack
    // region above the module data (the sidecar
    // stack_top is only the translator default).
    this.envMap = opts.env; // __cl_host_env_var override
    this.stackSize = opts.stackSize ?? 64 * 1024 * 1024;
    this.stackTop = alignUp(
      Math.max(sidecar.stack_top ?? 1048576, sidecar.data_end ?? 0), 4096) +
      this.stackSize;
    this.memory = opts.memory ?? new WebAssembly.Memory({
      initial: opts.initialPages ??
        Math.ceil((this.stackTop + 16 * 1024 * 1024) / 65536),
    });
    this.exports = null;
    this.tableIndex = new Map();
    this.faults = new Map(sidecar.faults ?? []);
    this.descriptors = new Map(
      this.runtime.descriptors.map((d, i) => [d.mangled, { ...d, index: i }]));
    this.componentsByName = new Map(
      this.runtime.components.map((c) => [c.name, c]));
    this.formatShims = new Map(
      (this.runtime.format_shims ?? []).map((f) => [f.name, f]));
    this.sims = new Map(); // id -> sim state
    this.nextSimId = 1;
    this.bindRecords = new Map(); // cell addr -> record
    this.boundGeneration = 0;
    this.layers = new Map(); // probe layer -> enabled
    // Heap above the shadow stack.
    this.heapBase = alignUp(this.stackTop, 4096);
    this.bump = this.heapBase;
    this.freeList = new Map(); // size -> [ptr]
    this.allocStats = { allocs: 0, frees: 0, reallocs: 0, bytes: 0 };
    this.layouts = this.computeLayouts();
    this.descPtr = this.alloc(this.runtime.layout_fields.length * 8, 8);
    this.writeLayoutTable();
    // Sidecar sections only needed to build the layout
    // table / descriptor maps: drop them so a Nova-scale
    // sidecar (34 MB JSON; types/structs/layout_fields
    // dominate) does not stay resident through wasm
    // compilation, the memory peak of a JS run.
    for (const k of ['types', 'structs', 'enums', 'layout_fields',
                     'actions', 'consts']) {
      delete this.runtime[k];
    }
    for (const k of ['export_sigs', 'exports', 'layouts',
                     'op_histogram']) {
      delete sidecar[k];
    }
  }

  // ---- memory helpers ----
  u8() {
    if (this._u8buf !== this.memory.buffer) {
      this._u8buf = this.memory.buffer;
      this._u8 = new Uint8Array(this._u8buf);
      this._dv = new DataView(this._u8buf);
    }
    return this._u8;
  }
  dv() {
    this.u8();
    return this._dv;
  }
  ensureCapacity(end) {
    const have = this.memory.buffer.byteLength;
    if (end <= have) return;
    const pages = Math.ceil((end - have) / 65536);
    this.memory.grow(pages);
  }
  readU64(addr) { return Number(this.dv().getBigUint64(addr, true)); }
  readI64(addr) { return this.dv().getBigInt64(addr, true); }
  writeU64(addr, v) { this.dv().setBigUint64(addr, BigInt(v), true); }
  writeI64(addr, v) { this.dv().setBigInt64(addr, BigInt(v), true); }
  readBytes(addr, len) { return this.u8().slice(addr, addr + len); }
  writeBytes(addr, bytes) { this.u8().set(bytes, addr); }
  readString(addr) {
    // Canonical String header {cap, ptr, len}.
    const ptr = this.readU64(addr + 8);
    const len = this.readU64(addr + 16);
    return new TextDecoder().decode(this.readBytes(ptr, len));
  }
  writeString(addr, str) {
    const bytes = new TextEncoder().encode(str);
    const ptr = bytes.length ? this.alloc(bytes.length, 1) : 1;
    if (bytes.length) this.writeBytes(ptr, bytes);
    this.writeU64(addr, bytes.length);
    this.writeU64(addr + 8, ptr);
    this.writeU64(addr + 16, bytes.length);
  }

  // ---- canonical container helpers (supported entry) ----
  // Header order {cap, ptr, len}, u64 words; see sidecar
  // runtime.abi.containers. Use these instead of writing
  // headers by hand: a guessed order fails silently
  // (construct reads cap as ptr and deposits nothing).
  writeVecHeader(addr, { cap, ptr, len }) {
    this.writeU64(addr, cap);
    this.writeU64(addr + 8, ptr);
    this.writeU64(addr + 16, len);
  }
  readVecHeader(addr) {
    return {
      cap: this.readU64(addr),
      ptr: this.readU64(addr + 8),
      len: this.readU64(addr + 16),
    };
  }
  // Allocate a Vec<T> header + buffer; writeElem(ptr, i)
  // fills element i. Returns the header address (pass
  // this as the Vec argument pointer).
  makeVec(count, elemSize, elemAlign, writeElem) {
    const buf = count ? this.alloc(count * elemSize, elemAlign)
                      : elemAlign;
    for (let i = 0; i < count; i++) writeElem(buf + i * elemSize, i);
    const hdr = this.alloc(24, 8);
    this.writeVecHeader(hdr, { cap: count, ptr: buf, len: count });
    return hdr;
  }
  makeVecU32(words) {
    return this.makeVec(words.length, 4, 4,
      (p, i) => this.dv().setUint32(p, words[i] >>> 0, true));
  }
  makeVecU8(bytes) {
    return this.makeVec(bytes.length, 1, 1,
      (p, i) => { this.u8()[p] = bytes[i]; });
  }
  // Allocate a String header + UTF-8 buffer; returns the
  // header address.
  makeString(str) {
    const hdr = this.alloc(24, 8);
    this.writeString(hdr, str);
    return hdr;
  }
  // Allocate a &[T]/&str fat pair {ptr, len}; returns its
  // address.
  makeSlice(ptr, len) {
    const pair = this.alloc(16, 8);
    this.writeU64(pair, ptr);
    this.writeU64(pair + 8, len);
    return pair;
  }
  // Sidecar plain-method row for comp::name (entry
  // points such as SocCL::construct); throws listing
  // candidates instead of returning undefined.
  plainMethod(comp, name) {
    const rows = this.runtime.plain_methods ?? [];
    const row = rows.find((m) => m.comp === comp && m.name === name);
    if (!row) {
      const near = rows.filter((m) => m.name === name)
        .map((m) => `${m.comp}::${m.name}`).join(', ');
      throw new Error(
        `ratchet-host: plain method ${comp}::${name} not in sidecar` +
        (near ? ` (same name: ${near})` : ''));
    }
    return row;
  }
  // Sim cell + by-reference wrapper: construct-style
  // entry methods take &Sim, i.e. a cell containing the
  // sim cell address. Returns {sim, simRef}.
  makeSimRef() {
    const sim = this.alloc(64, 8);
    this.simNew(sim);
    const simRef = this.alloc(8, 8);
    this.writeU64(simRef, sim);
    return { sim, simRef };
  }

  // ---- allocator (host imports) ----
  alloc(size, align) {
    size = Number(size);
    align = Math.max(1, Number(align));
    this.allocStats.allocs += 1;
    this.allocStats.bytes += size;
    if (size === 0) return align; // dangling, non-null
    const rounded = alignUp(size, 16);
    const bucket = this.freeList.get(rounded);
    if (bucket && bucket.length && align <= 16) {
      const ptr = bucket.pop();
      this.u8().fill(0, ptr, ptr + rounded);
      return ptr;
    }
    const ptr = alignUp(this.bump, Math.max(align, 16));
    this.ensureCapacity(ptr + rounded);
    this.bump = ptr + rounded;
    this.u8().fill(0, ptr, ptr + rounded);
    return ptr;
  }
  free(ptr, size, align) {
    ptr = Number(ptr);
    size = Number(size);
    this.allocStats.frees += 1;
    if (!ptr || size === 0) return;
    // Never recycle non-heap pointers (dangling align
    // values, data-segment literals): handing one back
    // from alloc would zero live stack/data.
    if (ptr < this.heapBase || ptr >= this.bump) return;
    const rounded = alignUp(size, 16);
    if (!this.freeList.has(rounded)) this.freeList.set(rounded, []);
    const bucket = this.freeList.get(rounded);
    if (bucket.length < 4096) bucket.push(ptr);
  }
  realloc(ptr, oldSize, newSize, align) {
    this.allocStats.reallocs += 1;
    ptr = Number(ptr);
    oldSize = Number(oldSize);
    newSize = Number(newSize);
    if (newSize === 0) {
      this.free(ptr, oldSize, align);
      return Math.max(1, Number(align));
    }
    const next = this.alloc(newSize, align);
    const n = Math.min(oldSize, newSize);
    if (ptr && n) this.u8().copyWithin(next, ptr, ptr + n);
    this.free(ptr, oldSize, align);
    return next;
  }

  // ---- layouts ----
  computeLayouts() {
    const types = new Map();
    for (const t of this.runtime.types) {
      if (t.canonical) {
        types.set(t.key, {
          size: t.canonical.size,
          align: t.canonical.align,
          field_offsets: new Map(t.canonical.field_offsets),
        });
      }
    }
    const structs = new Map(this.runtime.structs.map((s) => [s.name, s]));
    const enums = new Map(this.runtime.enums.map((e) => [e.name, e]));
    const typeByKey = new Map(this.runtime.types.map((t) => [t.key, t]));
    const visiting = new Set();
    const layoutOfKey = (key) => {
      if (types.has(key)) return types.get(key);
      const t = typeByKey.get(key);
      if (!t) {
        // Handle/caller types may not appear in the
        // type table; their canonical size is fixed.
        if (/^(h|c|lc|probe)_/.test(key)) {
          const lay = { size: 16, align: 8, field_offsets: new Map() };
          types.set(key, lay);
          return lay;
        }
        return null;
      }
      if (visiting.has(key)) return null;
      visiting.add(key);
      const lay = layoutOfTy(t.ty);
      visiting.delete(key);
      if (lay) types.set(key, lay);
      return lay;
    };
    const structLayout = (name) => {
      const sd = structs.get(name);
      if (!sd || sd.is_generic) return null;
      let off = 0;
      let align = 1;
      const offsets = new Map();
      for (const f of sd.fields) {
        const fl = layoutOfKey(f.ty_key);
        if (!fl) return null;
        off = alignUp(off, fl.align);
        offsets.set(f.name, off);
        off += fl.size;
        align = Math.max(align, fl.align);
      }
      return { size: alignUp(off, align), align, field_offsets: offsets };
    };
    const tagged = (payload) => {
      if (!payload) return null;
      const poff = alignUp(4, payload.align);
      const align = Math.max(4, payload.align);
      return {
        size: alignUp(poff + payload.size, align),
        align,
        field_offsets: new Map(),
        payload_off: poff,
      };
    };
    const layoutOfTy = (ty) => {
      if (ty === 'Bool') return { size: 1, align: 1, field_offsets: new Map() };
      if (ty === 'Unit') return { size: 0, align: 1, field_offsets: new Map() };
      if (ty === 'String') return { size: 24, align: 8, field_offsets: new Map() };
      if (typeof ty !== 'object' || ty === null) return null;
      const [kind, v] = Object.entries(ty)[0];
      switch (kind) {
        case 'Int': {
          const size = v.bits / 8;
          return { size, align: size, field_offsets: new Map() };
        }
        case 'Float': {
          const size = v / 8;
          return { size, align: size, field_offsets: new Map() };
        }
        case 'Char': return { size: 4, align: 4, field_offsets: new Map() };
        case 'Bits': return { size: 64, align: 8, field_offsets: new Map() };
        case 'Opaque':
          if (v === 'Sim') return { size: SIM_SIZE, align: SIM_ALIGN, field_offsets: new Map() };
          if (String(v).includes('io::Error')) {
            return { size: IO_ERROR_SIZE, align: 8, field_offsets: new Map() };
          }
          return null;
        case 'Struct': return structLayout(v);
        case 'Enum': {
          const ed = enums.get(v);
          if (!ed || ed.is_generic) return null;
          let maxPayload = 0;
          let payloadAlign = 1;
          for (const variant of ed.variants) {
            let off = 0;
            let al = 1;
            for (const fty of variant.fields) {
              const fl = layoutOfTy(fty);
              if (!fl) return null;
              off = alignUp(off, fl.align);
              off += fl.size;
              al = Math.max(al, fl.align);
            }
            maxPayload = Math.max(maxPayload, alignUp(off, al));
            payloadAlign = Math.max(payloadAlign, al);
          }
          if (maxPayload === 0) return { size: 4, align: 4, field_offsets: new Map() };
          return tagged({ size: maxPayload, align: payloadAlign });
        }
        case 'Option': return tagged(layoutOfTy(v));
        case 'Result': {
          const a = layoutOfTy(v[0]);
          const b = layoutOfTy(v[1]);
          if (!a || !b) return null;
          return tagged({
            size: Math.max(a.size, b.size),
            align: Math.max(a.align, b.align),
          });
        }
        case 'Array': {
          const elem = layoutOfTy(v[0]);
          const len = v[1] && typeof v[1] === 'object' ? v[1].Const : null;
          if (!elem || len === null || len === undefined) return null;
          return { size: elem.size * len, align: elem.align, field_offsets: new Map() };
        }
        case 'Tuple': {
          let off = 0;
          let align = 1;
          const offsets = new Map();
          for (let i = 0; i < v.length; i++) {
            const fl = layoutOfTy(v[i]);
            if (!fl) return null;
            off = alignUp(off, fl.align);
            offsets.set(`f${i}`, off);
            off += fl.size;
            align = Math.max(align, fl.align);
          }
          return { size: alignUp(off, align), align, field_offsets: offsets };
        }
        case 'Vec': case 'VecDeque': case 'HashMap': {
          // Canonical container headers (batch 8a/8b):
          // Vec/String 24, VecDeque 32, HashMap 48.
          const size = kind === 'Vec' ? 24 : kind === 'VecDeque' ? 32 : 48;
          return { size, align: 8, field_offsets: new Map() };
        }
        case 'Box': case 'Ref': case 'RefMut':
          return { size: 8, align: 8, field_offsets: new Map() };
        case 'Slice': case 'Str':
          return { size: 16, align: 8, field_offsets: new Map() };
        case 'Caller': case 'LatencyCaller': case 'CompHandle': case 'Probe':
          return { size: 16, align: 8, field_offsets: new Map() };
        case 'Pending': case 'Next': case 'Poison': {
          const inner = layoutOfTy(v);
          if (!inner) return null;
          const flags = kind === 'Pending' ? 2 : 1;
          return {
            size: alignUp(inner.size + flags, inner.align),
            align: inner.align,
            field_offsets: new Map(),
          };
        }
        case 'PendingBatch': {
          const inner = layoutOfTy(v[0]);
          const len = v[1] && typeof v[1] === 'object' ? v[1].Const : null;
          if (!inner || len === null || len === undefined) return null;
          const lenOff = alignUp(len * inner.size, 8);
          return {
            size: lenOff + 16,
            align: Math.max(inner.align, 8),
            field_offsets: new Map(),
          };
        }
        default:
          return null;
      }
    };
    // Resolve every type key we can; the rest stay
    // unknown (unspecialized generics) and their layout
    // words are 0 — compiled code must not read them.
    this.unknownTypes = [];
    for (const t of this.runtime.types) {
      if (!layoutOfKey(t.key)) this.unknownTypes.push(t.key);
    }
    this.typeLayouts = types;
    return types;
  }

  layoutValue(field) {
    if (field.canonical_value !== null && field.canonical_value !== undefined) {
      return field.canonical_value;
    }
    // ty.<key>.size|.align, ty.<key>.f.<field>.off,
    // ty.<key>.f<i>.off / .size / .align (tuple fields)
    const m = field.key.match(/^ty\.(.+)\.(size|align)$/);
    if (m) {
      const lay = this.typeLayouts.get(m[1]);
      return lay ? lay[m[2]] : 0;
    }
    const fm = field.key.match(/^ty\.(.+)\.f\.([^.]+)\.off$/);
    if (fm) {
      const lay = this.typeLayouts.get(fm[1]);
      return lay?.field_offsets.get(fm[2]) ?? 0;
    }
    const tm = field.key.match(/^ty\.(.+)\.(f\d+)\.(off|size|align)$/);
    if (tm) {
      const lay = this.typeLayouts.get(tm[1]);
      if (!lay) return 0;
      if (tm[3] === 'off') return lay.field_offsets.get(tm[2]) ?? 0;
      const t = this.runtime.types.find((x) => x.key === tm[1]);
      const idx = Number(tm[2].slice(1));
      const elemTy = t?.ty?.Tuple?.[idx];
      if (!elemTy) return 0;
      // Recompute through the type table by key search:
      // tuple element layouts are canonical in practice.
      return 0;
    }
    return 0;
  }

  writeLayoutTable() {
    this.runtime.layout_fields.forEach((f, i) => {
      this.writeU64(this.descPtr + i * 8, this.layoutValue(f));
    });
  }

  typeLayout(key) {
    return this.typeLayouts.get(key) ?? null;
  }

  // ---- instantiation ----
  imports() {
    const host = this;
    const env = { memory: this.memory };
    const defs = {
      __cl_alloc: (size, align) => BigInt(host.alloc(size, align)),
      __cl_realloc: (ptr, oldSize, newSize, align) =>
        BigInt(host.realloc(ptr, oldSize, newSize, align)),
      __cl_free: (ptr, size, align) => host.free(ptr, size, align),
      __cl_host_add_named: (sim, name, comp, out, mPtr, mLen) =>
        host.hostAddNamed(Number(sim), Number(name), Number(comp),
          Number(out), Number(mPtr), Number(mLen)),
      __cl_host_bind: (...a) => host.hostBind(false, ...a.map(Number)),
      __cl_host_bind_latency: (...a) => host.hostBind(true, ...a.map(Number)),
      __cl_host_bind_declared: (...a) =>
        host.hostBind(false, ...a.map(Number), 'declared'),
      __cl_host_bind_contract: (...a) =>
        host.hostBind(false, ...a.map(Number), 'contract'),
      __cl_host_declare_external: (sim, caller) =>
        host.hostDeclareExternal(Number(sim), Number(caller)),
      __cl_host_elaborate: (sim, out) =>
        host.hostElaborate(Number(sim), Number(out)),
      __cl_host_trace_finish: (sim, out) =>
        host.hostTraceFinish(Number(sim), Number(out)),
      __cl_host_trace_range: (sim, start, stop) =>
        host.traceSetRanges(host.simAt(Number(sim)),
          [[Number(start), Number(stop)]]),
      __cl_host_trace_range_clear: (sim) =>
        host.traceSetRanges(host.simAt(Number(sim)), []),
      __cl_host_trace_ranges_from_spec: (sim, ptr, len, out) =>
        host.hostTraceRangesFromSpec(Number(sim), Number(ptr),
          Number(len), Number(out)),
      __cl_host_trace_range_from_env: (sim, out) =>
        host.hostTraceRangeFromEnv(Number(sim), Number(out)),
      __cl_host_sim_tap: (sim, caller, namePtr, nameLen, out, argSize, retSize) =>
        host.hostSimTap(Number(sim), Number(caller), Number(namePtr),
          Number(nameLen), Number(out), Number(argSize), Number(retSize)),
      __cl_host_tap_drain: (recv, out, eventSize, argSize, retSize) =>
        host.hostTapDrain(Number(recv), Number(out), Number(eventSize),
          Number(argSize), Number(retSize)),
      __cl_host_tap_len: (recv) => BigInt(host.hostTapLen(Number(recv))),
      __cl_host_tick: (sim) => host.tickSim(host.simAt(Number(sim)), null),
      // std::env::var: (name_ptr, name_len, out_string) ->
      // 0 Ok / 1 NotPresent / 2 NotUnicode. Node's
      // process.env values are already decoded strings, so
      // NotUnicode cannot arise here; a host without
      // process.env (browser) reports every var absent.
      // opts.env overrides the environment map.
      __cl_host_env_var: (namePtr, nameLen, out) => {
        const name = new TextDecoder().decode(
          host.readBytes(Number(namePtr), Number(nameLen)));
        if (name.includes('=') || name.includes('\0')) {
          throw new Error('std::env::var: key contains = or NUL');
        }
        const envMap = host.envMap ??
          (typeof process !== 'undefined' ? process.env : undefined);
        const value = envMap?.[name];
        if (value === undefined) return 1n;
        host.writeString(Number(out), String(value));
        return 0n;
      },
      ratchet_caller_unbound_into: (out) => host.callerUnbound(Number(out)),
      ratchet_sim_new_into: (out) => host.simNew(Number(out)),
      ratchet_sim_set_sched_seed: (sim, seed) => {
        const s = host.simAt(Number(sim));
        if (s.trace) throw new Error('set_sched_seed while tracing; trace_finish() first');
        s.seed = Number(seed);
        s.schedule = null;
      },
      ratchet_sim_tick_reset: (sim) => host.tickReset(host.simAt(Number(sim))),
      ratchet_sim_tick_with_ctx: (sim, ctx, fn) => {
        host.tickSim(host.simAt(Number(sim)),
          { ctx: Number(ctx), fn: Number(fn) });
        return 0;
      },
    };
    for (const imp of this.sidecar.imports) {
      if (defs[imp.name]) {
        env[imp.name] = defs[imp.name];
      } else if (this.formatShims.has(imp.name)) {
        const shim = this.formatShims.get(imp.name);
        env[imp.name] = (...args) =>
          host.hostFormat(shim, args.map(Number));
      } else {
        env[imp.name] = () => {
          throw new Error(
            `ratchet-host: no host implementation for import ${imp.name} ` +
            `(class ${imp.class ?? '?'}/${imp.op ?? '?'}); the model was not ` +
            `fully wired through the generic host imports`);
        };
      }
    }
    return { env };
  }

  attach(instance) {
    this.exports = instance.exports;
    if (this.exports.__cl_sp) {
      this.exports.__cl_sp.value = this.stackTop;
    }
    const table = this.exports.__cl_table;
    if (table) {
      for (let i = 0; i < table.length; i++) {
        const fn = table.get(i);
        if (fn && !this.tableIndex.has(fn)) this.tableIndex.set(fn, i);
      }
    }
    return this;
  }

  async instantiate(wasmBytes) {
    const { instance } = await WebAssembly.instantiate(wasmBytes, this.imports());
    return this.attach(instance);
  }

  fnIndex(symbol) {
    // Internal function index for call_indirect: slots
    // are imports, then defined (sidecar order), then
    // i32 export wrappers. The export of the same name
    // is the wrapper, whose signature does not match
    // compiled dispatch.
    if (!this.definedIndex) {
      this.definedIndex = new Map();
      (this.sidecar.defined ?? []).forEach((name, i) => {
        if (!this.definedIndex.has(name)) {
          this.definedIndex.set(name, (this.sidecar.imports?.length ?? 0) + i);
        }
      });
    }
    const idx = this.definedIndex.get(symbol);
    if (idx === undefined) {
      throw new Error(`ratchet-host: defined function ${symbol} missing`);
    }
    return idx;
  }

  callExport(symbol, args) {
    const fn = this.exports?.[symbol];
    if (!fn) throw new Error(`ratchet-host: export ${symbol} missing`);
    // Exports are i32<->i64 wrappers (wasm.rs).
    const fault = fn(...args.map((a) => Number(a)));
    if (fault !== 0) {
      const msg = this.faults.get(fault) ?? `CL fault ${fault}`;
      const e = new Error(msg);
      e.faultCode = fault;
      throw e;
    }
  }

  /// Call a plain method: (self, args..., out?, desc).
  /// argPtrs are addresses of canonical argument values;
  /// outSize 0 = unit return (no out parameter).
  callMethod(symbol, selfPtr, argPtrs, outSize) {
    const out = outSize > 0 ? this.alloc(outSize, 8) : null;
    const args = [selfPtr, ...argPtrs];
    if (out !== null) args.push(out);
    args.push(this.descPtr);
    this.callExport(symbol, args);
    return out;
  }

  // ---- Sim state ----
  simNew(out) {
    const id = this.nextSimId++;
    this.u8().fill(0, out, out + SIM_SIZE);
    this.writeU64(out, id);
    this.writeU64(out + 8, 0x5241544348455401n);
    this.sims.set(id, {
      id,
      comps: [], // {desc, instance, name, latencyStates: Map}
      externals: [], // {target, cell}
      witnesses: [],
      seed: null,
      schedule: null,
      nodeNames: [],
      cycle: 0,
      bindingSnapshot: null,
      boundGenChecked: 0,
      trace: null,
      traceGate: true,
      traceRanges: [],
    });
  }
  simAt(addr) {
    const id = this.readU64(addr);
    const sim = this.sims.get(id);
    if (!sim) throw new Error(`ratchet-host: Sim at ${addr} has unknown id ${id}`);
    return sim;
  }
  simById(id) {
    const sim = this.sims.get(id);
    if (!sim) throw new Error(`ratchet-host: unknown Sim id ${id}`);
    return sim;
  }

  callerUnbound(out) {
    const cell = this.alloc(ENTRY_OFFSET + RAW_BINDING_WORDS * 8, 8);
    // Entry epoch starts 0, index -1 (BindingEntry::unbound).
    this.writeI64(cell + ENTRY_OFFSET + 64, -1n);
    this.writeU64(out, cell);
    this.writeU64(out + 8, 0);
  }

  hostAddNamed(simAddr, nameAddr, compAddr, out, mPtr, mLen) {
    const sim = this.simAt(simAddr);
    if (sim.schedule) throw new Error('Sim::add_named after elaborate()');
    const mangled = new TextDecoder().decode(this.readBytes(mPtr, mLen));
    const desc = this.descriptors.get(mangled);
    if (!desc) throw new Error(`__cl_host_add_named: unknown component ${mangled}`);
    if (!desc.complete) {
      // Batch 13d: probes/contracts are descriptor
      // content; incomplete has no host form.
      const missing = [];
      if (!desc.hook_compiled) missing.push('hook trampolines');
      if (!desc.trace_covered) missing.push('trace sections');
      if (desc.instance_size === 0 && desc.fields.length > 0) missing.push('instance layout');
      throw new Error(
        `__cl_host_add_named ${mangled}: descriptor incomplete (${missing.join(', ') || 'see sidecar complete flag'})`);
    }
    const name = this.readString(nameAddr);
    const instance = this.alloc(desc.instance_size, desc.instance_align || 8);
    this.u8().copyWithin(instance, compAddr, compAddr + desc.instance_size);
    const compId = sim.comps.length;
    const latencyStates = new Map();
    for (const m of desc.methods) {
      if (!m.latency) continue;
      const cap = m.latency.kind === 'pipelined' ? m.latency.cycles + 1 : 1;
      const entries = this.alloc(cap * m.entry_stride, 8);
      const header = this.alloc(40, 8);
      const kindWord = m.latency.kind === 'pipelined' ? 0 : 1;
      this.writeU64(header, BigInt(m.latency.cycles) | (BigInt(kindWord) << 32n));
      this.writeU64(header + 24, cap);
      this.writeU64(header + 32, entries);
      latencyStates.set(m.name, header);
    }
    sim.comps.push({ desc, instance, name, latencyStates });
    // CompHandle {entry, epoch}; entry allocation with
    // raw words at +16 (instance/sim/comp/descriptor).
    const entry = this.alloc(64, 8);
    this.writeU64(entry + 16, instance);
    this.writeU64(entry + 24, sim.id);
    this.writeU64(entry + 32, compId);
    this.writeU64(entry + 40, desc.index + 1);
    this.writeU64(out, entry);
    this.writeU64(out + 8, 0);
  }

  hostBind(latency, caller, handle, compPtr, compLen, methPtr, methLen,
           index, argSize, retSize, keyPtr, keyLen, bindKind = null) {
    const compName = new TextDecoder().decode(this.readBytes(compPtr, compLen));
    const method = new TextDecoder().decode(this.readBytes(methPtr, methLen));
    const desc = this.descriptors.get(compName);
    if (!desc) throw new Error(`__cl_host_bind: unknown component ${compName}`);
    const md = desc.methods.find((m) => m.name === method);
    if (!md) throw new Error(`bind_raw: ${compName}.${method} not in descriptor`);
    if (!md.tramp_compiled) {
      throw new Error(`bind_raw: ${compName}.${method} trampolines missing`);
    }
    const entryAlloc = this.readU64(handle);
    const instance = this.readU64(entryAlloc + 16);
    const simId = this.readU64(entryAlloc + 24);
    const compId = this.readU64(entryAlloc + 32);
    const sim = this.simById(simId);
    const cell = this.readU64(caller);
    if (!cell) throw new Error('bind_raw: caller cell not constructed');
    const entry = cell + ENTRY_OFFSET;
    const epoch = this.readU64(entry + 8) + 1;
    const words = new Array(RAW_BINDING_WORDS).fill(0n);
    words[0] = 1n; // bound
    words[1] = BigInt(epoch);
    words[2] = BigInt(instance);
    words[3] = BigInt(this.fnIndex(md.call_symbol));
    words[4] = BigInt(this.fnIndex(md.rdy_symbol));
    words[5] = BigInt(this.descPtr);
    words[6] = BigInt(simId);
    words[7] = BigInt(compId);
    words[8] = BigInt(index); // i64, -1 = non-family
    words[9] = BigInt(argSize);
    words[10] = BigInt(retSize);
    // trace/tap hooks null; latency_ctx at word 17.
    if (latency) {
      const state = sim.comps[compId]?.latencyStates.get(method);
      if (!state) {
        throw new Error(
          `bind_latency_raw: ${compName}.${method} has no raw latency state (component not raw-registered)`);
      }
      words[17] = BigInt(state);
    }
    words[20] = BigInt(desc.index + 1); // descriptor
    words[21] = 1n; // RAW_FLAG_FRONTEND_TRAMPOLINE
    words.forEach((w, i) => this.writeI64(entry + i * 8, w));
    this.writeU64(caller + 8, epoch);
    this.boundGeneration += 1;
    // Batch 13d: declared/contract info rides the key
    // string slot (encodings in codegen generic_bind_info).
    let declared = null;
    let contract = null;
    if (bindKind) {
      const info = new TextDecoder().decode(this.readBytes(keyPtr, keyLen));
      if (bindKind === 'declared') {
        declared = {
          set_writes: [], consume_writes: [], payload_writes: [], reads: [],
        };
        for (const part of info.split(';')) {
          const eq = part.indexOf('=');
          if (eq < 0) continue;
          const list = part.slice(eq + 1);
          const names = list ? list.split(',') : [];
          const key = part.slice(0, eq);
          if (key === 'set') declared.set_writes = names;
          else if (key === 'consume') declared.consume_writes = names;
          else if (key === 'payload') declared.payload_writes = names;
          else if (key === 'reads') declared.reads = names;
        }
      } else {
        const [iface, cmethod, boundStr = ''] = info.split('|');
        if (cmethod !== method) {
          throw new Error(
            `bind: contract caller for ${iface}.${cmethod} bound to method \`${method}\` (contract method name must match) (§3 API/impl)`);
        }
        contract = {
          interface: iface,
          method: cmethod,
          bound: boundStr ? boundStr.split(',').map((kv) => {
            const eq = kv.indexOf('=');
            return [kv.slice(0, eq), kv.slice(eq + 1)];
          }) : [],
        };
      }
    }
    this.bindRecords.set(cell, {
      cell,
      target: { sim: simId, comp: compId, method, index: index < 0 ? null : index },
      desc: compName,
      argSize, retSize, latency, declared, contract,
    });
  }

  hostDeclareExternal(simAddr, caller) {
    const sim = this.simAt(simAddr);
    if (sim.schedule) throw new Error('declare_external after elaborate()');
    const cell = this.readU64(caller);
    const rec = this.bindRecords.get(cell);
    if (!rec) {
      throw new Error('declare_external on an unbound Caller; bind first');
    }
    if (rec.target.sim !== sim.id) {
      throw new Error(
        `declare_external: caller is bound to ${rec.target.comp}.${rec.target.method} on a component registered in a different Sim`);
    }
    const existing = sim.externals.findIndex((e) =>
      e.target.comp === rec.target.comp &&
      e.target.method === rec.target.method &&
      e.target.index === rec.target.index);
    if (existing < 0) {
      sim.externals.push({ target: { ...rec.target }, cell });
    }
  }

  // Caller-field cells of a registered component, in
  // registration order: [{name, elem, cell}].
  callerFieldCells(comp) {
    const out = [];
    for (const cf of comp.desc.caller_fields) {
      if (cf.offset === null) {
        throw new Error(`caller field ${comp.desc.mangled}.${cf.name} offset unknown`);
      }
      if (cf.elems === 0) {
        // Vec<Caller>: header {cap, ptr, len}.
        const ptr = this.readU64(comp.instance + cf.offset + 8);
        const len = this.readU64(comp.instance + cf.offset + 16);
        for (let i = 0; i < len; i++) {
          out.push({ name: cf.name, elem: i, cell: this.readU64(ptr + i * 16) });
        }
      } else if (cf.elems === 1) {
        out.push({
          name: cf.name, elem: null,
          cell: this.readU64(comp.instance + cf.offset),
        });
      } else {
        for (let i = 0; i < cf.elems; i++) {
          out.push({
            name: cf.name, elem: i,
            cell: this.readU64(comp.instance + cf.offset + i * 16),
          });
        }
      }
    }
    return out;
  }

  checkBoundCallers(sim) {
    const known = new Set();
    for (const comp of sim.comps) {
      for (const cf of this.callerFieldCells(comp)) known.add(cf.cell);
    }
    for (const e of sim.externals) known.add(e.cell);
    for (const rec of this.bindRecords.values()) {
      if (rec.target.sim !== sim.id || known.has(rec.cell)) continue;
      const t = rec.target;
      const name = t.comp < sim.comps.length
        ? `${sim.comps[t.comp].desc.name}.${t.method}`
        : `component#${t.comp}.${t.method}`;
      throw new ElabError(
        `a bound Caller interface to ${name} is not a #[caller] field of any component registered in this Sim and was not declared external: its owning component was constructed and bound but never added with sim.add(...), so it would be silently absent from tick (or the Caller is a plain field, not #[caller])`);
    }
  }

  elabInput(sim) {
    const comps = [];
    const actions = [];
    const methods = [];
    const callerFields = [];
    sim.comps.forEach((comp, ci) => {
      const desc = comp.desc;
      const fields = desc.fields.map((f) => {
        const embedded = [];
        const handle = f.ty_key.startsWith('h_');
        if (handle && f.shape === 'single' && f.offset !== null) {
          const entryAlloc = this.readU64(comp.instance + f.offset);
          if (entryAlloc) {
            embedded.push({
              kind: 'handle',
              sim: this.readU64(entryAlloc + 24),
              comp: this.readU64(entryAlloc + 32),
            });
          }
        }
        return {
          name: f.name,
          class: f.class,
          vis: f.vis,
          shape_len: f.shape === 'single' ? 1
            : f.shape_len > 0 ? f.shape_len
            : this.vecLen(comp, f),
          single: f.shape === 'single',
          batch: f.batch,
          handle,
          embedded,
        };
      });
      // Synthetic latency queue-state fields.
      for (const m of desc.methods) {
        if (!m.latency) continue;
        const field = `__latency_${m.name}`;
        if (!fields.some((f) => f.name === field)) {
          fields.push({
            name: field, class: 'latency', vis: null, shape_len: 1,
            single: true, batch: false, handle: false, embedded: [],
          });
        }
      }
      const contracts = desc.contracts ?? this.componentsByName.get(desc.mangled)?.contracts ?? [];
      comps.push({
        name: desc.name,
        synth: desc.synth ?? 'none',
        fields,
        interfaces: contracts.map((c) => ({
          interface: c.interface, method: c.method, bound: c.bound,
        })),
      });
      for (const a of desc.actions) {
        actions.push({
          comp: ci, name: a.name, kind: a.kind,
          summary: decodeSummaryRefs(a.summary_refs),
        });
      }
      for (const m of desc.methods) {
        methods.push({
          comp: ci, name: m.name,
          summary: decodeSummaryRefs(m.summary_refs),
          guard: decodeSummaryRefs(m.guard_summary_refs),
          vis: m.vis, family: m.family,
          latency: m.latency ? [m.latency.cycles, m.latency.kind] : null,
        });
      }
      for (const cf of this.callerFieldCells(comp)) {
        const rec = cf.cell ? this.bindRecords.get(cf.cell) : null;
        callerFields.push({
          comp: ci, name: cf.name, elem: cf.elem,
          target: rec ? { ...rec.target } : null,
          declared: rec?.declared ?? null,
          contract: rec?.contract ?? null,
        });
      }
    });
    return {
      sim_id: sim.id,
      comps, actions, methods,
      caller_fields: callerFields,
      externals: sim.externals.map((e) => ({ ...e.target })),
      external_declared: sim.externals.map((e) => this.bindRecords.get(e.cell)?.declared ?? null),
      witnesses: sim.witnesses,
      seed: sim.seed,
    };
  }

  vecLen(comp, field) {
    if (field.offset === null) return 0;
    return this.readU64(comp.instance + field.offset + 16);
  }

  elaborateSim(sim) {
    if (sim.trace) {
      throw new ElabError('elaborate() while an FST trace is active; trace_finish() first');
    }
    this.checkBoundCallers(sim);
    sim.boundGenChecked = this.boundGeneration;
    const input = this.elabInput(sim);
    const out = elaborate(input);
    sim.schedule = out.order;
    sim.nodeNames = out.node_names;
    sim.actions = input.actions;
    sim.bindingSnapshot = [];
    sim.comps.forEach((comp, ci) => {
      for (const cf of this.callerFieldCells(comp)) {
        const rec = cf.cell ? this.bindRecords.get(cf.cell) : null;
        sim.bindingSnapshot.push({
          comp: ci, name: cf.name, elem: cf.elem,
          target: rec ? { ...rec.target } : null,
        });
      }
    });
    return out;
  }

  hostElaborate(simAddr, out) {
    const sim = this.simAt(simAddr);
    // Result<(), String>: tag u32 @0, payload @8.
    this.u8().fill(0, out, out + 32);
    try {
      this.elaborateSim(sim);
      this.dv().setUint32(out, 0, true);
    } catch (e) {
      this.dv().setUint32(out, 1, true);
      this.writeString(out + 8, e.message);
    }
  }

  checkBindingsUnchanged(sim) {
    let i = 0;
    sim.comps.forEach((comp, ci) => {
      for (const cf of this.callerFieldCells(comp)) {
        const snap = sim.bindingSnapshot[i++];
        const rec = cf.cell ? this.bindRecords.get(cf.cell) : null;
        const cur = rec ? rec.target : null;
        const same = (cur === null && snap.target === null) ||
          (cur && snap.target && cur.sim === snap.target.sim &&
           cur.comp === snap.target.comp &&
           cur.method === snap.target.method &&
           cur.index === snap.target.index);
        if (!same) {
          throw new Error(
            `CL hard error: caller field ${comp.desc.name}.${cf.name} was rebound after elaborate(); re-elaborate`);
        }
      }
    });
    if (this.boundGeneration !== sim.boundGenChecked) {
      try {
        this.checkBoundCallers(sim);
      } catch (e) {
        throw new Error(`CL hard error: elaboration error: ${e.message}`);
      }
      sim.boundGenChecked = this.boundGeneration;
    }
  }

  runTrampoline(symbol, instance) {
    this.callExport(symbol, [instance, this.descPtr]);
  }

  applyProbeForces(sim, atEnd) {
    for (const comp of sim.comps) {
      for (const pr of comp.desc.probes) {
        if (pr.apply_at_end !== atEnd) continue;
        if (this.layers.get(pr.layer) === false) continue;
        if (pr.apply_symbol) this.runTrampoline(pr.apply_symbol, comp.instance);
      }
    }
  }

  sampleProbes(sim) {
    for (const comp of sim.comps) {
      for (const pr of comp.desc.probes) {
        if (this.layers.get(pr.layer) === false) continue;
        if (pr.sample_symbol) this.runTrampoline(pr.sample_symbol, comp.instance);
      }
    }
  }

  tickSim(sim, closure) {
    if (!sim.schedule) throw new Error('Sim::tick before elaborate()');
    if (closure && sim.externals.length === 0) {
      throw new Error(
        'CL hard error: testbench closure but no external interface declared; call declare_external() for each testbench-called interface');
    }
    this.checkBindingsUnchanged(sim);
    this.refreshTraceGate(sim);
    for (const ctx of sim.taps ?? []) this.writeU64(ctx + 40, sim.cycle);
    // COMMIT
    for (const comp of sim.comps) {
      if (comp.desc.auto_commit_symbol) {
        this.runTrampoline(comp.desc.auto_commit_symbol, comp.instance);
      }
    }
    sim.comps.forEach((comp, ci) => {
      for (const a of comp.desc.actions) {
        if (a.kind === 'commit') this.runTrampoline(a.exec_symbol, comp.instance);
      }
      void ci;
    });
    for (const comp of sim.comps) {
      if (comp.desc.clear_symbol) {
        this.runTrampoline(comp.desc.clear_symbol, comp.instance);
      }
    }
    this.applyProbeForces(sim, false);
    // ONCE (serial schedule)
    let singleRan = false;
    const dummy = this.alloc(8, 8);
    for (const node of sim.schedule) {
      if (node.external !== undefined) {
        if (closure && !singleRan) {
          const fn = this.exports.__cl_table.get(closure.fn);
          const fault = Number(fn(BigInt(closure.ctx), BigInt(dummy)));
          if (fault !== 0) {
            const e = new Error(this.faults.get(fault) ?? `CL fault ${fault}`);
            e.faultCode = fault;
            throw e;
          }
          singleRan = true;
        }
      } else {
        const a = sim.actions[node.action];
        const comp = sim.comps[a.comp];
        const descAction = comp.desc.actions.find((x) => x.name === a.name);
        this.runTrampoline(descAction.exec_symbol, comp.instance);
      }
    }
    this.free(dummy, 8, 8);
    this.applyProbeForces(sim, true);
    // Latency advance at the tick boundary.
    for (const comp of sim.comps) {
      for (const m of comp.desc.methods) {
        if (m.latency && m.advance_symbol) {
          const state = comp.latencyStates.get(m.name);
          this.callExport(m.advance_symbol, [state, this.descPtr]);
        }
      }
    }
    this.sampleProbes(sim);
    this.traceSample(sim, sim.cycle);
    sim.cycle += 1;
  }

  tickReset(sim) {
    if (!sim.schedule) throw new Error('Sim::tick_reset before elaborate()');
    this.checkBindingsUnchanged(sim);
    this.refreshTraceGate(sim);
    for (const comp of sim.comps) {
      for (const pr of comp.desc.probes) {
        if (pr.clear_force_symbol) {
          this.runTrampoline(pr.clear_force_symbol, comp.instance);
        }
      }
      for (const m of comp.desc.methods) {
        if (m.latency && m.clear_symbol) {
          const state = comp.latencyStates.get(m.name);
          this.callExport(m.clear_symbol, [state, this.descPtr]);
        }
      }
    }
    for (const comp of sim.comps) {
      if (comp.desc.reset_symbol) {
        this.runTrampoline(comp.desc.reset_symbol, comp.instance);
      }
    }
    this.sampleProbes(sim);
    this.traceSample(sim, sim.cycle);
    sim.cycle += 1;
  }

  setLayer(name, on) {
    this.layers.set(name, !!on);
  }

  // ---- format ----
  hostFormat(shim, args) {
    const out = args[args.length - 1];
    const argPtrs = args.slice(0, -1);
    const text = formatRust(this, shim.format, shim.arg_ty_keys, argPtrs);
    this.writeString(out, text);
  }

  // ---- KDB ----
  /// KDB design-database bytes for an elaborated Sim
  /// (hierarchy + signal/driver tracing for WHAT, the
  /// companion to the FST trace; see kdb.mjs for why
  /// this is generated from elaborated host state, not
  /// at frontend emit time). Call after elaborateSim,
  /// typically before ticking; write the bytes to
  /// build/design.kdb next to dump.fst.
  emitKdb(sim, project) {
    return emitKdb(this, sim, project);
  }

  /// Owned design snapshot of an elaborated Sim (the
  /// input emitKdb consumes; JS form of
  /// ratchet::design::DesignSnapshot).
  designSnapshot(sim) {
    return designSnapshot(this, sim);
  }

  // ---- trace ----
  startTrace(sim, path, opts = {}) {
    if (sim.trace) {
      throw new Error('trace_fst: a trace is already active; trace_finish() first');
    }
    if (!sim.schedule) {
      throw new Error(
        'trace_fst before elaborate(); elaborate first so bindings are known');
    }
    const layout = this.traceLayout(sim);
    const writer = new FstWriter(path, layout.defs, {
      ...opts, startTime: sim.cycle, scopeComponent: layout.scopeComponent,
    });
    sim.trace = { writer, layout, path, error: null, samples: 0 };
    this.installTraceHooks(sim, layout);
    return layout;
  }

  traceLayout(sim) {
    // Component scope paths: instance name (dots nest)
    // or type name; duplicates disambiguated _0/_1.
    const basePaths = sim.comps.map((comp) =>
      (comp.name || comp.desc.name).split('.'));
    const counts = new Map();
    for (const p of basePaths) {
      const k = p.join('\0');
      counts.set(k, (counts.get(k) ?? 0) + 1);
    }
    const seen = new Map();
    const compPaths = basePaths.map((p) => {
      const k = p.join('\0');
      if (counts.get(k) > 1) {
        const n = seen.get(k) ?? 0;
        seen.set(k, n + 1);
        return [...p.slice(0, -1), `${p[p.length - 1]}_${n}`];
      }
      return p;
    });
    const defs = [];
    const fieldSections = []; // {comp, section, counts}
    sim.comps.forEach((comp, ci) => {
      const byField = new Map();
      for (const sec of comp.desc.trace_fields) {
        if (!byField.has(sec.name)) byField.set(sec.name, []);
        byField.get(sec.name).push(sec);
      }
      for (const f of comp.desc.fields) {
        const sections = byField.get(f.name);
        if (!sections) continue;
        for (const sec of sections) {
          const frozen = sectionCounts(this, comp, sec);
          fieldSections.push({ comp, section: sec, counts: frozen });
          expandSectionDefs(sec, frozen, compPaths[ci], defs);
        }
      }
    });
    // Interfaces: distinct bound targets reached through
    // registered caller fields or declared externals,
    // sorted by (comp, method, index); scope is the
    // target component path + method[index] (mirrors
    // Sim::trace_layout).
    const cells = [];
    const seenCells = new Set();
    const addCell = (cell) => {
      if (cell && !seenCells.has(cell)) {
        seenCells.add(cell);
        cells.push(cell);
      }
    };
    for (const comp of sim.comps) {
      for (const cf of this.callerFieldCells(comp)) addCell(cf.cell);
    }
    for (const e of sim.externals) addCell(e.cell);
    const targets = [];
    for (const cell of cells) {
      const rec = this.bindRecords.get(cell);
      if (!rec) continue;
      const t = rec.target;
      if (!targets.some((x) => x.comp === t.comp && x.method === t.method &&
          x.index === t.index)) {
        targets.push(t);
      }
    }
    targets.sort((a, b) =>
      a.comp - b.comp ||
      (a.method < b.method ? -1 : a.method > b.method ? 1 : 0) ||
      ((a.index ?? -1) - (b.index ?? -1)));
    const interfaces = [];
    const scopeComponent = new Map();
    sim.comps.forEach((comp, ci) => {
      scopeComponent.set(compPaths[ci].join('\0'), comp.desc.name);
    });
    for (const t of targets) {
      const targetComp = sim.comps[t.comp];
      const md = targetComp.desc.methods.find((m) => m.name === t.method);
      const base = [...compPaths[t.comp],
        t.index === null ? t.method : `${t.method}[${t.index}]`];
      const ifaceCells = cells.filter((cell) => {
        const rec = this.bindRecords.get(cell);
        return rec && rec.target.comp === t.comp &&
          rec.target.method === t.method && rec.target.index === t.index;
      });
      const iface = {
        target: t, cells: ifaceCells, md, targetComp,
        capture: { fired: false, arg: null, ret: null, gate: 0, ctx: 0 },
      };
      defs.push({ path: [...base, 'rdy'], width: 1, kind: 1, enum_names: null });
      defs.push({ path: [...base, 'call'], width: 1, kind: 1, enum_names: null });
      for (const leaf of md.arg_leaves) defs.push(leafDef(base, leaf));
      for (const leaf of md.ret_leaves) defs.push(leafDef(base, leaf));
      if (md.latency) {
        defs.push({ path: [...base, 'resp_valid'], width: 1, kind: 1, enum_names: null });
        for (const leaf of md.resp_leaves) defs.push(leafDef(base, leaf));
      }
      interfaces.push(iface);
    }
    return { compPaths, defs, fieldSections, interfaces, scopeComponent };
  }

  installTraceHooks(sim, layout) {
    // Install the compiled trace capture hooks
    // (__cl_trace_pre/post, batch 12c) into every cell
    // bound to each interface target. Capture ctx
    // (host-owned u64 words): gate, fired, arg_buf,
    // ret_buf. Arg/ret buffers sized from the binding
    // entry arg_size/ret_size words.
    const pre = this.fnIndex('__cl_trace_pre');
    const post = this.fnIndex('__cl_trace_post');
    for (const iface of layout.interfaces) {
      const entry0 = iface.cells[0] + ENTRY_OFFSET;
      const argSize = this.readU64(entry0 + 72);
      const retSize = this.readU64(entry0 + 80);
      const ctx = this.alloc(32, 8);
      const argBuf = this.alloc(Math.max(argSize, 1), 8);
      const retBuf = this.alloc(Math.max(retSize, 1), 8);
      this.writeU64(ctx + 16, argBuf);
      this.writeU64(ctx + 24, retBuf);
      iface.capture.ctx = ctx;
      iface.capture.arg = argSize > 0 ? argBuf : null;
      iface.capture.ret = retSize > 0 ? retBuf : null;
      iface.capture.fired = false;
      // x-fill until first capture (typed capture starts
      // as x leaves; leaf sampling over 0x78 bytes would
      // not read as x, so track captured-ness separately).
      iface.capture.captured = false;
      for (const cell of iface.cells) {
        const entry = cell + ENTRY_OFFSET;
        this.writeU64(entry + 88, ctx);
        this.writeU64(entry + 96, pre);
        this.writeU64(entry + 104, post);
      }
    }
    this.refreshTraceGate(sim);
  }

  uninstallTraceHooks(sim, layout) {
    for (const iface of layout.interfaces) {
      if (iface.capture.ctx) this.writeU64(iface.capture.ctx, 0);
      for (const cell of iface.cells) {
        const entry = cell + ENTRY_OFFSET;
        // Only clear words still pointing at our ctx (a
        // rebind during trace would have rewritten the
        // whole entry; checkBindingsUnchanged faults on
        // that at the next tick).
        if (this.readU64(entry + 88) === iface.capture.ctx) {
          this.writeU64(entry + 88, 0);
          this.writeU64(entry + 96, 0);
          this.writeU64(entry + 104, 0);
        }
      }
    }
    void sim;
  }

  refreshTraceGate(sim) {
    if (!sim.trace) return;
    const on = !sim.trace.error && this.traceEffective(sim, sim.cycle);
    for (const iface of sim.trace.layout.interfaces) {
      if (iface.capture.ctx) {
        this.writeU64(iface.capture.ctx, on ? 1 : 0);
      }
    }
  }

  traceEnable(sim, on) {
    sim.traceGate = !!on;
    this.refreshTraceGate(sim);
  }

  traceSetRanges(sim, ranges) {
    const rs = ranges.map(([a, b]) => {
      if (!(a < b)) {
        throw new Error(
          `trace_range: start_cycle ${a} must be < stop_cycle ${b} (window is [start, stop); use trace_range_clear() for unrestricted)`);
      }
      return [a, b];
    }).sort((x, y) => x[0] - y[0]);
    const merged = [];
    for (const [a, b] of rs) {
      const last = merged[merged.length - 1];
      if (last && a <= last[1]) last[1] = Math.max(last[1], b);
      else merged.push([a, b]);
    }
    sim.traceRanges = merged;
    this.refreshTraceGate(sim);
  }

  traceSample(sim, cycle) {
    const trace = sim.trace;
    if (!trace) return;
    if (trace.error || !this.traceEffective(sim, cycle)) {
      for (const iface of trace.layout.interfaces) {
        iface.capture.fired = false;
        if (iface.capture.ctx) this.writeU64(iface.capture.ctx + 8, 0);
      }
      return;
    }
    try {
      const values = [];
      for (const { comp, section, counts } of trace.layout.fieldSections) {
        sampleSection(this, comp, section, counts, values);
      }
      for (const iface of trace.layout.interfaces) {
        this.sampleInterface(sim, iface, values);
      }
      trace.writer.sample(cycle, values);
      trace.samples += 1;
    } catch (e) {
      trace.error = e.message;
      this.refreshTraceGate(sim);
    }
  }

  sampleInterface(sim, iface, values) {
    const { md, targetComp } = iface;
    // rdy sampled at end of tick; a faulting guard
    // dumps x rather than disturbing the simulation.
    let rdyLeaf = leafX(1);
    try {
      const entry = iface.cells[0] + ENTRY_OFFSET;
      const index = iface.target.index === null ? -1 : iface.target.index;
      const code = this.exports[md.rdy_symbol](
        targetComp.instance, index, this.descPtr, entry);
      if (code >= 0) rdyLeaf = leafBool(code === 1);
    } catch { /* x */ }
    values.push(rdyLeaf);
    const cap = iface.capture;
    this.readCapture(iface);
    values.push(leafBool(cap.fired));
    cap.fired = false;
    if (cap.ctx) this.writeU64(cap.ctx + 8, 0);
    // Arg/ret leaves retain the last captured values
    // (x until the first captured call).
    for (const leaf of md.arg_leaves) {
      values.push(cap.captured && cap.arg !== null
        ? leafValue(this, leaf, cap.arg) : leafX(leaf.width));
    }
    for (const leaf of md.ret_leaves) {
      values.push(cap.captured && cap.ret !== null
        ? leafValue(this, leaf, cap.ret) : leafX(leaf.width));
    }
    if (md.latency) {
      const state = targetComp.latencyStates.get(md.name);
      const len = this.readU64(state + 16);
      const head = this.readU64(state + 8);
      const entries = this.readU64(state + 32);
      const countdown = len > 0
        ? this.dv().getUint32(entries + head * md.entry_stride, true)
        : 1;
      const valid = len > 0 && countdown === 0;
      values.push(leafBool(valid));
      for (const leaf of md.resp_leaves) {
        values.push(valid
          ? leafValue(this, leaf,
              entries + head * md.entry_stride + md.payload_off)
          : leafX(leaf.width));
      }
    }
    void sim;
  }

  readCapture(iface) {
    const cap = iface.capture;
    if (!cap.ctx) return;
    cap.fired = this.readU64(cap.ctx + 8) !== 0;
    if (cap.fired) cap.captured = true;
  }

  traceEffective(sim, cycle) {
    if (!sim.traceGate) return false;
    if (!sim.traceRanges.length) return true;
    return sim.traceRanges.some(([a, b]) => cycle >= a && cycle < b);
  }

  finishTrace(sim) {
    if (!sim.trace) return null;
    const trace = sim.trace;
    sim.trace = null;
    this.uninstallTraceHooks(sim, trace.layout);
    // WHAT browser patch: the FST is returned as bytes (the
    // vendored FstWriter is in-memory; startTrace's path is a
    // label only, nothing touches a filesystem).
    const bytes = trace.writer.finish();
    if (trace.error) throw new Error(trace.error);
    return bytes;
  }

  hostTraceFinish(simAddr, out) {
    const sim = this.simAt(simAddr);
    // Result<(), io::Error>: tag @0, payload @8 (host
    // io::Error = String header at payload).
    this.u8().fill(0, out, out + 40);
    try {
      this.finishTrace(sim);
      this.dv().setUint32(out, 0, true);
    } catch (e) {
      this.dv().setUint32(out, 1, true);
      this.writeString(out + 8, e.message);
    }
  }

  // Parse "start:stop,..." as ratchet's
  // parse_trace_range_spec; throws Error with its message.
  parseTraceSpec(spec) {
    const ranges = [];
    for (const raw of spec.split(',')) {
      const part = raw.trim();
      if (!part) continue;
      const colon = part.indexOf(':');
      if (colon < 0) {
        throw new Error(`trace range "${part}": expected start:stop`);
      }
      const bound = (s, dflt) => {
        const t = s.trim();
        if (!t) return dflt;
        if (!/^\d+$/.test(t)) {
          throw new Error(
            `trace range "${part}": bad cycle number "${t}"`);
        }
        return Number(t);
      };
      const start = bound(part.slice(0, colon), 0);
      const stop = bound(part.slice(colon + 1), Number.MAX_SAFE_INTEGER);
      if (start >= stop) {
        throw new Error(
          `trace range "${part}": start ${start} must be < stop ${stop} ([start, stop))`);
      }
      ranges.push([start, stop]);
    }
    return ranges;
  }

  hostTraceRangesFromSpec(simAddr, ptr, len, out) {
    const sim = this.simAt(simAddr);
    this.u8().fill(0, out, out + 40);
    try {
      const spec = new TextDecoder().decode(this.readBytes(ptr, len));
      this.traceSetRanges(sim, this.parseTraceSpec(spec));
    } catch (e) {
      this.dv().setUint32(out, 1, true);
      this.writeString(out + 8, e.message);
    }
  }

  hostTraceRangeFromEnv(simAddr, out) {
    const sim = this.simAt(simAddr);
    this.u8().fill(0, out, out + 40);
    const envMap = this.envMap ??
      (typeof process !== 'undefined' ? process.env : undefined);
    const spec = envMap?.RATCHET_TRACE_RANGE;
    if (spec === undefined) return; // Ok(false)
    try {
      this.traceSetRanges(sim, this.parseTraceSpec(String(spec)));
      this.u8()[out + 8] = 1; // Ok(true)
    } catch (e) {
      this.dv().setUint32(out, 1, true);
      this.writeString(out + 8, `RATCHET_TRACE_RANGE: ${e.message}`);
    }
  }

  // Monitor taps: receiver blob ctx pointer at 0, name
  // String header at 16. Ctx words {buf, len, cap,
  // arg_size, ret_size, cycle, event_size}; compiled
  // __cl_tap_pre/post hooks maintain the queue.
  hostSimTap(simAddr, callerAddr, namePtr, nameLen, out, argSize, retSize) {
    const sim = this.simAt(simAddr);
    const cell = this.readU64(callerAddr);
    if (!cell) throw new Error('Sim::tap on an unbound Caller; bind first');
    const entry = cell + ENTRY_OFFSET;
    if (!this.readU64(entry)) {
      throw new Error('Sim::tap on an unbound Caller; bind first');
    }
    if (this.readU64(entry + 48) !== sim.id) {
      throw new Error('Sim::tap: caller bound in a different Sim');
    }
    if (this.readU64(entry + 120)) {
      throw new Error('Sim::tap: caller already has a tap installed');
    }
    const eventSize = 8 + ((argSize + 7) & ~7) + ((retSize + 7) & ~7);
    const ctx = this.alloc(56, 8);
    this.u8().fill(0, ctx, ctx + 56);
    this.writeU64(ctx + 24, argSize);
    this.writeU64(ctx + 32, retSize);
    this.writeU64(ctx + 40, sim.cycle);
    this.writeU64(ctx + 48, eventSize);
    this.writeU64(entry + 112, ctx);
    this.writeU64(entry + 120, this.fnIndex('__cl_tap_pre'));
    this.writeU64(entry + 128, this.fnIndex('__cl_tap_post'));
    (sim.taps ??= []).push(ctx);
    this.u8().fill(0, out, out + 64);
    this.writeU64(out, ctx);
    const name = new TextDecoder().decode(this.readBytes(namePtr, nameLen));
    this.writeString(out + 16, name);
  }

  hostTapDrain(recvAddr, out, eventSize, argSize, retSize) {
    void argSize;
    void retSize;
    const ctx = this.readU64(recvAddr);
    if (!ctx) throw new Error('TapReceiver::drain on an empty receiver');
    if (this.readU64(ctx + 48) !== eventSize) {
      throw new Error('TapReceiver::drain event size mismatch');
    }
    const buf = this.readU64(ctx);
    const len = this.readU64(ctx + 8);
    const cap = this.readU64(ctx + 16);
    this.writeU64(out, cap);
    this.writeU64(out + 8, buf || 8);
    this.writeU64(out + 16, len);
    this.writeU64(ctx, 0);
    this.writeU64(ctx + 8, 0);
    this.writeU64(ctx + 16, 0);
  }

  hostTapLen(recvAddr) {
    const ctx = this.readU64(recvAddr);
    return ctx ? this.readU64(ctx + 8) : 0;
  }
}

function leafDef(base, leaf) {
  const path = leaf.path ? [...base, ...leaf.path.split('.')] : [...base];
  return {
    path,
    width: leaf.width,
    kind: leaf.kind,
    enum_names: leaf.enum_names?.length ? leaf.enum_names : null,
  };
}

function sectionCounts(host, comp, sec) {
  // Vec dimension count frozen from live length.
  return sec.repeats.map((r) => {
    if (r.count !== null) return r.count;
    return host.readU64(comp.instance + sec.base_offset + 16);
  });
}

function expandSectionDefs(sec, counts, compPath, defs) {
  const dims = sec.repeats.length;
  const indices = new Array(dims).fill(0);
  const walk = (d) => {
    if (d === dims) {
      for (const leaf of sec.leaves) {
        let p = leaf.path;
        indices.forEach((idx, i) => {
          p = p.replaceAll(`{${i}}`, String(idx));
        });
        defs.push({
          path: p ? [...compPath, ...p.split('.')] : [...compPath],
          width: leaf.width,
          kind: leaf.kind,
          enum_names: leaf.enum_names?.length ? leaf.enum_names : null,
        });
      }
      return;
    }
    for (let i = 0; i < counts[d]; i++) {
      indices[d] = i;
      walk(d + 1);
    }
  };
  walk(0);
}

function sampleSection(host, comp, sec, counts, values) {
  const dims = sec.repeats.length;
  const indices = new Array(dims).fill(0);
  // Presence (raw_section_sample): vec shrink x-fills
  // the tail past the live length; batch entries past
  // the written word are x.
  let presentLimit = Infinity;
  if (sec.repeat_kind === 2) {
    presentLimit = host.readU64(comp.instance + sec.base_offset + 16);
  } else if (sec.repeat_kind === 3) {
    presentLimit = host.readU64(comp.instance + sec.aux_offset);
  }
  const walk = (d, base) => {
    if (d === dims) {
      const present = (indices[0] ?? 0) < presentLimit;
      for (const leaf of sec.leaves) {
        values.push(present
          ? leafValue(host, leaf, base)
          : leafX(leaf.width));
      }
      return;
    }
    const stride = sec.repeats[d].stride;
    for (let i = 0; i < counts[d]; i++) {
      indices[d] = i;
      walk(d + 1, base + i * stride);
    }
  };
  let base;
  if (sec.repeat_kind === 2) {
    // Vec: data ptr at instance+base+8.
    base = host.readU64(comp.instance + sec.base_offset + 8);
  } else {
    base = comp.instance + sec.base_offset;
  }
  walk(0, base);
}

// ---- Rust format! subset ----
export function formatRust(host, fmt, argTyKeys, argPtrs) {
  let out = '';
  let argi = 0;
  let i = 0;
  while (i < fmt.length) {
    const c = fmt[i];
    if (c === '{') {
      if (fmt[i + 1] === '{') { out += '{'; i += 2; continue; }
      const close = fmt.indexOf('}', i);
      if (close < 0) throw new Error(`format!: unclosed brace in ${fmt}`);
      const spec = fmt.slice(i + 1, close);
      const colon = spec.indexOf(':');
      const posPart = colon >= 0 ? spec.slice(0, colon) : spec;
      const fmtSpec = colon >= 0 ? spec.slice(colon + 1) : '';
      const idx = posPart === '' ? argi++ : Number(posPart);
      if (Number.isNaN(idx) || idx >= argPtrs.length) {
        throw new Error(`format!: arg index ${posPart} out of range in ${fmt}`);
      }
      out += formatArg(host, argTyKeys[idx], argPtrs[idx], fmtSpec);
      i = close + 1;
    } else if (c === '}') {
      if (fmt[i + 1] === '}') { out += '}'; i += 2; continue; }
      throw new Error(`format!: unmatched } in ${fmt}`);
    } else {
      out += c;
      i += 1;
    }
  }
  return out;
}

function formatArg(host, tyKey, ptr, spec) {
  // spec: [[fill]align][sign][#][0][width][.prec][type]
  let s = spec;
  let fill = ' ';
  let align = null;
  if (s.length >= 2 && '<>^'.includes(s[1])) {
    fill = s[0];
    align = s[1];
    s = s.slice(2);
  } else if (s.length >= 1 && '<>^'.includes(s[0])) {
    align = s[0];
    s = s.slice(1);
  }
  let sign = '';
  if (s.startsWith('+') || s.startsWith('-')) { sign = s[0]; s = s.slice(1); }
  let alternate = false;
  if (s.startsWith('#')) { alternate = true; s = s.slice(1); }
  let zeroPad = false;
  if (s.startsWith('0') && /\d/.test(s[1] ?? '')) { zeroPad = true; s = s.slice(1); }
  else if (s === '0') { zeroPad = true; s = ''; }
  let width = 0;
  const wm = s.match(/^\d+/);
  if (wm) { width = Number(wm[0]); s = s.slice(wm[0].length); }
  let prec = null;
  if (s.startsWith('.')) {
    const pm = s.slice(1).match(/^\d+/);
    prec = pm ? Number(pm[0]) : 0;
    s = s.slice(1 + (pm ? pm[0].length : 0));
  }
  const type = s; // '', '?', 'x', 'X', 'b', 'o', 'e', 'E', 'p'
  const { text, numeric, negative } =
    formatValue(host, tyKey, ptr, type, alternate, prec, sign === '+');
  if (text.length >= width) return text;
  const pad = width - text.length;
  if (zeroPad && numeric && !align) {
    // Pad after sign / 0x prefix.
    const m = text.match(/^([+-]?0[xXbBoO]?)(.*)$/s);
    return m[1] + '0'.repeat(pad) + m[2];
  }
  const a = align ?? (numeric ? '>' : '<');
  if (a === '<') return text + fill.repeat(pad);
  if (a === '>') return fill.repeat(pad) + text;
  const left = Math.floor(pad / 2);
  return fill.repeat(left) + text + fill.repeat(pad - left);
}

function formatValue(host, tyKey, ptr, type, alternate, prec, plus) {
  const dv = host.dv();
  const intMatch = tyKey.match(/^([iu])(\d+|size)$/);
  if (intMatch) {
    const bits = intMatch[2] === 'size' ? 64 : Number(intMatch[2]);
    const signed = intMatch[1] === 'i';
    let v;
    if (bits <= 8) v = signed ? BigInt(dv.getInt8(ptr)) : BigInt(dv.getUint8(ptr));
    else if (bits <= 16) v = signed ? BigInt(dv.getInt16(ptr, true)) : BigInt(dv.getUint16(ptr, true));
    else if (bits <= 32) v = signed ? BigInt(dv.getInt32(ptr, true)) : BigInt(dv.getUint32(ptr, true));
    else if (bits <= 64) v = signed ? dv.getBigInt64(ptr, true) : dv.getBigUint64(ptr, true);
    else {
      const lo = dv.getBigUint64(ptr, true);
      const hi = signed ? dv.getBigInt64(ptr + 8, true) : dv.getBigUint64(ptr + 8, true);
      v = (hi << 64n) | lo;
    }
    const negative = v < 0n;
    const mag = negative ? -v : v;
    let body;
    let prefix = '';
    if (type === 'x' || type === 'X') {
      body = mag.toString(16);
      if (type === 'X') body = body.toUpperCase();
      if (alternate) prefix = type === 'x' ? '0x' : '0X';
    } else if (type === 'b') {
      body = mag.toString(2);
      if (alternate) prefix = '0b';
    } else if (type === 'o') {
      body = mag.toString(8);
      if (alternate) prefix = '0o';
    } else if (type === 'e' || type === 'E') {
      body = Number(v).toExponential(prec ?? undefined);
      if (type === 'E') body = body.toUpperCase();
      return { text: (plus && !negative ? '+' : '') + body, numeric: true, negative };
    } else {
      body = mag.toString(10);
    }
    const signStr = negative ? '-' : plus ? '+' : '';
    return { text: signStr + prefix + body, numeric: true, negative };
  }
  if (tyKey === 'bool') {
    return { text: host.u8()[ptr] ? 'true' : 'false', numeric: false, negative: false };
  }
  if (tyKey === 'char') {
    const cp = dv.getUint32(ptr, true);
    const ch = String.fromCodePoint(cp);
    return {
      text: type === '?' ? `'${escapeDebug(ch)}'` : ch,
      numeric: false, negative: false,
    };
  }
  if (tyKey === 'f32' || tyKey === 'f64') {
    const v = tyKey === 'f32' ? dv.getFloat32(ptr, true) : dv.getFloat64(ptr, true);
    let body;
    if (type === 'e' || type === 'E') {
      body = v.toExponential(prec ?? undefined);
      if (type === 'E') body = body.toUpperCase();
    } else if (prec !== null) {
      body = v.toFixed(prec);
    } else if (Number.isInteger(v) && Math.abs(v) < 1e16) {
      body = `${v}.0`;
    } else {
      body = String(v);
    }
    return {
      text: (plus && v >= 0 ? '+' : '') + body,
      numeric: true, negative: v < 0,
    };
  }
  if (tyKey === 'string') {
    const str = host.readString(ptr);
    return {
      text: type === '?' ? `"${escapeDebug(str)}"` : str,
      numeric: false, negative: false,
    };
  }
  if (tyKey.startsWith('op_') && tyKey.includes('io__Error')) {
    // Host io::Error: String header at payload.
    const str = host.readString(ptr);
    return {
      text: type === '?' ? `Custom { kind: Other, error: "${escapeDebug(str)}" }` : str,
      numeric: false, negative: false,
    };
  }
  if (tyKey.startsWith('bits_')) {
    const width = Number(tyKey.slice(5));
    let v = 0n;
    for (let w = 7; w >= 0; w--) {
      v = (v << 64n) | dv.getBigUint64(ptr + w * 8, true);
    }
    if (type === 'x' || type === 'X') {
      let body = v.toString(16);
      if (type === 'X') body = body.toUpperCase();
      return {
        text: (alternate ? (type === 'x' ? '0x' : '0X') : '') + body,
        numeric: true, negative: false,
      };
    }
    void width;
    return { text: v.toString(10), numeric: true, negative: false };
  }
  throw new Error(
    `ratchet-host format!: unsupported arg type ${tyKey} (spec ${type || 'Display'})`);
}

function escapeDebug(s) {
  return s.replace(/\\/g, '\\\\').replace(/"/g, '\\"')
    .replace(/\n/g, '\\n').replace(/\r/g, '\\r').replace(/\t/g, '\\t');
}
