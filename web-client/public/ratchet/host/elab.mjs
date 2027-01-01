// Vendored from the ratchet repository, frontend/host/elab.mjs,
// commit c458d77091318aa8075501b29521a26e725183c9 (pin: ../PIN.json), license MIT OR Apache-2.0
// (full texts in ../THIRD-PARTY-NOTICES.txt). WHAT browser
// patches, applied by tools/ratchet-frontend/patch-host.py (see
// that script for the exact list): in-memory FST bytes instead
// of node:fs/zlib/Buffer. Do not edit by hand; re-vendor with
// tools/ratchet-frontend/build.sh.
// Pure elaboration core, JS port (batch 12b).
//
// Line-for-line port of crates/ratchet-derive/src/elab.rs
// (`elaborate`): schedule ordering + elaboration checks
// over charged summaries + registration metadata, with no
// runtime state. The host driver (ratchet-host.mjs) builds
// the same ElabInput the typed Sim builds from its
// registrar/bindings, from the sidecar descriptor tables
// (batch 12a) plus the runtime binding entries, so the
// schedule computed without rustc is the schedule the
// typed runtime computes. Error strings are verbatim.
//
// Input shape mirrors the Rust structs:
//   { sim_id, comps: [{name, synth, fields: [{name, class,
//     vis, shape_len, single, batch, handle, embedded:
//     [{kind:'component',ty}|{kind:'handle',sim,comp}]}],
//     interfaces: [{interface, method, bound: [[k,v]]}]}],
//     actions: [{comp, name, kind, summary}],
//     methods: [{comp, name, summary, guard, vis, family,
//     latency: [cycles, variant]|null}],
//     caller_fields: [{comp, name, elem, target, declared,
//     contract}],
//     externals: [target], external_declared: [declared],
//     witnesses: [[aComp,aName,bComp,bName]], seed }
//   target = {sim, comp, method, index}
//   summary = decodeSummaryRefs() output (below).
// Output: { order: [{action}|{external}], node_names,
//   parallel_plan, action_touch } or throws ElabError
//   with the Rust error string.

export class ElabError extends Error {}

function err(msg) {
  throw new ElabError(msg);
}

/// Decode descriptor summary refs (batch 9c/10e encoding,
/// the same strings the stub descriptor carries) into a
/// summary object. `batch_check` refs have no summary
/// field and are dropped, as typed registration drops
/// them; `helper_call` refs are unresolved by
/// construction and are an error.
export function decodeSummaryRefs(refs) {
  const slot = (s) => {
    const at = s.lastIndexOf('@');
    if (at >= 0) {
      const field = s.slice(0, at);
      const rest = s.slice(at + 1);
      if (rest === 'family') return { field, elem: 'family' };
      if (/^\d+$/.test(rest)) return { field, elem: { index: Number(rest) } };
    }
    return { field: s, elem: 'whole' };
  };
  const sm = {
    valid_tests: [], peeks: [], consumed_tests: [], control_tests: [],
    batch_pushes: [], batch_checks: [], set_writes: [], consume_writes: [],
    payload_writes: [], takes: [], gets: [], field_reads: [],
    const_reads: [], field_writes: [], helper_mut: [], helper_ref: [],
    helper_mut_fields: [], helper_writes: [], helper_calls: [],
    calls: [], consume_before_set: [], ghost_updates: [],
  };
  const slotKinds = new Set([
    'valid_tests', 'peeks', 'consumed_tests', 'control_tests',
    'batch_pushes', 'set_writes', 'consume_writes', 'payload_writes',
    'takes', 'gets', 'consume_before_set', 'helper_mut_fields',
    'helper_writes',
  ]);
  const strKinds = new Set([
    'field_reads', 'const_reads', 'field_writes', 'helper_mut', 'helper_ref',
  ]);
  for (const r of refs) {
    const colon = r.indexOf(':');
    if (colon < 0) err(`bad summary ref ${r}`);
    const kind = r.slice(0, colon);
    const rest = r.slice(colon + 1);
    if (slotKinds.has(kind)) sm[kind].push(slot(rest));
    else if (strKinds.has(kind)) sm[kind].push(rest);
    else if (kind === 'batch_check') { /* dropped, as typed */ }
    else if (kind === 'helper_call') {
      err(`unresolved helper_call summary ref ${r}: frontend must charge helpers into descriptor refs`);
    } else if (kind === 'call') {
      const c2 = rest.lastIndexOf(':');
      if (c2 < 0) err(`bad call summary ref ${r}`);
      const sr = slot(rest.slice(0, c2));
      const form = rest.slice(c2 + 1);
      if (!['Call', 'TryCall', 'Rdy', 'RespValid', 'Resp'].includes(form)) {
        err(`unknown call form ${form}`);
      }
      sm.calls.push({ caller_field: sr.field, elem: sr.elem, form });
    } else {
      err(`unknown summary ref kind ${kind}`);
    }
  }
  return sm;
}

const CLASS_DISPLAY = {
  state: '#[state]', pending: '#[pending]', next: '#[next]',
  caller: '#[caller]', probe: '#[probe]', ghost: '#[ghost]',
  latency: '#[latency]',
};
function classDisplay(cls) {
  return CLASS_DISPLAY[cls] ?? 'plain';
}
function latencyStateField(method) {
  return `__latency_${method}`;
}
function compName(input, comp) {
  return input.comps[comp].name;
}
function actionDisplay(input, ai) {
  const a = input.actions[ai];
  return `${compName(input, a.comp)}.${a.name}`;
}

function checkContract(info, display, summary, vis) {
  const bound = (key) => {
    const e = info.bound.find(([k]) => k === key);
    return e ? e[1] : null;
  };
  if (bound('vis') === 'pipe' && vis === 'bypass') {
    err(`bind: ${display} summary exceeds ${info.interface} contract (vis=bypass, contract allows pipe) (§3 API/impl)`);
  }
  const reads = summary.valid_tests.length + summary.peeks.length +
    summary.consumed_tests.length + summary.control_tests.length +
    summary.gets.length + summary.field_reads.length;
  const writes = summary.set_writes.length + summary.consume_writes.length +
    summary.payload_writes.length + summary.field_writes.length;
  const parts = [
    ['set-writes', summary.set_writes.length, 'sets'],
    ['consume-writes', summary.consume_writes.length, 'consumes'],
    ['payload-writes', summary.payload_writes.length, 'payload'],
    ['valid-tests', summary.valid_tests.length, 'valid'],
    ['peeks', summary.peeks.length, 'peeks'],
    ['consumed-tests', summary.consumed_tests.length, 'consumed'],
    ['control-tests', summary.control_tests.length, 'control'],
    ['batch-pushes', summary.batch_pushes.length, 'pushes'],
    ['gets', summary.gets.length, 'gets'],
    ['takes', summary.takes.length, 'takes'],
    ['field-reads', summary.field_reads.length, 'field_reads'],
    ['field-writes', summary.field_writes.length, 'field_writes'],
    ['calls', summary.calls.length, 'calls'],
    ['reads', reads, 'reads'],
    ['writes', writes, 'writes'],
  ];
  for (const [what, got, key] of parts) {
    const raw = bound(key);
    const max = raw === null ? null : (/^\s*\d+\s*$/.test(raw) ? Number(raw) : null);
    if (max !== null && got > max) {
      err(`bind: ${display} summary exceeds ${info.interface}.${info.method} contract (${what}=${got}, contract allows ${max}) (§3 API/impl)`);
    }
  }
}

// SlotKey: {comp, field, elem} with elem null = whole.
function slotOverlaps(a, b) {
  return a.comp === b.comp && a.field === b.field &&
    (a.elem === null || b.elem === null || a.elem === b.elem);
}
function slotDisplay(input, k) {
  return k.elem !== null
    ? `${input.comps[k.comp].name}.${k.field}[${k.elem}]`
    : `${input.comps[k.comp].name}.${k.field}`;
}
function slotKeyId(k) {
  return `${k.comp}\0${k.field}\0${k.elem === null ? '' : k.elem}`;
}

function emptyRSum() {
  return {
    valid_tests: [], peeks: [], consumed_tests: [], control_tests: [],
    set_writes: [], consume_writes: [], payload_writes: [],
    next_writes: [], next_reads: [], next_takes: [],
    state_reads: [], state_writes: [], plain_writes: [],
    consume_before_set: [], helper_mut: [],
  };
}
function rsumExtend(dst, o) {
  for (const k of Object.keys(dst)) dst[k].push(...o[k]);
}
function slotTouches(r) {
  const v = [];
  for (const s of r.set_writes) v.push([s, 'Set']);
  for (const s of r.consume_writes) v.push([s, 'Consume']);
  for (const s of r.payload_writes) v.push([s, 'Payload']);
  for (const s of r.valid_tests) v.push([s, 'ValidTest']);
  for (const s of r.peeks) v.push([s, 'Peek']);
  for (const s of r.consumed_tests) v.push([s, 'ConsumedTest']);
  for (const s of r.control_tests) v.push([s, 'ControlTest']);
  return v;
}
const OP_NAME = {
  Set: 'set', Consume: 'consume', Payload: 'payload-write',
  ValidTest: 'valid-test', Peek: 'peek',
  ConsumedTest: 'consumed-test', ControlTest: 'len-test',
};
function observable(a, b, isBatch) {
  if (a === 'Set' || b === 'Set') return true;
  const pair = [a, b].sort().join('/');
  switch (pair) {
    case 'Payload/Peek': case 'Payload/Payload': case 'Consume/Payload':
    case 'Consume/ConsumedTest': case 'Consume/ControlTest':
      return true;
    case 'Consume/Peek':
      return isBatch;
    default:
      return false;
  }
}
function fieldInfo(input, comp, field) {
  return input.comps[comp].fields.find((f) => f.name === field) ?? null;
}
function fieldIsBatch(input, comp, field) {
  const f = fieldInfo(input, comp, field);
  return !!f && !!f.batch;
}
function fieldClass(input, comp, field) {
  const f = fieldInfo(input, comp, field);
  return f ? f.class : null;
}
function resolveRef(comp, r, familyIndex) {
  let elem;
  if (r.elem === 'whole') elem = null;
  else if (r.elem === 'family') elem = familyIndex;
  else elem = r.elem.index;
  return { comp, field: r.field, elem };
}

function resolve(input, comp, s, familyIndex, ctx) {
  const out = emptyRSum();
  const classOf = (field) => {
    const c = fieldClass(input, comp, field);
    if (c === null) {
      err(`${ctx}: access to unknown field \`${field}\` of ${input.comps[comp].name}`);
    }
    return c;
  };
  const key = (r) => resolveRef(comp, r, familyIndex);

  // Interface-only access (§3) backstop.
  {
    const touches = [];
    const push = (field, form) => {
      if (!touches.some(([f, k]) => f === field && k === form)) {
        touches.push([field, form]);
      }
    };
    for (const list of [
      s.valid_tests, s.peeks, s.consumed_tests, s.batch_pushes,
      s.set_writes, s.consume_writes, s.payload_writes, s.takes,
      s.gets, s.helper_writes, s.helper_mut_fields, s.consume_before_set,
    ]) {
      for (const r of list) push(r.field, 'Touch');
    }
    for (const r of s.control_tests) push(r.field, 'Control');
    for (const list of [
      s.field_reads, s.field_writes, s.helper_mut, s.helper_ref, s.const_reads,
    ]) {
      for (const f of list) push(f, 'Touch');
    }
    for (const [field, form] of touches) {
      const info = fieldInfo(input, comp, field);
      if (!info) continue;
      if (info.handle) {
        err(`${ctx}: interface-only access (§3): action touches subcomponent handle field \`${field}\` of ${input.comps[comp].name} directly; a component reaches subcomponents only through a #[caller] interface (call/try_call/rdy) — for observability add a query #[callee] on the child and call it through a caller field, or read the child from testbench code via borrow()`);
      }
      if (info.class === 'probe') {
        err(`${ctx}: probe layers (§1): checked code touches #[probe] field \`${field}\` of ${input.comps[comp].name}; probes are observation only and never feed design logic — read the sampled value from testbench code via Sim::probe::<T>(...) ProbeHandle::sample()`);
      }
      if (info.class === 'caller' && form === 'Touch') {
        err(`${ctx}: interface-only access (§3): action touches #[caller] field \`${field}\` of ${input.comps[comp].name} other than through call/try_call/rdy (or a caller-array shape read); the caller interface itself is construct-time wiring, not action data`);
      }
    }
  }

  for (const r of s.set_writes) {
    const c = classOf(r.field);
    if (c === 'pending') out.set_writes.push(key(r));
    else if (c === 'next') out.next_writes.push(key(r));
    else if (c === 'state') out.state_writes.push([comp, r.field]);
    else err(`${ctx}: set() on ${classDisplay(c)} field \`${r.field}\``);
  }
  for (const r of s.consume_writes) {
    const c = classOf(r.field);
    if (c === 'pending') out.consume_writes.push(key(r));
    else err(`${ctx}: consume() on ${classDisplay(c)} field \`${r.field}\` (only #[pending] slots are consumed)`);
  }
  for (const r of s.payload_writes) {
    const c = classOf(r.field);
    if (c === 'pending') out.payload_writes.push(key(r));
    else err(`${ctx}: peek_mut() on ${classDisplay(c)} field \`${r.field}\``);
  }
  for (const r of s.valid_tests) {
    const c = classOf(r.field);
    if (c === 'pending') out.valid_tests.push(key(r));
    else if (c === 'next') out.next_reads.push(key(r));
    else err(`${ctx}: valid() on ${classDisplay(c)} field \`${r.field}\``);
  }
  for (const r of s.peeks) {
    const c = classOf(r.field);
    if (c === 'pending') out.peeks.push(key(r));
    else if (c === 'next') out.next_reads.push(key(r));
    else err(`${ctx}: peek() on ${classDisplay(c)} field \`${r.field}\``);
  }
  for (const r of s.consumed_tests) {
    const c = classOf(r.field);
    if (c === 'pending') out.consumed_tests.push(key(r));
    else err(`${ctx}: consumed() on ${classDisplay(c)} field \`${r.field}\``);
  }
  for (const r of s.control_tests) {
    const c = classOf(r.field);
    if (c === 'pending') out.control_tests.push(key(r));
    else if (c === 'next') out.next_reads.push(key(r));
    else if (c === 'state' || c === 'latency') out.state_reads.push([comp, r.field]);
    else if (c === 'caller' || c === 'plain') { /* shape */ }
    else if (c === 'probe') {
      err(`${ctx}: probe layers (§1): control read of #[probe] field \`${r.field}\`; probes are observation only`);
    } else if (c === 'ghost') {
      err(`${ctx}: Tier 2 ghost state: control read of #[ghost] field \`${r.field}\` in model code; ghost state is formal-only history, readable in contracts/invariants/sva! and the test harness`);
    }
  }
  for (const r of s.takes) {
    const c = classOf(r.field);
    if (c === 'next') out.next_takes.push(key(r));
    else err(`${ctx}: take() on ${classDisplay(c)} field \`${r.field}\` (only #[next] fields are taken)`);
  }
  for (const r of s.gets) {
    const c = classOf(r.field);
    if (c === 'state') out.state_reads.push([comp, r.field]);
    else if (c === 'plain') { /* const read */ }
    else err(`${ctx}: get() on ${classDisplay(c)} field \`${r.field}\``);
  }
  for (const f of s.const_reads) {
    const c = classOf(f);
    if (c !== 'plain') {
      err(`${ctx}: const read \`self.cfg_${f}()\` names ${classDisplay(c)} field \`${f}\`; Const<T> is minted only from plain (config) fields, const generics, and literals (spec §1) — a ${classDisplay(c)} field holds simulation-time data and cannot be an elaboration constant`);
    }
  }
  const wholeRead = (f, what) => {
    const c = classOf(f);
    if (c === 'state' || c === 'latency') out.state_reads.push([comp, f]);
    else if (c === 'pending') {
      const k = { comp, field: f, elem: null };
      out.valid_tests.push(k);
      out.peeks.push(k);
      out.consumed_tests.push(k);
    } else if (c === 'next') {
      out.next_reads.push({ comp, field: f, elem: null });
    } else if (c === 'caller' || c === 'plain') { /* non-touching */ }
    else if (c === 'probe') {
      err(`${ctx}: probe layers (§1): ${what} of #[probe] field \`${f}\` in checked code; probes are observation only and never feed design logic`);
    } else if (c === 'ghost') {
      err(`${ctx}: Tier 2 ghost state: ${what} of #[ghost] field \`${f}\` in model code; ghost state is formal-only history and must not feed design logic (readable in contracts/invariants/sva! and the test harness)`);
    }
  };
  for (const f of s.field_reads) wholeRead(f, 'read');
  for (const f of s.field_writes) {
    const c = classOf(f);
    if (c === 'state' || c === 'latency') out.state_writes.push([comp, f]);
    else if (c === 'next') out.next_writes.push({ comp, field: f, elem: null });
    else if (c === 'pending') {
      err(`${ctx}: direct assignment to #[pending] field \`${f}\`; use set()`);
    } else if (c === 'caller') {
      err(`${ctx}: assignment to #[caller] field \`${f}\` outside construct`);
    } else if (c === 'plain') out.plain_writes.push([comp, f]);
    else if (c === 'probe') {
      err(`${ctx}: probe layers (§1): assignment to #[probe] field \`${f}\`; probe values are computed by the declared expr, sampled end-of-tick`);
    } else if (c === 'ghost') {
      err(`${ctx}: Tier 2 ghost state: direct assignment to #[ghost] field \`${f}\`; ghost fields are written only through ghost!(self.${f} = ..)`);
    }
  }
  for (const f of s.helper_ref) wholeRead(f, 'read');
  for (const f of s.helper_mut) {
    const c = classOf(f);
    if (c === 'state' || c === 'latency') {
      out.state_reads.push([comp, f]);
      out.state_writes.push([comp, f]);
    } else if (c === 'pending') {
      const k = { comp, field: f, elem: null };
      out.valid_tests.push(k);
      out.peeks.push(k);
      out.consumed_tests.push(k);
      out.set_writes.push(k);
      out.consume_writes.push(k);
      out.payload_writes.push(k);
    } else if (c === 'next') {
      const k = { comp, field: f, elem: null };
      out.next_reads.push(k);
      out.next_writes.push(k);
      out.next_takes.push(k);
    } else if (c === 'caller' || c === 'plain') {
      out.plain_writes.push([comp, f]);
    } else if (c === 'probe') {
      err(`${ctx}: probe layers (§1): &mut helper reference to #[probe] field \`${f}\` in checked code; probes are observation only`);
    } else if (c === 'ghost') {
      err(`${ctx}: Tier 2 ghost state: &mut helper reference to #[ghost] field \`${f}\` in model code; ghost fields are written only through ghost!(..)`);
    }
  }
  for (const r of s.helper_writes) {
    const c = classOf(r.field);
    if (c === 'state' || c === 'latency') {
      out.state_reads.push([comp, r.field]);
      out.state_writes.push([comp, r.field]);
    } else if (c === 'pending') {
      out.set_writes.push(key(r));
      out.consume_writes.push(key(r));
    } else if (c === 'next') out.next_writes.push(key(r));
    else if (c === 'caller') {
      err(`${ctx}: &mut helper write to #[caller] field \`${r.field}\``);
    } else if (c === 'plain') out.plain_writes.push([comp, r.field]);
    else if (c === 'probe') {
      err(`${ctx}: probe layers (§1): &mut helper write to #[probe] field \`${r.field}\` in checked code; probes are observation only`);
    } else if (c === 'ghost') {
      err(`${ctx}: Tier 2 ghost state: &mut helper write to #[ghost] field \`${r.field}\` in model code; ghost fields are written only through ghost!(..)`);
    }
  }
  for (const r of s.helper_mut_fields) {
    classOf(r.field);
    out.helper_mut.push(key(r));
  }
  for (const f of s.helper_mut) {
    out.helper_mut.push({ comp, field: f, elem: null });
  }
  for (const r of s.consume_before_set) {
    out.consume_before_set.push(key(r));
  }
  return out;
}

function phaseCheck(input, phase, s, r, ctx) {
  const bad = (what, field) => `${ctx}: phase violation (§2): ${what} \`${field}\``;
  for (const k of r.helper_mut) {
    const cls = fieldClass(input, k.comp, k.field);
    const writable =
      phase === 'Callee' ? cls === 'pending'
      : phase === 'Once' ? (cls === 'pending' || cls === 'next')
      : (cls === 'state' || cls === 'pending');
    if (!writable) {
      const phaseName = phase === 'Callee' ? '#[callee]'
        : phase === 'Once' ? '#[once]' : '#[commit]';
      err(bad(`&mut helper argument names a field not writable in the ${phaseName} phase:`, k.field));
    }
  }
  if (phase === 'Callee') {
    if (s.calls.length) {
      err(`${ctx}: phase violation (§2): #[callee] bodies make no interface calls`);
    }
    const sw = r.state_writes.find(([c, f]) => fieldClass(input, c, f) !== 'latency');
    if (sw) err(bad('#[callee] may not write #[state] field', sw[1]));
    if (r.next_writes.length) err(bad('#[callee] may not write #[next] field', r.next_writes[0].field));
    if (r.next_takes.length) err(bad('#[callee] may not take #[next] field', r.next_takes[0].field));
    if (r.plain_writes.length) err(bad('#[callee] may not write plain field', r.plain_writes[0][1]));
  } else if (phase === 'Once') {
    if (r.state_writes.length) {
      err(bad('#[once] may not write #[state] field (state changes in #[commit] / via #[next])', r.state_writes[0][1]));
    }
    if (r.plain_writes.length) err(bad('#[once] may not write plain field', r.plain_writes[0][1]));
  } else {
    if (s.calls.length) {
      err(`${ctx}: phase violation (§2): #[commit] has no caller interfaces to call`);
    }
    if (r.set_writes.length) {
      err(bad('#[commit] may only consume #[pending] slots / drain batches, not set/push', r.set_writes[0].field));
    }
    if (r.payload_writes.length) {
      err(bad('#[commit] may only consume #[pending] slots, not payload-write', r.payload_writes[0].field));
    }
    if (r.next_writes.length) err(bad('#[commit] may not write #[next] field', r.next_writes[0].field));
    if (r.next_takes.length) err(bad('#[commit] may not take #[next] field', r.next_takes[0].field));
    if (r.plain_writes.length) err(bad('#[commit] may not write plain field', r.plain_writes[0][1]));
  }
}

function rdyReads(input, inst) {
  const out = emptyRSum();
  out.valid_tests.push(...inst.guard_rsum.valid_tests);
  out.consumed_tests.push(...inst.guard_rsum.consumed_tests);
  out.control_tests.push(...inst.guard_rsum.control_tests);
  out.state_reads.push(...inst.guard_rsum.state_reads);
  for (const s of inst.rsum.set_writes) {
    if (inst.rsum.consume_before_set.some((c) => slotOverlaps(c, s))) continue;
    if (fieldIsBatch(input, s.comp, s.field)) {
      out.control_tests.push(s);
    } else {
      out.valid_tests.push(s);
      out.consumed_tests.push(s);
    }
  }
  return out;
}

function targetId(t) {
  return `${t.sim}\0${t.comp}\0${t.method}\0${t.index === null ? '' : t.index}`;
}
function targetEq(a, b) {
  return a.sim === b.sim && a.comp === b.comp && a.method === b.method &&
    a.index === b.index;
}

export function elaborate(input) {
  // ---- registration identity ----
  for (const comp of input.comps) {
    for (const f of comp.fields) {
      for (const e of f.embedded ?? []) {
        if (e.kind === 'component') {
          err(`${comp.name}.${f.name} embeds component \`${e.ty}\` by value: registration is explicit, so the embedded instance would never tick; add it with sim.add(...) and reach it through interfaces`);
        } else if (e.sim !== input.sim_id || e.comp >= input.comps.length) {
          err(`${comp.name}.${f.name} holds a handle to a component registered in a different Sim (not registered in this Sim); add the component to this Sim and store that handle`);
        }
      }
    }
  }
  for (const cf of input.caller_fields) {
    const t = cf.target;
    if (t) {
      if (t.sim !== input.sim_id) {
        err(`#[caller] field ${compName(input, cf.comp)}.${cf.name} is bound to method \`${t.method}\` on a component registered in a different Sim (not registered in this Sim); add the target component to this Sim and bind to its handle`);
      }
      if (t.comp >= input.comps.length) {
        err(`#[caller] field ${compName(input, cf.comp)}.${cf.name} is bound to method \`${t.method}\` on unregistered component id ${t.comp}`);
      }
    }
  }

  // ---- synth closure (D1) ----
  {
    const childOfSynth = new Set();
    for (const c of input.comps) {
      if (c.synth !== 'synth') continue;
      for (const f of c.fields) {
        for (const e of f.embedded ?? []) {
          if (e.kind === 'handle') childOfSynth.add(e.comp);
        }
      }
    }
    const visited = new Set();
    const walk = (comp, path) => {
      if (visited.has(comp)) return;
      visited.add(comp);
      for (const f of input.comps[comp].fields) {
        for (const e of f.embedded ?? []) {
          if (e.kind !== 'handle') continue;
          const child = input.comps[e.comp];
          const childPath = `${path}.${f.name} -> ${child.name}`;
          if (child.synth === 'synth') walk(e.comp, childPath);
          else if (child.synth === 'blackbox') { /* leaf */ }
          else {
            err(`synth closure (D1): ${childPath} is not marked #[cl_component(synth)] or #[cl_component(blackbox)]; a synth component's children must be in the synthesizable subset or declared blackbox — mark ${child.name} synth, declare it blackbox, or move it outside the synth hierarchy (a caller interface bound to it would be an external interface, not a child)`);
          }
        }
      }
    };
    input.comps.forEach((comp, ci) => {
      if (comp.synth === 'synth' && !childOfSynth.has(ci)) walk(ci, comp.name);
    });
    input.comps.forEach((comp, ci) => {
      if (comp.synth === 'synth' && !visited.has(ci)) walk(ci, comp.name);
    });
  }

  // ---- bindings ----
  const bindKey = (comp, name, elem) => `${comp}\0${name}\0${elem === null ? '' : elem}`;
  const bindings = new Map();
  const declaredMap = new Map();
  const contractMap = new Map();
  for (const cf of input.caller_fields) {
    if (cf.target) {
      const k = bindKey(cf.comp, cf.name, cf.elem);
      bindings.set(k, cf.target);
      if (cf.declared) declaredMap.set(k, cf.declared);
      if (cf.contract) contractMap.set(k, cf.contract);
    } else {
      err(`unbound #[caller] field ${compName(input, cf.comp)}.${cf.name}${cf.elem !== null ? `[${cf.elem}]` : ''}: every caller interface must be bound before elaboration`);
    }
  }

  // ---- method instances ----
  const methodDef = (t) => {
    const i = input.methods.findIndex((m) => m.comp === t.comp && m.name === t.method);
    if (i < 0) {
      err(`bound target ${compName(input, t.comp)}.${t.method} is not a #[callee] method of that component`);
    }
    return i;
  };
  const instTargets = [];
  const addTarget = (t) => {
    if (!instTargets.some((x) => targetEq(x, t))) instTargets.push(t);
  };
  for (const t of bindings.values()) addTarget(t);
  for (const t of input.externals) addTarget(t);
  for (const m of input.methods) {
    if (!m.family) {
      addTarget({ sim: input.sim_id, comp: m.comp, method: m.name, index: null });
    }
  }
  const insts = [];
  for (const t of instTargets) {
    const def = input.methods[methodDef(t)];
    if (def.family && t.index === null) {
      err(`indexed callee family ${compName(input, t.comp)}.${t.method} bound without a bind-time index`);
    }
    if (!def.family && t.index !== null) {
      err(`${compName(input, t.comp)}.${t.method} is not an indexed family but was bound with an index`);
    }
    const display = t.index !== null
      ? `${compName(input, t.comp)}.${t.method}[${t.index}]`
      : `${compName(input, t.comp)}.${t.method}`;
    const rsum = resolve(input, t.comp, def.summary, t.index, display);
    phaseCheck(input, 'Callee', def.summary, rsum, display);
    const guardRsum = resolve(input, t.comp, def.guard, t.index, display);
    if (guardRsum.peeks.length) {
      err(`${display}: explicit guard may test pending validity/consumed and batch occupancy (len()/is_empty()/is_full()) but never payload values or batch entries (§3); guard peeks ${slotDisplay(input, guardRsum.peeks[0])}`);
    }
    if (def.guard.calls.length) {
      err(`${display}: explicit guard must be a pure test over #[state], pending validity/consumed, and batch occupancy (§3); guards make no interface calls, not even rdy() through a #[caller] field`);
    }
    if (guardRsum.set_writes.length || guardRsum.consume_writes.length ||
        guardRsum.payload_writes.length || guardRsum.next_writes.length ||
        guardRsum.helper_mut.length) {
      err(`${display}: explicit guard must be a pure test over #[state], pending validity/consumed, and batch occupancy (§3)`);
    }
    insts.push({
      target: t, rsum, guard_rsum: guardRsum,
      vis: def.vis, display, latency: def.latency,
    });
  }
  const instOf = (t) => insts.find((i) => targetEq(i.target, t));

  // ---- declared ⊇ derived (§3) ----
  for (const [k, declared] of declaredMap) {
    const inst = instOf(bindings.get(k));
    const check = (what, derived, decl) => {
      for (const kk of derived) {
        if (!decl.includes(kk.field)) {
          err(`bind check failed: declared interface summary for ${inst.display} does not cover derived ${what} of field \`${kk.field}\` (declared must be a superset of derived, §3)`);
        }
      }
    };
    check('set-write', inst.rsum.set_writes, declared.set_writes);
    check('consume-write', inst.rsum.consume_writes, declared.consume_writes);
    check('payload-write', inst.rsum.payload_writes, declared.payload_writes);
    const reads = [
      ...inst.rsum.valid_tests, ...inst.rsum.peeks,
      ...inst.rsum.consumed_tests, ...inst.rsum.control_tests,
    ];
    check('read', reads, declared.reads);
  }

  // ---- interface contracts ----
  for (const [k, contract] of contractMap) {
    const t = bindings.get(k);
    const def = input.methods[methodDef(t)];
    if (def.name !== contract.method) {
      const [comp, name] = k.split('\0');
      err(`bind: contract caller ${compName(input, Number(comp))}.${name} for ${contract.interface}.${contract.method} bound to method \`${def.name}\` (contract method name must match) (§3 API/impl)`);
    }
    checkContract(contract, `${compName(input, t.comp)}.${def.name}`, def.summary, def.vis);
  }
  input.comps.forEach((comp, ci) => {
    for (const contract of comp.interfaces ?? []) {
      const def = input.methods.find((m) => m.comp === ci && m.name === contract.method);
      if (!def) {
        err(`implements: ${comp.name}.${contract.method} declares interface ${contract.interface} but has no #[callee] method \`${contract.method}\` (§3 API/impl)`);
      }
      checkContract(contract, `${comp.name}.${def.name}`, def.summary, def.vis);
    }
  });
  input.externals.forEach((t, i) => {
    const declared = input.external_declared[i];
    if (!declared) return;
    const inst = instOf(t);
    const check = (what, derived, decl) => {
      for (const kk of derived) {
        if (!decl.includes(kk.field)) {
          err(`bind check failed: declared interface summary for ${inst.display} does not cover derived ${what} of field \`${kk.field}\` (declared must be a superset of derived, §3)`);
        }
      }
    };
    check('set-write', inst.rsum.set_writes, declared.set_writes);
    check('consume-write', inst.rsum.consume_writes, declared.consume_writes);
    check('payload-write', inst.rsum.payload_writes, declared.payload_writes);
  });

  // ---- resolve actions; unique call site ----
  const calling = new Map(); // targetId -> {target, callers: [ai|null]}
  const callingEntry = (t) => {
    const id = targetId(t);
    if (!calling.has(id)) calling.set(id, { target: t, callers: [] });
    return calling.get(id);
  };
  for (const t of input.externals) callingEntry(t).callers.push(null);
  const ownRsum = [];
  const mergedRsum = [];
  const actionTouch = [];
  input.actions.forEach((a, ai) => {
    const display = actionDisplay(input, ai);
    const own = resolve(input, a.comp, a.summary, null, display);
    phaseCheck(input, a.kind === 'once' ? 'Once' : 'Commit', a.summary, own, display);
    const merged = emptyRSum();
    rsumExtend(merged, own);
    const touch = [a.comp];
    if (a.kind === 'once') {
      for (const site of a.summary.calls) {
        const info = fieldInfo(input, a.comp, site.caller_field);
        if (!info) err(`${display}: call through unknown field \`${site.caller_field}\``);
        if (info.class !== 'caller') {
          err(`${display}: call/try_call/rdy through ${classDisplay(info.class)} field \`${site.caller_field}\` (only #[caller] fields are interfaces)`);
        }
        let targets;
        if (site.elem !== 'whole' && site.elem !== 'family') {
          const i = site.elem.index;
          const t = bindings.get(bindKey(a.comp, site.caller_field, i));
          if (!t) {
            err(`${display}: unbound caller element ${compName(input, a.comp)}.${site.caller_field}[${i}]`);
          }
          targets = [t];
        } else if (info.single) {
          const t = bindings.get(bindKey(a.comp, site.caller_field, null));
          if (!t) {
            err(`${display}: unbound #[caller] field ${compName(input, a.comp)}.${site.caller_field}`);
          }
          targets = [t];
        } else {
          targets = [];
          for (let i = 0; i < info.shape_len; i++) {
            const t = bindings.get(bindKey(a.comp, site.caller_field, i));
            if (t) targets.push(t);
          }
        }
        for (const t of targets) {
          const inst = instOf(t);
          if (t.comp === a.comp && !inst.latency) {
            err(`${display}: self-call through caller field \`${site.caller_field}\` bound to its own component ${compName(input, a.comp)}; the callee would re-borrow the component already borrowed by the calling action (combinational self-loop) — use a pending/next boundary inside the component or a separate component`);
          }
          if (!touch.includes(t.comp)) touch.push(t.comp);
          rsumExtend(merged, rdyReads(input, inst));
          if (site.form === 'Rdy') { /* rdy reads only */ }
          else if (site.form === 'RespValid' || site.form === 'Resp') {
            if (!inst.latency) {
              err(`${display}: resp_valid()/resp() through \`${site.caller_field}\` bound to ${inst.display}, which is not a #[latency(..)] unit`);
            }
            const field = latencyStateField(t.method);
            merged.state_reads.push([t.comp, field]);
            if (site.form === 'Resp') merged.state_writes.push([t.comp, field]);
          } else {
            rsumExtend(merged, inst.rsum);
            const entry = callingEntry(t);
            if (!entry.callers.includes(ai)) entry.callers.push(ai);
          }
        }
      }
    }
    ownRsum.push(own);
    mergedRsum.push(merged);
    actionTouch.push(touch);
  });
  for (const { target, callers } of calling.values()) {
    if (callers.length > 1) {
      const names = callers.map((c) =>
        c === null ? 'testbench' : actionDisplay(input, c));
      err(`unique call site violated (§3): callee method ${instOf(target).display} has ${callers.length} calling actions (${names.join(', ')}); each method has exactly one calling action — insert an explicit arbiter component`);
    }
  }

  // ---- unique consumer (§1) ----
  const consumers = [];
  input.actions.forEach((a, ai) => {
    for (const s of ownRsum[ai].consume_writes) {
      consumers.push({
        display: actionDisplay(input, ai), slot: s,
        node: null, action: ai, target: null,
      });
    }
  });
  for (const inst of insts) {
    for (const s of inst.rsum.consume_writes) {
      consumers.push({
        display: inst.display, slot: s,
        node: null, action: null, target: inst.target,
      });
    }
  }
  for (let i = 0; i < consumers.length; i++) {
    for (let j = i + 1; j < consumers.length; j++) {
      const x = consumers[i];
      const y = consumers[j];
      if (x.display !== y.display && slotOverlaps(x.slot, y.slot)) {
        err(`unique consumer violated (§1): slot ${slotDisplay(input, x.slot)} is consumed by both ${x.display} and ${y.display}; at most one consume (or batch drain/clear) action per slot/batch per component — everyone else reads with peek()/as_slice()`);
      }
    }
  }

  // ---- single #[next] writer / take ----
  const nextWriters = new Map();
  const nextTakes = new Map();
  const addNext = (map, k, ai) => {
    const id = slotKeyId(k);
    if (!map.has(id)) map.set(id, { key: k, actions: [] });
    const e = map.get(id);
    if (!e.actions.includes(ai)) e.actions.push(ai);
  };
  input.actions.forEach((a, ai) => {
    if (a.kind !== 'once') return;
    for (const k of mergedRsum[ai].next_writes) addNext(nextWriters, k, ai);
    for (const k of mergedRsum[ai].next_takes) addNext(nextTakes, k, ai);
  });
  for (const { key, actions } of nextWriters.values()) {
    if (actions.length > 1) {
      const names = actions.map((ai) => actionDisplay(input, ai));
      err(`single-writer #[next] violated (§1): ${slotDisplay(input, key)} is written by ${actions.length} #[once] blocks (${names.join(', ')}); write the override as if/else inside one writer block`);
    }
  }
  for (const { key, actions } of nextTakes.values()) {
    if (actions.length > 1) {
      const names = actions.map((ai) => actionDisplay(input, ai));
      err(`at most one take() per #[next] field per cycle (§5): ${slotDisplay(input, key)} is taken by ${names.join(', ')}`);
    }
  }

  // ---- commit discipline (§6) ----
  for (let comp = 0; comp < input.comps.length; comp++) {
    const commits = input.actions
      .map((a, i) => [a, i])
      .filter(([a]) => a.comp === comp && a.kind === 'commit')
      .map(([, i]) => i);
    for (const x of commits) {
      for (const y of commits) {
        if (x === y) continue;
        for (const [, f] of ownRsum[x].state_writes) {
          if (ownRsum[y].state_writes.some(([, g]) => g === f)) {
            err(`commit discipline violated (§6): #[state] field ${compName(input, comp)}.${f} is written by both ${actionDisplay(input, x)} and ${actionDisplay(input, y)}; commit blocks write disjoint state`);
          }
          if (ownRsum[y].state_reads.some(([, g]) => g === f)) {
            err(`commit discipline violated (§6): ${actionDisplay(input, y)} reads #[state] field ${compName(input, comp)}.${f} written by ${actionDisplay(input, x)}; declaration order must not decide old-vs-new`);
          }
        }
      }
    }
  }

  // ---- vis resolution ----
  const slotVis = new Map();
  input.comps.forEach((comp, ci) => {
    for (const f of comp.fields) {
      if (f.vis) slotVis.set(`${ci}\0${f.name}`, f.vis);
    }
  });
  for (const inst of insts) {
    if (!inst.vis) continue;
    for (const s of inst.rsum.set_writes) {
      const k = `${s.comp}\0${s.field}`;
      const existing = slotVis.get(k);
      if (existing !== undefined && existing !== inst.vis) {
        err(`conflicting vis classes for slot ${slotDisplay(input, s)}: ${existing} vs ${inst.vis} (declared on field / setting method ${inst.display})`);
      }
      slotVis.set(k, inst.vis);
    }
  }

  // ---- schedule graph (§5) ----
  const onceActions = input.actions
    .map((a, i) => [a, i])
    .filter(([a]) => a.kind === 'once')
    .map(([, i]) => i);
  const nNodes = onceActions.length + input.externals.length;
  const externalNodeOf = (t) => {
    const i = input.externals.findIndex((x) => targetEq(x, t));
    return i < 0 ? null : onceActions.length + i;
  };
  const nodeOfAction = new Map(onceActions.map((ai, n) => [ai, n]));
  const nodeRsum = onceActions.map((ai) => {
    const r = emptyRSum();
    rsumExtend(r, mergedRsum[ai]);
    return r;
  });
  const nodeDisplay = onceActions.map((ai) => actionDisplay(input, ai));
  for (const t of input.externals) {
    const inst = instOf(t);
    const r = emptyRSum();
    rsumExtend(r, inst.rsum);
    rsumExtend(r, rdyReads(input, inst));
    if (inst.latency) {
      const field = latencyStateField(t.method);
      r.state_reads.push([t.comp, field]);
      r.state_writes.push([t.comp, field]);
    }
    nodeRsum.push(r);
    nodeDisplay.push(`testbench(${inst.display})`);
  }
  for (const c of consumers) {
    if (c.action !== null) {
      c.node = nodeOfAction.has(c.action) ? nodeOfAction.get(c.action) : null;
    } else if (c.target) {
      const entry = calling.get(targetId(c.target));
      const first = entry && entry.callers.length ? entry.callers[0] : undefined;
      if (first !== undefined && first !== null) {
        c.node = nodeOfAction.has(first) ? nodeOfAction.get(first) : null;
      } else if (first === null) {
        c.node = externalNodeOf(c.target);
      } else c.node = null;
    }
  }

  const edges = new Set();
  const addEdge = (a, b) => {
    if (a !== b) edges.add(`${a},${b}`);
  };
  for (const { key, actions } of nextWriters.values()) {
    const w = nodeOfAction.get(actions[0]);
    nodeRsum.forEach((r, n) => {
      if (r.next_reads.some((x) => slotOverlaps(x, key))) addEdge(w, n);
      if (r.next_takes.some((x) => slotOverlaps(x, key))) addEdge(w, n);
    });
  }
  for (const { key, actions } of nextTakes.values()) {
    const t = nodeOfAction.get(actions[0]);
    nodeRsum.forEach((r, n) => {
      if (r.next_reads.some((x) => slotOverlaps(x, key))) addEdge(n, t);
    });
  }
  const nodeTouches = nodeRsum.map(slotTouches);
  for (const [k, vis] of slotVis) {
    const [compS, field] = k.split('\0');
    const comp = Number(compS);
    for (let sNode = 0; sNode < nNodes; sNode++) {
      const setterRefs = nodeRsum[sNode].set_writes.filter(
        (kk) => kk.comp === comp && kk.field === field);
      if (!setterRefs.length) continue;
      for (let oNode = 0; oNode < nNodes; oNode++) {
        if (oNode === sNode) continue;
        const touches = nodeTouches[oNode].some(([kk]) =>
          kk.comp === comp && kk.field === field &&
          setterRefs.some((s) => slotOverlaps(s, kk)));
        if (touches) {
          if (vis === 'bypass') addEdge(sNode, oNode);
          else addEdge(oNode, sNode);
        }
      }
    }
  }
  const resolveWitness = (comp, name) => {
    for (let ai = 0; ai < input.actions.length; ai++) {
      const a = input.actions[ai];
      if (a.comp === comp && a.name === name && a.kind === 'once') {
        return nodeOfAction.get(ai);
      }
    }
    const targets = instTargets.filter((t) => t.comp === comp && t.method === name);
    if (targets.length === 1) {
      const entry = calling.get(targetId(targets[0]));
      const first = entry && entry.callers.length ? entry.callers[0] : undefined;
      if (first !== undefined && first !== null) return nodeOfAction.get(first);
      if (first === null) {
        const n = externalNodeOf(targets[0]);
        if (n !== null) return n;
      }
      err(`order witness: method ${compName(input, comp)}.${name} has no calling action to sequence`);
    }
    err(`order witness: no #[once] block or uniquely-called #[callee] method named \`${name}\` in ${compName(input, comp)}`);
  };
  for (const [ac, an, bc, bn] of input.witnesses ?? []) {
    addEdge(resolveWitness(ac, an), resolveWitness(bc, bn));
  }

  const adj = Array.from({ length: nNodes }, () => []);
  for (const e of edges) {
    const [a, b] = e.split(',').map(Number);
    adj[a].push(b);
  }
  for (const v of adj) v.sort((x, y) => x - y);
  {
    const mark = new Array(nNodes).fill(0); // 0 white 1 gray 2 black
    const stack = [];
    const dfs = (u) => {
      mark[u] = 1;
      stack.push(u);
      for (const v of adj[u]) {
        if (mark[v] === 1) {
          const pos = stack.indexOf(v);
          return [...stack.slice(pos), v];
        }
        if (mark[v] === 0) {
          const cyc = dfs(v);
          if (cyc) return cyc;
        }
      }
      stack.pop();
      mark[u] = 2;
      return null;
    };
    for (let u = 0; u < nNodes; u++) {
      if (mark[u] === 0) {
        const cyc = dfs(u);
        if (cyc) {
          const names = cyc.map((n) => nodeDisplay[n]);
          err(`schedule cycle (§5): ${names.join(' -> ')} — a combinational loop through #[once] blocks; break it with a Pending/COMMIT boundary (a register)`);
        }
      }
    }
  }

  // Reachability (transitive closure).
  const reach = Array.from({ length: nNodes }, () => new Array(nNodes).fill(false));
  for (const e of edges) {
    const [a, b] = e.split(',').map(Number);
    reach[a][b] = true;
  }
  for (let k = 0; k < nNodes; k++) {
    for (let i = 0; i < nNodes; i++) {
      if (reach[i][k]) {
        for (let j = 0; j < nNodes; j++) {
          if (reach[k][j]) reach[i][j] = true;
        }
      }
    }
  }

  // Observable-pair ambiguity rejection (§5).
  for (let i = 0; i < nNodes; i++) {
    for (let j = i + 1; j < nNodes; j++) {
      if (reach[i][j] || reach[j][i]) continue;
      for (const [ka, opa] of nodeTouches[i]) {
        for (const [kb, opb] of nodeTouches[j]) {
          if (slotOverlaps(ka, kb) &&
              observable(opa, opb, fieldIsBatch(input, ka.comp, ka.field))) {
            err(`ambiguous ordering (§5): slot ${slotDisplay(input, ka)} — ${nodeDisplay[i]} performs ${OP_NAME[opa]} and ${nodeDisplay[j]} performs ${OP_NAME[opb]}, and nothing sequences them (no vis class on the slot/setting method, no derived edge, no order witness). Declare vis = bypass|pipe or add an order witness; ambiguity is rejected, not scheduled`);
          }
        }
      }
    }
  }

  // Two sets with no consume sequenced between them (§5).
  {
    const setters = new Map();
    nodeRsum.forEach((r, n) => {
      for (const k of r.set_writes) {
        const id = `${k.comp}\0${k.field}`;
        if (!setters.has(id)) setters.set(id, { comp: k.comp, field: k.field, entries: [] });
        setters.get(id).entries.push([n, k]);
      }
    });
    for (const { comp, field, entries } of setters.values()) {
      if (fieldIsBatch(input, comp, field)) continue;
      const nodes = [];
      for (const [n] of entries) if (!nodes.includes(n)) nodes.push(n);
      if (nodes.length < 2) continue;
      const overlappingPairs = [];
      for (const a of nodes) {
        for (const b of nodes) {
          if (a < b) {
            const ov = entries.filter(([n]) => n === a).some(([, ka]) =>
              entries.filter(([n]) => n === b).some(([, kb]) => slotOverlaps(ka, kb)));
            if (ov) overlappingPairs.push([a, b]);
          }
        }
      }
      if (!overlappingPairs.length) continue;
      const ordered = [...nodes].sort((a, b) => {
        if (reach[a][b]) return -1;
        if (reach[b][a]) return 1;
        return a - b;
      });
      const consumer = consumers.find(
        (c) => c.slot.comp === comp && c.slot.field === field);
      const consumerNode = consumer ? consumer.node : null;
      for (let w = 0; w + 1 < ordered.length; w++) {
        const s1 = ordered[w];
        const s2 = ordered[w + 1];
        if (!overlappingPairs.some(([a, b]) =>
          (a === s1 && b === s2) || (a === s2 && b === s1))) continue;
        let ok;
        if (consumerNode !== null && consumerNode === s2) {
          ok = nodeRsum[s2].consume_writes.some(
            (k) => k.comp === comp && k.field === field);
        } else if (consumerNode !== null) {
          const c = consumerNode;
          ok = (c === s1 || reach[s1][c]) && (c === s2 || reach[c][s2]) && c !== s1;
        } else ok = false;
        if (!ok) {
          err(`ambiguous slot lifecycle (§5): slot ${compName(input, comp)}.${field} is set by both ${nodeDisplay[s1]} and ${nodeDisplay[s2]} with no consume sequenced between them; the lifecycle machine has no set->set path`);
        }
      }
    }
  }

  // Topological order.
  const order = (() => {
    const indeg = new Array(nNodes).fill(0);
    for (const e of edges) indeg[Number(e.split(',')[1])] += 1;
    const ready = [];
    for (let n = 0; n < nNodes; n++) if (indeg[n] === 0) ready.push(n);
    const out = [];
    let rngState = (BigInt(input.seed ?? 0) + 0x9E3779B97F4A7C15n) &
      0xFFFFFFFFFFFFFFFFn;
    const nextRand = () => {
      let x = rngState;
      x ^= x >> 12n;
      x = (x ^ (x << 25n)) & 0xFFFFFFFFFFFFFFFFn;
      x ^= x >> 27n;
      rngState = x;
      return (x * 0x2545F4914F6CDD1Dn) & 0xFFFFFFFFFFFFFFFFn;
    };
    while (ready.length) {
      let pick;
      if (input.seed !== null && input.seed !== undefined) {
        pick = Number(nextRand() % BigInt(ready.length));
      } else {
        pick = 0;
        for (let i = 1; i < ready.length; i++) {
          if (nodeDisplay[ready[i]] < nodeDisplay[ready[pick]]) pick = i;
        }
      }
      const n = ready.splice(pick, 1)[0];
      out.push(n);
      for (const m of adj[n]) {
        indeg[m] -= 1;
        if (indeg[m] === 0) ready.push(m);
      }
    }
    return out;
  })();

  const nodeNames = order.map((n) => nodeDisplay[n]);

  // Parallel plan.
  const parallelPlan = (() => {
    const depth = new Array(nNodes).fill(0);
    for (const n of order) {
      for (const m of adj[n]) depth[m] = Math.max(depth[m], depth[n] + 1);
    }
    const maxDepth = depth.length ? Math.max(...depth) : 0;
    const plan = [];
    for (let d = 0; d <= maxDepth; d++) {
      let batch = [];
      let batchTouch = [];
      for (const n of order) {
        if (depth[n] !== d) continue;
        if (n >= onceActions.length) {
          if (batch.length) {
            plan.push({ batch });
            batch = [];
            batchTouch = [];
          }
          plan.push({ external: n - onceActions.length });
          continue;
        }
        const ai = onceActions[n];
        const touch = actionTouch[ai];
        if (touch.some((c) => batchTouch.includes(c))) {
          plan.push({ batch });
          batch = [];
          batchTouch = [];
        }
        batchTouch.push(...touch);
        batch.push(ai);
      }
      if (batch.length) plan.push({ batch });
    }
    return plan;
  })();

  return {
    order: order.map((n) =>
      n >= onceActions.length
        ? { external: n - onceActions.length }
        : { action: onceActions[n] }),
    node_names: nodeNames,
    parallel_plan: parallelPlan,
    action_touch: actionTouch,
  };
}
