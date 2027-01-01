// Vendored from the ratchet repository, frontend/host/kdb.mjs,
// commit c458d77091318aa8075501b29521a26e725183c9 (pin: ../PIN.json), license MIT OR Apache-2.0
// (full texts in ../THIRD-PARTY-NOTICES.txt). WHAT browser
// patches, applied by tools/ratchet-frontend/patch-host.py (see
// that script for the exact list): in-memory FST bytes instead
// of node:fs/zlib/Buffer. Do not edit by hand; re-vendor with
// tools/ratchet-frontend/build.sh.
// KDB design-database generation for the frontend host
// path (WHAT integration): the JS twin of the
// `ratchet-kdb` crate's `emit_kdb_snapshot`, fed from an
// elaborated host Sim instead of a live typed `Sim`.
//
// Why host-side, not compile-time: the KDB hierarchy is
// the *instance* hierarchy — component instances, names,
// caller bindings, externals, and frozen vec lengths are
// created by the model's construct/build code at run
// time, so a static frontend emit cannot know them
// faithfully (config/env-dependent construction would
// silently produce a KDB that does not match the FST).
// The frontend sidecar/descriptor tables carry everything
// else (fields, trace leaf sections, action/method
// summaries, caller fields, probes); this module joins
// them with the elaborated registration state — the same
// join `Sim::design_snapshot` performs — and encodes the
// identical container: `CWDK` magic + u32 LE payload
// size + raw-block zstd frame of the proto3
// `KnowledgeBase` payload (docs/KDB.md). Driver
// derivation mirrors `crates/ratchet-kdb/src/lib.rs`
// rule for rule; keep the two in sync.
//
// Entry: `host.emitKdb(sim, project)` after
// `host.elaborateSim(sim)` returns the `.kdb` bytes
// (Uint8Array). WHAT's ratchet-run writes them to
// build/design.kdb next to dump.fst, restoring hierarchy
// browsing + driver tracing on the frontend path.

import { decodeSummaryRefs } from './elab.mjs';

const CLASS_NAME = {
  state: '#[state]', pending: '#[pending]', next: '#[next]',
  caller: '#[caller]', plain: 'plain', probe: '#[probe]',
  ghost: '#[ghost]', latency: '#[latency]',
};

// ---- design snapshot from host state ----

function sectionCounts(host, comp, sec) {
  return sec.repeats.map((r) =>
    r.count !== null ? r.count : host.readU64(comp.instance + sec.base_offset + 16));
}

function expandSection(sec, counts, compPath, out) {
  const dims = sec.repeats.length;
  const indices = new Array(dims).fill(0);
  const walk = (d) => {
    if (d === dims) {
      for (const leaf of sec.leaves) {
        let p = leaf.path ?? '';
        indices.forEach((idx, i) => {
          p = p.replaceAll(`{${i}}`, String(idx));
        });
        out.push({
          path: p ? [...compPath, ...p.split('.')] : [...compPath],
          width: leaf.width,
          kind: leaf.kind,
          enum_names: leaf.enum_names?.length ? [...leaf.enum_names] : null,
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

function leafDef(base, leaf) {
  return {
    path: leaf.path ? [...base, ...leaf.path.split('.')] : [...base],
    width: leaf.width,
    kind: leaf.kind,
    enum_names: leaf.enum_names?.length ? [...leaf.enum_names] : null,
  };
}

/// Owned snapshot of an elaborated host Sim: the JS form
/// of `ratchet::design::DesignSnapshot` (same field
/// names/shapes the KDB encoder below consumes).
export function designSnapshot(host, sim) {
  if (!sim.schedule) {
    throw new Error('emitKdb before elaborate(); elaborate first so bindings are final');
  }
  const layout = host.traceLayout(sim);
  const components = sim.comps.map((comp, ci) => {
    const desc = comp.desc;
    const byField = new Map();
    for (const sec of desc.trace_fields) {
      if (!byField.has(sec.name)) byField.set(sec.name, []);
      byField.get(sec.name).push(sec);
    }
    const probesByName = new Map((desc.probes ?? []).map((p) => [p.name, p]));
    return {
      id: ci,
      type_name: desc.name,
      synth: desc.synth ?? 'none',
      instance_name: comp.name || null,
      scope_path: layout.compPaths[ci],
      fields: desc.fields.map((f) => {
        const trace_defs = [];
        for (const sec of byField.get(f.name) ?? []) {
          expandSection(sec, sectionCounts(host, comp, sec),
            layout.compPaths[ci], trace_defs);
        }
        const probe = probesByName.get(f.name);
        return {
          info: {
            name: f.name,
            class: f.class,
            vis: f.vis ?? null,
            paired_state: f.paired_state ?? null,
            batch: !!f.batch,
            probe_layer: probe?.layer ?? null,
            probe_target: probe?.target ?? null,
            probe_state: !!probe?.state,
          },
          trace_defs,
        };
      }),
    };
  });
  // Actions in elaboration-input order (schedule indices
  // refer to this list); methods in component order.
  const actions = (sim.actions ?? []).map((a) => ({
    comp: a.comp, name: a.name, kind: a.kind, summary: a.summary,
  }));
  const methods = [];
  sim.comps.forEach((comp, ci) => {
    for (const m of comp.desc.methods) {
      methods.push({
        comp: ci,
        name: m.name,
        summary: decodeSummaryRefs(m.summary_refs),
        guard: decodeSummaryRefs(m.guard_summary_refs),
        vis: m.vis ?? null,
        family: !!m.family,
        latency: m.latency
          ? { cycles: m.latency.cycles, kind: m.latency.kind }
          : null,
      });
    }
  });
  const caller_fields = [];
  sim.comps.forEach((comp, ci) => {
    for (const cf of host.callerFieldCells(comp)) {
      const rec = cf.cell ? host.bindRecords.get(cf.cell) : null;
      caller_fields.push({
        comp: ci,
        name: cf.name,
        elem: cf.elem,
        target: rec && rec.target.sim === sim.id
          ? { comp: rec.target.comp, method: rec.target.method, index: rec.target.index }
          : null,
      });
    }
  });
  const interfaces = layout.interfaces.map((iface) => {
    const t = iface.target;
    const base = [...layout.compPaths[t.comp],
      t.index === null ? t.method : `${t.method}[${t.index}]`];
    const signals = [
      { part: 'rdy', def: { path: [...base, 'rdy'], width: 1, kind: 1, enum_names: null } },
      { part: 'call', def: { path: [...base, 'call'], width: 1, kind: 1, enum_names: null } },
    ];
    for (const leaf of iface.md.arg_leaves) {
      signals.push({ part: 'arg', def: leafDef(base, leaf) });
    }
    for (const leaf of iface.md.ret_leaves) {
      signals.push({ part: 'ret', def: leafDef(base, leaf) });
    }
    if (iface.md.latency) {
      signals.push({
        part: 'resp_valid',
        def: { path: [...base, 'resp_valid'], width: 1, kind: 1, enum_names: null },
      });
      for (const leaf of iface.md.resp_leaves) {
        signals.push({ part: 'resp', def: leafDef(base, leaf) });
      }
    }
    return {
      target: { comp: t.comp, method: t.method, index: t.index },
      signals,
    };
  });
  const probes = [];
  sim.comps.forEach((comp, ci) => {
    for (const pr of comp.desc.probes ?? []) {
      probes.push({
        comp: ci,
        name: pr.name,
        path: [...layout.compPaths[ci], pr.name].join('.'),
        layer: pr.layer,
        target: pr.target
          ? `${layout.compPaths[ci].join('.')}.${pr.target}`
          : null,
        state: !!pr.state,
      });
    }
  });
  const layers = [...new Set(probes.map((p) => p.layer))].sort();
  return {
    components,
    actions,
    methods,
    caller_fields,
    externals: sim.externals.map((e) => ({
      comp: e.target.comp, method: e.target.method, index: e.target.index,
    })),
    interfaces,
    schedule: sim.schedule.map((step) =>
      step.action !== undefined
        ? { action: step.action }
        : { external: step.external }),
    trace_signals: layout.defs,
    probes,
    layers,
    compose_edges: [],
  };
}

// ---- placeholder source listing ----

function buildListing(snap, project) {
  const lines = [
    `// ${project}: generated design listing (placeholder source for KDB).`,
    '// The live CL records carry no source locations; declaration and',
    '// driver lines in the KDB point into this listing instead.',
    '',
  ];
  const compLine = new Array(snap.components.length).fill(1);
  const fieldLine = new Map();
  const actionLine = new Map();
  const methodLine = new Map();
  for (const comp of snap.components) {
    compLine[comp.id] = lines.length + 1;
    const scope = comp.scope_path.join('.');
    lines.push(`component ${scope} : ${comp.type_name} (${comp.synth})`);
    for (const f of comp.fields) {
      fieldLine.set(`${comp.id}\0${f.info.name}`, lines.length + 1);
      const cls = CLASS_NAME[f.info.class] ?? f.info.class;
      if (f.info.probe_layer != null) {
        const layer = f.info.probe_layer;
        if (f.info.probe_target != null) {
          lines.push(`  field ${f.info.name} ${cls} layer=${layer} rw target=${scope}.${f.info.probe_target}`);
        } else if (f.info.probe_state) {
          lines.push(`  field ${f.info.name} ${cls} layer=${layer} state`);
        } else {
          lines.push(`  field ${f.info.name} ${cls} layer=${layer}`);
        }
      } else {
        lines.push(`  field ${f.info.name} ${cls}`);
      }
    }
    for (const a of snap.actions.filter((x) => x.comp === comp.id)) {
      actionLine.set(`${comp.id}\0${a.name}`, lines.length + 1);
      lines.push(`  action ${a.name} #[${a.kind}]`);
    }
    for (const m of snap.methods.filter((x) => x.comp === comp.id)) {
      methodLine.set(`${comp.id}\0${m.name}`, lines.length + 1);
      lines.push(`  callee ${m.name}`);
    }
    lines.push('');
  }
  if (snap.probes.length) {
    lines.push(`probe layers: [${snap.layers.join(', ')}]`);
    for (const pr of snap.probes) {
      if (pr.target != null) {
        lines.push(`  probe ${pr.path} layer=${pr.layer} rw target=${pr.target}`);
      } else if (pr.state) {
        lines.push(`  probe ${pr.path} layer=${pr.layer} state`);
      } else {
        lines.push(`  probe ${pr.path} layer=${pr.layer}`);
      }
    }
    lines.push('');
  }
  if (snap.compose_edges.length) {
    lines.push('compose edges:');
    for (const e of snap.compose_edges) {
      lines.push(`  compose ${e.wrapper}: ${e.bind} [${e.contract}] ${e.edge}`);
    }
    lines.push('');
  }
  if (snap.schedule.length) {
    lines.push('schedule:');
    for (const step of snap.schedule) {
      if (step.action !== undefined) {
        const a = snap.actions[step.action];
        lines.push(`  ${snap.components[a.comp].scope_path.join('.')}.${a.name}`);
      } else {
        const t = snap.externals[step.external];
        lines.push(`  external ${snap.components[t.comp].scope_path.join('.')}.${t.method}`);
      }
    }
  }
  return {
    text: lines.join('\n') + '\n',
    totalLines: lines.length,
    compLine, fieldLine, actionLine, methodLine,
  };
}

// ---- protobuf + zstd-raw encoding ----

class Msg {
  constructor() {
    // Most messages are a few bytes (one per signal
    // instance / driver record); start small, grow by
    // doubling for the payload-sized root message.
    this.buf = new Uint8Array(64);
    this.len = 0;
  }
  ensure(n) {
    if (this.len + n <= this.buf.length) return;
    let cap = this.buf.length * 2;
    while (cap < this.len + n) cap *= 2;
    const next = new Uint8Array(cap);
    next.set(this.buf.subarray(0, this.len));
    this.buf = next;
  }
  push(bytes) {
    this.ensure(bytes.length);
    this.buf.set(bytes, this.len);
    this.len += bytes.length;
  }
  varint(v) {
    // Fast path: values here (ids, lines, widths) fit
    // in a JS number; only enum sign-extension and
    // driver gids can exceed 2^31, still exact < 2^53.
    this.ensure(10);
    if (typeof v === 'bigint') {
      let x = v;
      for (;;) {
        const b = Number(x & 0x7fn);
        x >>= 7n;
        if (x === 0n) { this.buf[this.len++] = b; return; }
        this.buf[this.len++] = b | 0x80;
      }
    }
    let x = v;
    for (;;) {
      const b = x % 128;
      x = Math.floor(x / 128);
      if (x === 0) { this.buf[this.len++] = b; return; }
      this.buf[this.len++] = b | 0x80;
    }
  }
  tag(field, wire) { this.varint((field << 3) | wire); }
  u64(field, v) {
    if (v !== 0) { this.tag(field, 0); this.varint(v); }
    return this;
  }
  u32(field, v) { return this.u64(field, v); }
  enum_(field, v) {
    if (v !== 0) {
      this.tag(field, 0);
      this.varint(BigInt(v) & ((1n << 64n) - 1n));
    }
    return this;
  }
  bool(field, v) {
    if (v) { this.tag(field, 0); this.varint(1); }
    return this;
  }
  bytesRaw(field, b) {
    this.tag(field, 2);
    this.varint(b.length);
    this.push(b);
  }
  str(field, s) {
    if (s) this.bytesRaw(field, new TextEncoder().encode(s));
    return this;
  }
  bytes(field, b) {
    if (b.length) this.bytesRaw(field, b);
    return this;
  }
  msg(field, m) {
    this.bytesRaw(field, m.finish());
    return this;
  }
  packedU32(field, vs) {
    if (vs.length) {
      const inner = new Msg();
      for (const v of vs) inner.varint(v);
      this.bytesRaw(field, inner.finish());
    }
    return this;
  }
  finish() {
    return this.buf.slice(0, this.len);
  }
}

function zstdRawFrame(payload) {
  const size = payload.length;
  const [fcsFlag, fcsLen] = size < 256 ? [0, 1]
    : size <= 65791 ? [1, 2]
    : size <= 0xffffffff ? [2, 4] : [3, 8];
  const head = [0x28, 0xb5, 0x2f, 0xfd, (fcsFlag << 6) | (1 << 5)];
  let fcs = fcsFlag === 1 ? size - 256 : size;
  for (let i = 0; i < fcsLen; i++) {
    head.push(fcs % 256);
    fcs = Math.floor(fcs / 256);
  }
  const chunks = [Uint8Array.from(head)];
  if (size === 0) {
    chunks.push(Uint8Array.from([1, 0, 0]));
  } else {
    const MAX = 128 * 1024;
    for (let off = 0; off < size; off += MAX) {
      const n = Math.min(MAX, size - off);
      const header = (off + n >= size ? 1 : 0) | (n << 3);
      chunks.push(Uint8Array.from(
        [header & 0xff, (header >> 8) & 0xff, (header >> 16) & 0xff]));
      chunks.push(payload.subarray(off, off + n));
    }
  }
  const total = chunks.reduce((a, c) => a + c.length, 0);
  const out = new Uint8Array(total);
  let off = 0;
  for (const c of chunks) { out.set(c, off); off += c.length; }
  return out;
}

// ---- KDB payload (mirror of ratchet-kdb build_payload) ----

function signalType(kind) {
  // TraceKind u8: 0 Logic, 1 Bit, 2 Signed, 3 Enum.
  switch (kind) {
    case 1: return [4, false]; // BIT
    case 2: return [3, true]; // LOGIC + signed
    case 3: return [12, false]; // ENUM
    default: return [3, false]; // LOGIC
  }
}

function sanitize(label) {
  return label.replace(/[^A-Za-z0-9_]/g, '_');
}

export function emitKdbSnapshot(snap, project) {
  const payload = buildPayload(snap, project);
  const frame = zstdRawFrame(payload);
  const out = new Uint8Array(8 + frame.length);
  out.set([0x43, 0x57, 0x44, 0x4b], 0); // CWDK
  new DataView(out.buffer).setUint32(4, payload.length, true);
  out.set(frame, 8);
  return out;
}

/// Emit KDB bytes for an elaborated host Sim.
export function emitKdb(host, sim, project) {
  return emitKdbSnapshot(designSnapshot(host, sim), project);
}

function buildPayload(snap, project) {
  const listing = buildListing(snap, project);

  // Scope tree from component paths + every trace leaf.
  const nodes = [];
  const byPath = new Map();
  const ensure = (path) => {
    const key = path.join('\0');
    let idx = byPath.get(key);
    if (idx !== undefined) return idx;
    const parent = path.length > 1 ? ensure(path.slice(0, -1)) : null;
    idx = nodes.length;
    nodes.push({ path: [...path], parent, children: [], comp: null, signals: [] });
    byPath.set(key, idx);
    if (parent !== null) nodes[parent].children.push(idx);
    return idx;
  };
  for (const comp of snap.components) {
    nodes[ensure(comp.scope_path)].comp = comp.id;
  }
  for (const comp of snap.components) {
    for (const f of comp.fields) {
      for (const def of f.trace_defs) {
        const parent = ensure(def.path.slice(0, -1));
        nodes[parent].signals.push({
          def, direction: 0,
          origin: { kind: 'field', comp: comp.id, field: f.info.name },
        });
      }
    }
  }
  const ifaceLabel = new Map();
  snap.interfaces.forEach((iface, ii) => {
    const comp = snap.components[iface.target.comp];
    const scope = [...comp.scope_path,
      iface.target.index !== null
        ? `${iface.target.method}[${iface.target.index}]`
        : iface.target.method];
    ifaceLabel.set(scope.join('\0'), `${comp.type_name}_${iface.target.method}`);
    for (const sig of iface.signals) {
      const parent = ensure(sig.def.path.slice(0, -1));
      const direction = (sig.part === 'arg' || sig.part === 'call') ? 1 : 2;
      nodes[parent].signals.push({
        def: sig.def, direction,
        origin: { kind: 'interface', iface: ii, part: sig.part },
      });
    }
  });

  const roots = nodes
    .map((n, i) => (n.parent === null ? i : -1))
    .filter((i) => i >= 0);
  const syntheticTop = roots.length !== 1;
  const preorder = []; // node index, or null = synthetic TOP
  const walk = (idx) => {
    preorder.push(idx);
    for (const c of nodes[idx].children) walk(c);
  };
  if (syntheticTop) {
    preorder.push(null);
    for (const r of roots) walk(r);
  } else {
    walk(roots[0]);
  }

  const declLineOf = (leaf) => {
    if (leaf.origin.kind === 'field') {
      return listing.fieldLine.get(`${leaf.origin.comp}\0${leaf.origin.field}`) ?? 1;
    }
    const t = snap.interfaces[leaf.origin.iface].target;
    return listing.methodLine.get(`${t.comp}\0${t.method}`) ?? 1;
  };

  // Enum type definitions, deduplicated by (width, literals).
  const enumTypes = [];
  const enumTypeOf = new Map();
  for (const node of nodes) {
    for (const leaf of node.signals) {
      if (leaf.def.kind === 3) {
        const names = leaf.def.enum_names ?? [];
        const key = `${leaf.def.width}\0${names.join('\0')}`;
        if (!enumTypeOf.has(key)) {
          const name = `__ratchet_enum_${enumTypes.length}`;
          enumTypeOf.set(key, name);
          enumTypes.push({
            name, width: leaf.def.width, literals: names,
            declLine: declLineOf(leaf),
          });
        }
      }
    }
  }
  const signalDefOf = (leaf) => {
    const [ty, isSigned] = signalType(leaf.def.kind);
    let typeName = '';
    let enumLiterals = [];
    if (leaf.def.kind === 3) {
      enumLiterals = leaf.def.enum_names ?? [];
      typeName = enumTypeOf.get(
        `${leaf.def.width}\0${enumLiterals.join('\0')}`) ?? '';
    }
    return {
      name: leaf.def.path[leaf.def.path.length - 1] ?? '',
      ty,
      declLine: declLineOf(leaf),
      direction: leaf.direction,
      typeName,
      msb: Math.max(leaf.def.width - 1, 0),
      isSigned,
      enumLiterals,
    };
  };

  // Definition modules: group instances by (label, shape).
  const defIndex = new Map();
  const defs = [];
  const defNameUsed = new Map();
  const nodeDef = new Map(); // preorder entry (idx|null) -> def position
  for (const entry of preorder) {
    let label; let signals; let defLine;
    if (entry === null) {
      label = 'TOP'; signals = []; defLine = 1;
    } else {
      const node = nodes[entry];
      if (node.comp !== null) {
        label = snap.components[node.comp].type_name;
      } else if (ifaceLabel.has(node.path.join('\0'))) {
        label = ifaceLabel.get(node.path.join('\0'));
      } else {
        const seg = node.path[node.path.length - 1] ?? '';
        label = seg.split('[')[0];
      }
      defLine = node.comp !== null
        ? listing.compLine[node.comp]
        : (node.signals.length ? declLineOf(node.signals[0]) : 1);
      signals = node.signals;
    }
    const shape = signals.map((l) => {
      const [ty, signed] = signalType(l.def.kind);
      return [l.def.path[l.def.path.length - 1] ?? '', l.def.width, ty,
        signed, l.direction, (l.def.enum_names ?? []).join('\u0001')].join('\0');
    }).join('\u0002');
    const key = `${label}\0${shape}`;
    let di = defIndex.get(key);
    if (di === undefined) {
      const base = `work@${sanitize(label)}`;
      const n = defNameUsed.get(base) ?? 0;
      defNameUsed.set(base, n + 1);
      di = defs.length;
      defIndex.set(key, di);
      defs.push({
        name: n === 0 ? base : `${base}_${n}`,
        parent: 0, defLine,
        signalDefs: signals.map(signalDefOf),
        isInstance: false, children: [], defModule: 0,
        widths: signals.map((l) => l.def.width),
        startId: 0,
      });
    }
    nodeDef.set(entry, di);
  }

  const defCount = defs.length;
  const instId = new Map();
  preorder.forEach((entry, i) => instId.set(entry, defCount + 1 + i));
  const modules = [...defs];
  const leafGid = new Map(); // `${node},${pos}` -> gid
  let gidCursor = modules.reduce((a, m) => a + m.widths.length, 0);
  for (const entry of preorder) {
    let name; let parent; let children; let widths; let defLine;
    if (entry === null) {
      name = 'TOP'; parent = 0;
      children = roots.map((r) => instId.get(r));
      widths = []; defLine = 1;
    } else {
      const node = nodes[entry];
      parent = node.parent !== null
        ? instId.get(node.parent)
        : (syntheticTop ? instId.get(null) : 0);
      name = node.path[node.path.length - 1] ?? '';
      children = node.children.map((c) => instId.get(c));
      widths = node.signals.map((l) => l.def.width);
      defLine = node.comp !== null
        ? listing.compLine[node.comp]
        : (node.signals.length ? declLineOf(node.signals[0]) : 1);
      node.signals.forEach((_, pos) => {
        leafGid.set(`${entry},${pos}`, gidCursor + pos);
      });
      gidCursor += widths.length;
    }
    modules.push({
      name, parent, defLine, signalDefs: [], isInstance: true,
      children, defModule: nodeDef.get(entry) + 1, widths, startId: 0,
    });
  }
  let cursor = 0;
  for (const m of modules) {
    m.startId = cursor;
    cursor += m.widths.length;
  }
  const totalInsts = cursor;
  const topModuleId = instId.get(preorder[0]);

  // Driver derivation is field-level cartesian (same
  // as ratchet-kdb): Nova-scale designs reach billions
  // of driver pairs and cannot materialize a KDB.
  // Count first and fail honestly instead of OOM.
  const pairs = deriveDrivers(snap, nodes, leafGid, listing, totalInsts, true);
  const cap = Number((typeof process !== 'undefined'
    ? process.env.RATCHET_KDB_MAX_DRIVER_PAIRS : undefined) ?? 48000000);
  if (cap && pairs > cap) {
    throw new Error(
      `emitKdb: ${pairs} field-level driver pairs exceeds cap ${cap} ` +
      '(KDB would be gigabytes; design too large for field-level ' +
      'driver tracing — set RATCHET_KDB_MAX_DRIVER_PAIRS to override, ' +
      'or skip KDB)');
  }
  const drivers = deriveDrivers(snap, nodes, leafGid, listing, totalInsts);
  return encode(project, listing, modules, drivers, enumTypes, topModuleId);
}

// ---- driver derivation (mirror of ratchet-kdb) ----

function leafRole(leaf, scopeLen) {
  const seg = leaf.def.path[scopeLen + 1];
  return seg ? seg.split('[')[0] : '';
}

const OP = {
  Set: 'set', Consume: 'consume', Payload: 'payload',
  ValidTest: 'valid', Peek: 'peek', ConsumedTest: 'consumed',
  ControlTest: 'control', Take: 'take', All: 'all',
};

function opLeaves(leaves, scopeLen, cls, batch, op) {
  // leaves: [{node, pos, leaf}]
  let roles = null;
  if (cls === 'pending' && !batch) {
    roles = {
      set: ['valid', 'consumed', 'payload'], consume: ['consumed'],
      payload: ['payload'], valid: ['valid'], peek: ['payload'],
      consumed: ['consumed'],
    }[op] ?? null;
  } else if (cls === 'pending' && batch) {
    roles = {
      set: ['len', 'entries'], consume: ['len', 'entries'],
      peek: ['entries'], control: ['len'],
    }[op] ?? null;
  } else if (cls === 'next') {
    roles = {
      set: ['valid', 'value'], valid: ['valid'],
      peek: ['value'], take: ['valid'],
    }[op] ?? null;
  }
  const all = leaves.map((l) => [l.node, l.pos]);
  if (!roles) return all;
  const filtered = leaves
    .filter((l) => roles.includes(leafRole(l.leaf, scopeLen)))
    .map((l) => [l.node, l.pos]);
  return filtered.length ? filtered : all;
}

function slotOverlaps(a, b) {
  const ea = a.elem; const eb = b.elem;
  return a.field === b.field &&
    (ea === 'whole' || eb === 'whole' || ea === 'family' || eb === 'family' ||
      (ea?.index !== undefined && ea.index === eb?.index));
}

function deriveDrivers(snap, nodes, leafGid, listing, totalInsts,
                       countOnly = false) {
  const drivers = Array.from({ length: totalInsts }, () => []);
  const seen = Array.from({ length: totalInsts }, () => new Set());
  let pairs = 0;
  const gid = (node, pos) => leafGid.get(`${node},${pos}`);

  const fieldInfo = (comp, field) => {
    const f = snap.components[comp].fields.find((x) => x.info.name === field);
    return f
      ? { class: f.info.class, batch: f.info.batch, paired: f.info.paired_state, vis: f.info.vis }
      : { class: 'plain', batch: false, paired: null, vis: null };
  };
  const fieldDriverKind = (comp, field) => {
    const info = fieldInfo(comp, field);
    if (info.class === 'state') return 2;
    if (info.class === 'pending') {
      let vis = info.vis;
      if (vis == null) {
        const m = snap.methods.find((mm) => mm.comp === comp &&
          (mm.summary.set_writes.some((r) => r.field === field) ||
            mm.summary.batch_pushes.some((r) => r.field === field)));
        vis = m?.vis ?? null;
      }
      return vis === 'pipe' ? 2 : 1;
    }
    return 1;
  };

  const fieldIndex = new Map();
  const ifaceIndex = new Map();
  nodes.forEach((node, ni) => {
    node.signals.forEach((leaf, pos) => {
      const map = leaf.origin.kind === 'field' ? fieldIndex : ifaceIndex;
      const key = leaf.origin.kind === 'field'
        ? `${leaf.origin.comp}\0${leaf.origin.field}`
        : `${leaf.origin.iface}\0${leaf.origin.part}`;
      if (!map.has(key)) map.set(key, []);
      map.get(key).push([ni, pos]);
    });
  });

  const leavesCache = new Map();
  const leavesOf = (comp, field, elem, op, family) => {
    let e = elem;
    if (e === 'family' && family !== null && family !== undefined) {
      e = { index: family };
    }
    const cacheKey = `${comp}\0${field}\0${JSON.stringify(e)}\0${op}`;
    const cached = leavesCache.get(cacheKey);
    if (cached) return cached;
    const scope = snap.components[comp].scope_path;
    let leaves = (fieldIndex.get(`${comp}\0${field}`) ?? [])
      .map(([ni, pos]) => ({ node: ni, pos, leaf: nodes[ni].signals[pos] }));
    if (e && e.index !== undefined) {
      const want = `${field}[${e.index}]`;
      const filtered = leaves.filter(({ leaf }) =>
        leaf.def.path[scope.length] === want ||
        leaf.def.path[scope.length + 1] === `[${e.index}]`);
      if (filtered.length) leaves = filtered;
    }
    const info = fieldInfo(comp, field);
    const out = opLeaves(leaves, scope.length, info.class, info.batch, op)
      .map(([ni, pos]) => gid(ni, pos));
    leavesCache.set(cacheKey, out);
    return out;
  };
  const ifaceLeaves = (iface, part) =>
    (ifaceIndex.get(`${iface}\0${part}`) ?? []).map(([ni, pos]) => gid(ni, pos));
  const ifaceOfTarget = (t) => snap.interfaces.findIndex((i) =>
    i.target.comp === t.comp && i.target.method === t.method &&
    i.target.index === t.index);

  const add = (driven, sources, line, kind, edge) => {
    if (countOnly) {
      pairs += driven.length * sources.length;
      return;
    }
    for (const d of driven) {
      for (const s of sources) {
        if (s === d) continue;
        // Numeric dedup key while exact (< 2^53);
        // string fallback for huge designs.
        const key = s < 0x200000 && line < 0x80000
          ? ((s * 0x80000 + line) * 8 + kind) * 2 + (edge ? 1 : 0)
          : `${s},${line},${kind},${edge ? 1 : 0}`;
        if (!seen[d].has(key)) {
          seen[d].add(key);
          drivers[d].push({ gid: s, line, kind, edge });
        }
      }
    }
  };

  const readGids = (comp, sm, family) => {
    const out = [];
    const have = new Set();
    const push = (v) => {
      for (const g of v) if (!have.has(g)) { have.add(g); out.push(g); }
    };
    for (const r of sm.valid_tests) push(leavesOf(comp, r.field, r.elem, OP.ValidTest, family));
    for (const r of sm.peeks) push(leavesOf(comp, r.field, r.elem, OP.Peek, family));
    for (const r of sm.consumed_tests) push(leavesOf(comp, r.field, r.elem, OP.ConsumedTest, family));
    for (const r of sm.control_tests) push(leavesOf(comp, r.field, r.elem, OP.ControlTest, family));
    for (const r of [...sm.consume_writes, ...sm.payload_writes]) {
      push(leavesOf(comp, r.field, r.elem, OP.Peek, family));
    }
    for (const r of sm.takes) push(leavesOf(comp, r.field, r.elem, OP.All, family));
    for (const r of sm.gets) push(leavesOf(comp, r.field, r.elem, OP.All, family));
    for (const f of [...sm.field_reads, ...sm.helper_ref, ...sm.helper_mut]) {
      push(leavesOf(comp, f, 'whole', OP.All, family));
    }
    return out;
  };
  const writeOps = (sm) => {
    const out = [];
    for (const r of sm.set_writes) out.push([r, OP.Set]);
    for (const r of sm.consume_writes) out.push([r, OP.Consume]);
    for (const r of sm.payload_writes) out.push([r, OP.Payload]);
    for (const r of sm.takes) out.push([r, OP.Take]);
    for (const r of sm.helper_writes) out.push([r, OP.All]);
    for (const f of [...sm.field_writes, ...sm.helper_mut]) {
      out.push([{ field: f, elem: 'whole' }, OP.All]);
    }
    return out;
  };
  const resolveCalls = (comp, callerField, elem) => {
    const out = [];
    for (const cf of snap.caller_fields) {
      if (cf.comp !== comp || cf.name !== callerField) continue;
      const matches = cf.elem === null || elem === 'whole' ||
        elem === 'family' ||
        (elem?.index !== undefined && cf.elem === elem.index);
      if (!matches || !cf.target) continue;
      const ii = ifaceOfTarget(cf.target);
      if (ii >= 0 && !out.includes(ii)) out.push(ii);
    }
    return out;
  };
  const isLatencyIface = (ii) => {
    const t = snap.interfaces[ii].target;
    return snap.methods.some((m) =>
      m.comp === t.comp && m.name === t.method && m.latency);
  };

  for (const action of snap.actions) {
    const line = listing.actionLine.get(`${action.comp}\0${action.name}`) ?? 1;
    const edge = action.kind === 'commit';
    const reads = readGids(action.comp, action.summary, null);
    const have = new Set(reads);
    for (const call of action.summary.calls) {
      for (const ii of resolveCalls(action.comp, call.caller_field, call.elem)) {
        let callReads = [];
        if (call.form === 'Call' || call.form === 'TryCall') {
          callReads = [...ifaceLeaves(ii, 'ret'), ...ifaceLeaves(ii, 'rdy')];
        } else if (call.form === 'Rdy') {
          callReads = ifaceLeaves(ii, 'rdy');
        } else if (call.form === 'RespValid') {
          callReads = ifaceLeaves(ii, 'resp_valid');
        } else if (call.form === 'Resp') {
          callReads = [...ifaceLeaves(ii, 'resp_valid'), ...ifaceLeaves(ii, 'resp')];
        }
        for (const g of callReads) {
          if (!have.has(g)) { have.add(g); reads.push(g); }
        }
      }
    }
    for (const [r, op] of writeOps(action.summary)) {
      add(leavesOf(action.comp, r.field, r.elem, op, null), reads, line,
        fieldDriverKind(action.comp, r.field), edge);
    }
    for (const call of action.summary.calls) {
      if (call.form !== 'Call' && call.form !== 'TryCall') continue;
      for (const ii of resolveCalls(action.comp, call.caller_field, call.elem)) {
        const own = new Set([...ifaceLeaves(ii, 'ret'), ...ifaceLeaves(ii, 'rdy')]);
        const sources = reads.filter((g) => !own.has(g));
        add([...ifaceLeaves(ii, 'arg'), ...ifaceLeaves(ii, 'call')],
          sources, line, 4, false);
        if (isLatencyIface(ii)) {
          const ownResp = new Set(
            [...ifaceLeaves(ii, 'resp_valid'), ...ifaceLeaves(ii, 'resp')]);
          add([...ifaceLeaves(ii, 'resp_valid'), ...ifaceLeaves(ii, 'resp')],
            sources.filter((g) => !ownResp.has(g)), line, 4, false);
        }
      }
    }
  }

  for (const method of snap.methods) {
    const line = listing.methodLine.get(`${method.comp}\0${method.name}`) ?? 1;
    const ifaces = snap.interfaces
      .map((iface, i) => (iface.target.comp === method.comp &&
        iface.target.method === method.name ? i : -1))
      .filter((i) => i >= 0);
    if (!ifaces.length) {
      const fieldReads = readGids(method.comp, method.summary, null);
      for (const [r, op] of writeOps(method.summary)) {
        add(leavesOf(method.comp, r.field, r.elem, op, null), fieldReads, line,
          fieldDriverKind(method.comp, r.field), false);
      }
      continue;
    }
    for (const ii of ifaces) {
      const family = snap.interfaces[ii].target.index;
      const reads = readGids(method.comp, method.summary, family);
      const have = new Set(reads);
      for (const g of ifaceLeaves(ii, 'arg')) {
        if (!have.has(g)) { have.add(g); reads.push(g); }
      }
      for (const [r, op] of writeOps(method.summary)) {
        add(leavesOf(method.comp, r.field, r.elem, op, family), reads, line,
          fieldDriverKind(method.comp, r.field), false);
      }
      add(ifaceLeaves(ii, 'ret'), reads, line, 4, false);
      const rdySources = readGids(method.comp, method.guard, family);
      const rdyHave = new Set(rdySources);
      for (const r of method.summary.set_writes) {
        if (method.summary.consume_before_set.some((c) => slotOverlaps(c, r))) {
          continue;
        }
        const info = fieldInfo(method.comp, r.field);
        const ops = info.class === 'pending' && info.batch
          ? [OP.ControlTest]
          : info.class === 'pending'
            ? [OP.ValidTest, OP.ConsumedTest]
            : [];
        for (const op of ops) {
          for (const g of leavesOf(method.comp, r.field, r.elem, op, family)) {
            if (!rdyHave.has(g)) { rdyHave.add(g); rdySources.push(g); }
          }
        }
      }
      add(ifaceLeaves(ii, 'rdy'), rdySources, line, 4, false);
    }
  }

  for (const comp of snap.components) {
    for (const f of comp.fields) {
      const line = listing.fieldLine.get(`${comp.id}\0${f.info.name}`) ?? 1;
      if (f.info.class === 'next' && f.info.paired_state) {
        add(leavesOf(comp.id, f.info.paired_state, 'whole', OP.All, null),
          leavesOf(comp.id, f.info.name, 'whole', OP.All, null), line, 2, true);
      }
      if (f.info.class === 'pending' && !f.info.batch) {
        add(leavesOf(comp.id, f.info.name, 'whole', OP.ValidTest, null),
          leavesOf(comp.id, f.info.name, 'whole', OP.ConsumedTest, null),
          line, fieldDriverKind(comp.id, f.info.name), true);
      }
    }
  }

  let firstInstanceGid = Infinity;
  for (const g of leafGid.values()) firstInstanceGid = Math.min(firstInstanceGid, g);
  if (!Number.isFinite(firstInstanceGid)) firstInstanceGid = 0;
  nodes.forEach((node, ni) => {
    node.signals.forEach((leaf, pos) => {
      const g = gid(ni, pos);
      if (g >= firstInstanceGid && drivers[g].length === 0) {
        let line;
        if (leaf.origin.kind === 'field') {
          line = listing.fieldLine.get(
            `${leaf.origin.comp}\0${leaf.origin.field}`) ?? 1;
        } else {
          const t = snap.interfaces[leaf.origin.iface].target;
          line = listing.methodLine.get(`${t.comp}\0${t.method}`) ?? 1;
        }
        drivers[g].push({ gid: 0, line, kind: 0, edge: false });
      }
    });
  });
  return countOnly ? pairs : drivers;
}

function encode(project, listing, modules, drivers, enumTypes, topModuleId) {
  const kb = new Msg();
  const created = `${Math.floor(Date.now() / 1000)}s since epoch`;
  const header = new Msg();
  header.str(1, '1.0').str(2, project).str(3, created);
  kb.msg(1, header);

  const filePath = `${project.replaceAll('/', '_')}.ratchet.txt`;
  const textBytes = new TextEncoder().encode(listing.text);
  const offsets = [0];
  let lineNo = 1;
  for (let i = 0; i < textBytes.length; i++) {
    if (textBytes[i] === 0x0a) {
      lineNo += 1;
      if ((lineNo - 1) % 256 === 0 && lineNo <= listing.totalLines) {
        offsets.push(i + 1);
      }
    }
  }
  const info = new Msg();
  info.str(1, filePath).u32(2, listing.totalLines).packedU32(3, offsets);
  kb.msg(2, info);
  const content = new Msg();
  content.bytes(1, textBytes);
  kb.msg(3, content);

  for (const m of modules) {
    const mm = new Msg();
    mm.str(1, m.name).u32(2, m.parent);
    const defloc = new Msg();
    defloc.u32(1, 1).u32(2, m.defLine).u32(3, m.defLine);
    mm.msg(3, defloc);
    for (const sd of m.signalDefs) {
      const s = new Msg();
      s.str(2, sd.name).enum_(3, sd.ty);
      const decl = new Msg();
      decl.u32(1, 1).u32(2, sd.declLine);
      s.msg(4, decl);
      s.enum_(5, sd.direction).str(6, sd.typeName)
        .u32(10, sd.msb).bool(13, sd.isSigned);
      sd.enumLiterals.forEach((lit, i) => {
        const e = new Msg();
        e.str(1, lit).u32(2, i);
        s.msg(12, e);
      });
      mm.msg(4, s);
    }
    mm.bool(6, m.isInstance).packedU32(7, m.children)
      .u32(8, m.defModule).u32(9, m.startId);
    kb.msg(4, mm);
  }

  const hier = new Msg();
  hier.u32(1, topModuleId)
    .packedU32(2, modules.map((_, i) => i + 1));
  kb.msg(5, hier);

  // Signal instances + driver pool: the bulk records.
  // Written inline (no per-record Msg) with the body
  // length precomputed from varint sizes.
  const vlen = (v) => {
    let n = 1;
    while (v >= 128) { v = Math.floor(v / 128); n += 1; }
    return n;
  };
  const fieldLen = (v) => (v === 0 ? 0 : 1 + vlen(v));
  const pool = [];
  modules.forEach((m, mi) => {
    m.widths.forEach((width, pos) => {
      const drv = drivers[m.startId + pos];
      const msb = Math.max(width - 1, 0);
      const count = Math.min(drv.length, 0xffff);
      kb.tag(6, 2);
      kb.varint(fieldLen(msb) + fieldLen(mi + 1) +
        fieldLen(pool.length) + fieldLen(count));
      kb.u32(3, msb).u32(5, mi + 1).u32(6, pool.length).u32(7, count);
      for (let i = 0; i < count; i++) pool.push(drv[i]);
    });
  });
  for (const d of pool) {
    kb.tag(7, 2);
    kb.varint(fieldLen(d.gid) + fieldLen(d.line) +
      fieldLen(d.kind) + (d.edge ? 2 : 0));
    kb.u64(1, d.gid).u32(2, d.line).enum_(3, d.kind).bool(4, d.edge);
  }

  for (const et of enumTypes) {
    const td = new Msg();
    td.str(1, et.name).enum_(2, 12).u32(3, 1)
      .u32(4, et.declLine).u32(5, et.declLine);
    et.literals.forEach((lit, i) => {
      const e = new Msg();
      e.str(1, lit).u32(2, i);
      td.msg(7, e);
    });
    kb.msg(8, td);
  }
  return kb.finish();
}
