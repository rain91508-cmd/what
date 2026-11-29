/**
 * Recursive waveform signal expansion.
 *
 * SystemVerilog structs and arrays are flattened into a single wide vector in
 * the FST (e.g. an array of structs `bht_q[N-1:0]` becomes one vector of width
 * N * struct_width). The WASM provider already supports bit-range extraction
 * via the `@[msb:lsb]` suffix, so every expanded child (struct member, array
 * element, individual bit) is simply a bit-range of the SAME top signal. This
 * module computes those bit-ranges (and the nested structure) recursively,
 * producing a flat list of rows that the waveform signal list can render and
 * the value fetcher can query.
 *
 * Expansion rules (see feature request):
 *  1. enum   -> leaf (no children); displayed with its literal name.
 *  2. struct -> one child per field member (recursively expandable).
 *  3. array  -> expand ONLY the first dimension (one child per element);
 *               remaining dims / element type stay expandable (recursion).
 *  4. rules 2 & 3 nest arbitrarily (array-of-struct, struct-with-array, ...).
 *  5. plain multi-bit vector -> individual bits (leaf).
 */

import {
  Signal,
  SignalDef,
  SignalType,
  EnumLiteral,
  SignalArrayDim,
} from '../../types/kdb';
import { DisplayFormat } from '../../types/dataProvider';

/** Signal shape carrying an optional waveform-instance id. */
export type ExpSignal = Signal & {
  /** Set on children produced by expanding one array dimension, so the
   *  synthesis fallback never re-expands an element as a nested array. */
  unique_id?: number;
  isArrayElement?: boolean;
};

/** A single expandable/displayable descendant row in the waveform list. */
export interface ExpandedRow {
  /** Stable key for expand state and the value manager (negative). */
  rowKey: number;
  /** Text shown in the name column (member name or `[idx]`). */
  displayName: string;
  /** Name passed to the WASM provider to fetch the value. */
  queryName: string;
  /** When set, this row is itself a real server signal (an element of an
   *  unpacked array), so its children extract bits from THIS name rather
   *  than from the top signal. */
  queryBase?: string;
  /** Signal carrying the relative structure (type, members, arrayDims, ...). */
  signal: ExpSignal;
  /** Absolute bit bounds of this row within the top signal. */
  absMsb: number;
  absLsb: number;
  /** Depth relative to the top signal (top children == 1). */
  relativeLevel: number;
  /** Whether this row can be further expanded. */
  expandable: boolean;
  /** Default display format for this row (enum -> 'enum', bit -> 'bin'). */
  defaultFormat: DisplayFormat;
  /** Enum literal table when this row is an enum leaf. */
  enumLiterals?: EnumLiteral[];
  isSigned?: boolean;
}

/** Stable, session-unique negative keys for expanded child rows. */
const keyMap = new Map<string, number>();
let keyCounter = -1000000; // keep well clear of top unique_ids and bit keys
function rowKeyFor(name: string): number {
  let k = keyMap.get(name);
  if (k === undefined) {
    k = keyCounter--;
    keyMap.set(name, k);
  }
  return k;
}

/** Stable synthetic globalIds for rows that are real signals in their own
 *  right but have no KDB signal def (unpacked-array elements). They need a
 *  distinct globalId because draw_sig_id (and thus the OPFS cache slot) is
 *  derived from it. Allocated from a high range clear of real KDB ids;
 *  must stay non-negative — the WASM side parses global_id as u64. */
const synthIdMap = new Map<string, number>();
let synthIdCounter = 1_000_000_000;
export function syntheticGlobalIdFor(name: string): number {
  let id = synthIdMap.get(name);
  if (id === undefined) {
    id = synthIdCounter++;
    synthIdMap.set(name, id);
  }
  return id;
}

/** Strip a trailing `[msb:lsb]` bit-range suffix (added by the KDB manager). */
export function stripBitSuffix(fullName: string): string {
  return fullName.replace(/\[\d+:\d+\]$/, '');
}

/** True for an unpacked array: elements are separate server signals, not
 *  bit-slices of one parent vector. */
export function isUnpackedArray(def: { unpackedArray?: boolean; arrayDims?: SignalArrayDim[] }): boolean {
  return def.unpackedArray === true && !!def.arrayDims && def.arrayDims.length > 0;
}

/** Server-side name of one unpacked-array element: insert `[index]` before
 *  the trailing bit-range suffix (`a.b.mem[44:0]` -> `a.b.mem[3][44:0]`). */
export function elementQueryName(base: string, index: number): string {
  const m = base.match(/^(.*?)(\[\d+:\d+\])$/);
  if (m) return `${m[1]}[${index}]${m[2]}`;
  return `${base}[${index}]`;
}

/**
 * Recursively compute the flattened bit width of a type.
 * `members` win over `msb/lsb`; `arrayDims` multiply by the product of sizes.
 */
export function flattenedWidth(def: {
  msb?: number;
  lsb?: number;
  members?: SignalDef[];
  arrayDims?: SignalArrayDim[];
  type?: SignalType;
  signalType?: SignalType;
}): number {
  let elemW = 1;
  if (def.members && def.members.length > 0) {
    // Union members overlap, so the union's width is its widest member,
    // not the sum (struct members pack sequentially and do sum).
    const kind = def.type ?? def.signalType;
    elemW = kind === SignalType.UNION
      ? Math.max(...def.members.map(m => flattenedWidth(m)))
      : def.members.reduce((s, m) => s + flattenedWidth(m), 0);
  } else if (def.msb !== undefined && def.lsb !== undefined && def.msb >= def.lsb) {
    elemW = def.msb - def.lsb + 1;
  }
  elemW = Math.max(1, elemW);
  if (def.arrayDims && def.arrayDims.length > 0) {
    let prod = 1;
    for (const d of def.arrayDims) prod *= d.size || 1;
    return prod * elemW;
  }
  return elemW;
}

/**
 * True bit width of a struct/union member, or undefined when it cannot be
 * determined from the definition. The recorded msb/lsb win when they carry a
 * real range; when they don't (msb===lsb — older interpreters dropped the
 * width of struct/union/enum-typed members entirely), a member with children
 * still knows its width: the width of its own layout.
 */
function memberWidth(m: SignalDef): number | undefined {
  if ((m.msb ?? 0) !== (m.lsb ?? 0)) {
    return Math.abs((m.msb ?? 0) - (m.lsb ?? 0)) + 1;
  }
  if (m.members && m.members.length > 0) return flattenedWidth(m);
  return undefined;
}

/** Build a display Signal from a struct member definition. */
function signalFromMember(m: SignalDef, parent: ExpSignal): ExpSignal {
  return {
    globalId: parent.globalId,
    localIndex: parent.localIndex,
    name: m.name,
    fullName: m.name,
    signalType: m.type,
    direction: m.direction,
    msb: m.msb ?? 0,
    lsb: m.lsb ?? 0,
    declaration: m.declaration,
    driverLocations: [],
    parentModuleId: parent.parentModuleId,
    typeName: m.typeName,
    isPacked: m.isPacked,
    arrayDims: m.arrayDims,
    members: m.members,
    enumLiterals: m.enumLiterals,
    isSigned: m.isSigned,
  };
}

/** Build a display Signal for one array element (carries remaining dims). */
function signalFromArrayElement(parent: ExpSignal, elemW: number): ExpSignal {
  const remaining = parent.arrayDims ? parent.arrayDims.slice(1) : [];
  return {
    globalId: parent.globalId,
    localIndex: parent.localIndex,
    name: parent.name,
    fullName: parent.fullName,
    signalType: parent.signalType,
    direction: parent.direction,
    // When there are no remaining dims and no members, the element is a plain
    // vector of width elemW; expose that as msb/lsb so it can expand to bits.
    msb: remaining.length === 0 && !(parent.members && parent.members.length) ? elemW - 1 : (parent.msb ?? 0),
    lsb: remaining.length === 0 && !(parent.members && parent.members.length) ? 0 : (parent.lsb ?? 0),
    declaration: parent.declaration,
    driverLocations: [],
    parentModuleId: parent.parentModuleId,
    typeName: parent.typeName,
    isPacked: parent.isPacked,
    arrayDims: remaining,
    members: parent.members,
    enumLiterals: parent.enumLiterals,
    isSigned: parent.isSigned,
    unpackedArray: parent.unpackedArray,
    isArrayElement: true,
  };
}

/** Build a display Signal for a single bit. */
function signalFromBit(parent: ExpSignal): ExpSignal {
  return {
    globalId: parent.globalId,
    localIndex: parent.localIndex,
    name: parent.name,
    fullName: parent.fullName,
    signalType: SignalType.BIT,
    direction: parent.direction,
    msb: 0,
    lsb: 0,
    declaration: parent.declaration,
    driverLocations: [],
    parentModuleId: parent.parentModuleId,
  };
}

/** Default display format for a signal/row. */
export function defaultFormatFor(s: ExpSignal): 'hex' | 'bin' | 'enum' {
  // An enum signal/member displays its literal name. This holds both for a
  // signal whose `signalType` is literally ENUM and for one that merely
  // references an enum typedef (its `type` is the underlying scalar, but
  // `enumLiterals` is populated from the type-def table).
  if (s.signalType === SignalType.ENUM || (s.enumLiterals && s.enumLiterals.length > 0)) return 'enum';
  if (s.msb === s.lsb && !(s.members && s.members.length) && !(s.arrayDims && s.arrayDims.length)) {
    return 'bin';
  }
  return 'hex';
}

/** Does this signal have expandable children? */
export function hasChildren(s: ExpSignal): boolean {
  if (s.signalType === SignalType.ENUM) return false;
  if (s.members && s.members.length > 0) return true;
  if (s.arrayDims && s.arrayDims.length > 0) return true;
  return s.msb !== s.lsb;
}

/**
 * Compute the immediate (one-level) children of a signal as bit-ranges of the
 * top signal. Recursion in the caller produces the full nested tree.
 */
export function buildChildren(
  parent: ExpSignal,
  topQueryBase: string,
  parentAbsMsb: number,
  parentAbsLsb: number,
): ExpandedRow[] {
  const rows: ExpandedRow[] = [];

  // Array -> first dimension only (one element per entry). Checked BEFORE
  // members so an array-of-struct expands per element first, then per field.
  if (parent.arrayDims && parent.arrayDims.length > 0) {
    const dim = parent.arrayDims[0];
    const size = dim.size || (dim.msb >= dim.lsb ? dim.msb - dim.lsb + 1 : 1);
    const totalW = parentAbsMsb - parentAbsLsb + 1;
    const elemW = Math.max(1, Math.floor(totalW / Math.max(1, size)));
    for (let i = 0; i < size; i++) {
      // Highest index occupies the most-significant slice (Verilog packing).
      const index = dim.msb >= dim.lsb ? dim.msb - i : dim.lsb + i;
      if (isUnpackedArray(parent)) {
        // Unpacked array: each element is its own server signal carrying the
        // element's full range; it is not a bit-slice of a parent vector.
        // The element becomes the extraction base for its own children.
        const child = signalFromArrayElement(parent, totalW);
        const queryName = elementQueryName(topQueryBase, index);
        const row = makeChildRow(child, queryName, parentAbsMsb, parentAbsLsb, `[${index}]`);
        row.queryBase = queryName;
        rows.push(row);
        continue;
      }
      const child = signalFromArrayElement(parent, elemW);
      const cMsb = parentAbsMsb - i * elemW;
      const cLsb = cMsb - elemW + 1;
      const queryName = `${topQueryBase}@[${cMsb}:${cLsb}]`;
      rows.push(makeChildRow(child, queryName, cMsb, cLsb, `[${index}]`));
    }
    return rows;
  }

  // Synthesise array when arrayDims is missing from KDB but total packed
  // width exceeds packed struct width (e.g. unpacked array of structs
  // where the KDB didn't capture the unpacked dimension).
  if ((!parent.arrayDims || parent.arrayDims.length === 0) &&
      parent.members && parent.members.length > 0 &&
      !parent.fullName?.includes('@[') &&
      !parent.isArrayElement) {
    // Synthesised array only at the top level (fullName does not contain @[...]).
    const totalW = (parentAbsMsb - parentAbsLsb) + 1;
    if (totalW < 64) { /* too small — must be a plain struct */ }
    else {
    // Compute struct width from member sizes.
    let packedW = 0;
    for (const m of parent.members) {
      packedW += memberWidth(m) ?? 1;
    }
    // When every member width is unknown (msb===lsb===0, dropped by UHDM) we
    // cannot trust `packedW` — it collapses to the member count, so any array
    // inference would be pure guesswork. Treat the signal as a plain struct and
    // fall through to the struct branch (which gives the last unknown member the
    // remaining bits). This is correct for single structs like `ras_predict`
    // (e.g. ras_t) and avoids falsely rendering them as arrays.
    const allUnknown = parent.members.every(m => memberWidth(m) === undefined);
    if (!allUnknown) {
      const elemCount = totalW > packedW && packedW > 0 ? Math.floor(totalW / packedW) : 0;
      if (elemCount > 1 && totalW % elemCount === 0) {
        packedW = totalW / elemCount;
        for (let i = 0; i < elemCount; i++) {
          const index = elemCount - 1 - i;
          const cMsb = parentAbsMsb - i * packedW;
          const cLsb = cMsb - packedW + 1;
          const child = signalFromArrayElement(parent, packedW);
          const queryName = `${topQueryBase}@[${cMsb}:${cLsb}]`;
          rows.push(makeChildRow(child, queryName, cMsb, cLsb, `[${index}]`));
        }
        return rows;
      }
    }
    }  // else: totalW >= 64
  }  // top-level array synthesis check

  // Union -> field members OVERLAP: every member is anchored at the
  // parent's most-significant bit with its own width. (Packing union
  // members sequentially like a struct walks off the bottom of the parent
  // and produces negative bit ranges, which used to trap the waveform
  // worker.)
  if (parent.members && parent.members.length > 0 &&
      parent.signalType === SignalType.UNION) {
    const total = parentAbsMsb - parentAbsLsb + 1;
    for (const m of parent.members) {
      const w = Math.max(1, Math.min(memberWidth(m) ?? total, total));
      const cMsb = parentAbsMsb;
      const cLsb = parentAbsMsb - w + 1;
      const child = signalFromMember(m, parent);
      if (child.msb === child.lsb && w > 1) { child.msb = w - 1; child.lsb = 0; }
      const queryName = `${topQueryBase}@[${cMsb}:${cLsb}]`;
      rows.push(makeChildRow(child, queryName, cMsb, cLsb, m.name));
    }
    return rows;
  }

  // Struct -> field members (declared order == MSB..LSB packing).
  if (parent.members && parent.members.length > 0) {
    let hi = parentAbsMsb;
    const total = parentAbsMsb - parentAbsLsb + 1;
    const members = parent.members;
    const n = members.length;
    // Pre-compute widths: members with known widths use those; unknown-
    // width members get 1 bit if they're not the last one, or the
    // remainder.  This models the common `{logic flag; logic [N-1:0] data}` pattern.
    const widths: number[] = new Array(n);
    let known = 0;
    for (let i = 0; i < n; i++) {
      const mw = memberWidth(members[i]);
      if (mw !== undefined) {
        widths[i] = mw;
        known += mw;
      }
    }
    const unknownIdx = members.map((_,i) => widths[i] === undefined ? i : -1).filter(i => i >= 0);
    const remaining = Math.max(0, total - known - (unknownIdx.length - 1));
    for (let idx = 0; idx < unknownIdx.length; idx++) {
      const i = unknownIdx[idx];
      widths[i] = (idx === unknownIdx.length - 1 && remaining > 1) ? remaining : 1;
    }
    for (let i = 0; i < n; i++) {
      const m = members[i];
      const w = Math.max(1, widths[i] || 1);
      const cMsb = hi;
      const cLsb = hi - w + 1;
      const child = signalFromMember(m, parent);
      if (child.msb === child.lsb && w > 1) { child.msb = w - 1; child.lsb = 0; }
      const queryName = `${topQueryBase}@[${cMsb}:${cLsb}]`;
      rows.push(makeChildRow(child, queryName, cMsb, cLsb, m.name));
      hi -= w;
    }
    return rows;
  }

  // Plain multi-bit vector -> individual bits (MSB-first display order).
  if (parent.msb !== parent.lsb) {
    const totalW = Math.abs(parent.msb - parent.lsb) + 1;
    for (let i = 0; i < totalW; i++) {
      const bitAbs = parentAbsMsb - i;
      const bitIndex = parent.msb - i;
      const child = signalFromBit(parent);
      const queryName = `${topQueryBase}@[${bitAbs}:${bitAbs}]`;
      rows.push(makeChildRow(child, queryName, bitAbs, bitAbs, `[${bitIndex}]`));
    }
  }

  return rows;
}

function makeChildRow(
  signal: ExpSignal,
  queryName: string,
  absMsb: number,
  absLsb: number,
  displayName: string,
): ExpandedRow {
  return {
    rowKey: rowKeyFor(queryName),
    displayName,
    queryName,
    signal,
    absMsb,
    absLsb,
    relativeLevel: 1,
    expandable: hasChildren(signal),
    defaultFormat: defaultFormatFor(signal),
    // Carry enum literals onto the row whenever they exist — not only when the
    // signal's own `signalType` is literally ENUM. A typedef'd enum (or a struct
    // member typed as an enum) has an underlying scalar `signalType` but its
    // `enumLiterals` is populated from the type-def table, so it must still be
    // displayed as a literal. Wiping it to `undefined` here (the old behaviour)
    // is why enriched enums showed raw numeric values.
    enumLiterals: (signal.enumLiterals && signal.enumLiterals.length > 0) ? signal.enumLiterals : undefined,
    isSigned: signal.isSigned,
  };
}

/**
 * Depth-first flatten of the currently-expanded DESCENDANT rows of one top
 * signal (the top row itself is rendered by the caller). `expandedSet` holds
 * both the top signal's `unique_id` and descendant `rowKey`s.
 */
export function getExpandedChildRows(
  topSignal: ExpSignal,
  expandedSet: Set<number>,
): ExpandedRow[] {
  const out: ExpandedRow[] = [];
  const topId = topSignal.unique_id;
  if (topId === undefined || !expandedSet.has(topId)) return out;
  // Use the TOP signal's FULL query name (including any bit-range suffix such as
  // `[64:0]`) as the bit-extraction parent. The WASM resolves a child
  // `parent@[msb:lsb]` by fetching `parent` from the server; for a struct/array
  // the server stores the whole signal under its packed name `name[64:0]`, NOT
  // the suffix-stripped `name`. Stripping the suffix made every member resolve
  // to `name@[...]` whose parent `name` 404s on the server, so members showed no
  // value and never followed the cursor. Keeping the full name (e.g.
  // `work@cva6.i_frontend.btb_q[64:0]`) makes the member query
  // `...btb_q[64:0]@[x:y]` extract from the already-loaded top signal.
  const base = topSignal.fullName || topSignal.name;
  // Seed the absolute bit range. For struct/array signals the packed width is
  // carried by `members`/`arrayDims`, NOT by msb/lsb (which are 0/0 for those
  // types). Using msb/lsb here would make every member resolve to a negative /
  // garbage bit range (e.g. parent@[0:-N]) and the WASM bit-extraction would
  // yield nothing — so expanded struct/array members show no waveform value and
  // no cursor-following value. Derive [width-1 .. 0] from the flattened width
  // when members/arrayDims are present.
  let absMsb = topSignal.msb;
  let absLsb = topSignal.lsb;
  // Unpacked array: the def's own msb/lsb describe ONE element (each element
  // is a separate server signal), so the seed range stays the element range —
  // do NOT widen it to the flattened total the way a packed array requires.
  if (!isUnpackedArray(topSignal) &&
      ((topSignal.members && topSignal.members.length > 0) ||
       (topSignal.arrayDims && topSignal.arrayDims.length > 0))) {
    const declaredW = Math.abs(topSignal.msb - topSignal.lsb) + 1;
    const packedW = flattenedWidth(topSignal);
    const width = Math.max(declaredW, packedW);
    if (width > 1) {
      absMsb = width - 1;
      absLsb = 0;
    }
  }
  const children = buildChildren(topSignal, base, absMsb, absLsb);
  for (const c of children) descend(c, expandedSet, base, 1, out);
  return out;
}

function descend(
  row: ExpandedRow,
  expandedSet: Set<number>,
  topQueryBase: string,
  level: number,
  out: ExpandedRow[],
): void {
  row.relativeLevel = level;
  out.push(row);
  if (row.expandable && expandedSet.has(row.rowKey)) {
    // An unpacked-array element is a real server signal: its children
    // extract from the element's own name, not from the top signal.
    const base = row.queryBase ?? topQueryBase;
    const children = buildChildren(row.signal, base, row.absMsb, row.absLsb);
    for (const c of children) descend(c, expandedSet, base, level + 1, out);
  }
}

/** Parse an integer literal string from the WASM (hex/bin/dec). */
export function parseNumericValue(s: string): number | null {
  if (!s) return null;
  const t = s.trim();
  try {
    if (t.startsWith('0x') || t.startsWith('0X')) return parseInt(t.slice(2), 16);
    if (t.startsWith('0b') || t.startsWith('0B')) return parseInt(t.slice(2), 2);
    if (t.startsWith('0o') || t.startsWith('0O')) return parseInt(t.slice(2), 8);
    if (/^-?\d+$/.test(t)) return parseInt(t, 10);
    // Fallback: try hex if it looks like a hex blob
    if (/^[0-9a-fA-F]+$/.test(t)) return parseInt(t, 16);
  } catch {
    return null;
  }
  return null;
}

/** Map a numeric value to its enum literal name, or null if no match. */
export function enumLiteralFor(value: number, literals?: EnumLiteral[]): string | null {
  if (!literals || literals.length === 0) return null;
  const lit = literals.find((l) => l.value === value || l.value === (value >>> 0));
  return lit ? lit.name : null;
}

/**
 * Format a raw WASM value string as an enum literal when possible, otherwise
 * fall back to the raw value.
 */
export function formatEnumValue(raw: string, literals?: EnumLiteral[]): string {
  const v = parseNumericValue(raw);
  if (v === null) return raw;
  const name = enumLiteralFor(v, literals);
  return name ?? raw;
}
