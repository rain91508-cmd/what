// Verilator --json-only AST -> WHAT KDB (CWDK + zstd protobuf).
//
// K1 (grill G-K1..G-K7): generated on every Verilator compile, failure
// non-fatal; sources embedded; elaborated-only definitions, parameterized
// clones separate; drivers in v1; header version string only
// ("verilator-json-1"), no proto change.
//
// Memory (G-K3): the tree.json is consumed by a streaming tokenizer that
// materializes only a pruned AST (whitelisted fields/containers; expression
// trees collapse to their VARREFs), strings are interned, protobuf is
// encoded into chunks fed to streaming zstd. Two passes over the pruned
// tree (definitions, then instance/driver expansion). A byte cap with
// honest refusal bounds the engine side, which still holds the full JSON
// in its VFS; drivers are dropped (stated in stats) above an edge cap.

export const KDB_JSON_CAP_BYTES = 64 * 1024 * 1024;
export const KDB_DRIVER_CAP = 400_000;
export const KDB_GENERATOR_VERSION = 'verilator-json-1';

export interface KdbStats {
  defs: number;
  instances: number;
  sigdefs: number;
  siginsts: number;
  drivers: number;
  driversDropped: boolean;
  files: number;
  jsonBytes: number;
  rawBytes: number;
  kdbBytes: number;
  /** Pruned-AST node count retained by the streaming parser. */
  retainedNodes: number;
  convertMs: number;
}

export interface KdbSourceFile {
  /** Path as it should appear in the KDB file table. */
  path: string;
  content: Uint8Array;
}

type Node = { [key: string]: unknown };

// ---------------------------------------------------------------------------
// Streaming pruned JSON parser
// ---------------------------------------------------------------------------

const SCALAR_KEYS = new Set([
  'type', 'addr', 'name', 'origName', 'loc', 'direction', 'varType',
  'dtypeName', 'dtypep', 'modName', 'modp', 'modVarp', 'access', 'dotted',
  'edgeType', 'keyword', 'range', 'signed', 'packed', 'typedefName',
  'refDTypep', 'lsb', 'isFuncLocal', 'isFuncReturn', 'varp',
]);
const ARRAY_KEYS = new Set([
  'modulesp', 'miscsp', 'typesp', 'stmtsp', 'genblocksp', 'pinsp', 'exprp',
  'lhsp', 'rhsp', 'fromp', 'membersp', 'itemsp', 'valuep', 'rangep',
  'leftp', 'rightp', 'sentreep', 'sensesp', 'sensp', 'thensp', 'elsesp',
  'declsp', 'condp', 'thenp', 'elsep', 'argsp', 'bitp', 'srcp', 'countp',
  'exprsp', 'fmtp', 'condsp', 'lsbp',
]);
// Node types kept even when they retain no whitelisted children.
const KEEP_TYPES = new Set([
  'NETLIST', 'MODULE', 'PACKAGE', 'VAR', 'CELL', 'PIN', 'ASSIGN',
  'ASSIGNDLY', 'ASSIGNW', 'SENTREE', 'SENITEM', 'VARREF', 'VARXREF',
  'BASICDTYPE', 'PACKARRAYDTYPE', 'UNPACKARRAYDTYPE', 'STRUCTDTYPE',
  'UNIONDTYPE', 'ENUMDTYPE', 'REFDTYPE', 'MEMBERDTYPE', 'ENUMITEM',
  'CONST', 'RANGE', 'FUNC', 'TASK', 'GENBLOCK',
]);

class PrunedJsonParser {
  private pos = 0;
  retainedNodes = 0;
  private readonly interned = new Map<string, string>();

  constructor(private readonly bytes: Uint8Array) {}

  private intern(s: string): string {
    let hit = this.interned.get(s);
    if (hit === undefined) {
      hit = s;
      this.interned.set(s, s);
    }
    return hit;
  }

  private ws(): void {
    const b = this.bytes;
    while (this.pos < b.length) {
      const c = b[this.pos];
      if (c === 0x20 || c === 0x0a || c === 0x0d || c === 0x09) this.pos++;
      else break;
    }
  }

  private expect(c: number): void {
    this.ws();
    if (this.bytes[this.pos] !== c) {
      throw new Error(`KDB JSON parse: expected ${String.fromCharCode(c)} at ${this.pos}`);
    }
    this.pos++;
  }

  /** Parse a JSON string, returning it (escapes decoded). */
  private string(): string {
    this.expect(0x22); // "
    const b = this.bytes;
    const start = this.pos;
    let i = this.pos;
    let escaped = false;
    while (i < b.length) {
      const c = b[i];
      if (c === 0x5c) { escaped = true; i += 2; continue; }
      if (c === 0x22) break;
      i++;
    }
    if (i >= b.length) throw new Error('KDB JSON parse: unterminated string');
    const raw = new TextDecoder().decode(b.subarray(start, i));
    this.pos = i + 1;
    if (!escaped) return raw;
    return raw.replace(/\\(u[0-9a-fA-F]{4}|.)/g, (_m, e: string) => {
      switch (e[0]) {
        case 'n': return '\n';
        case 't': return '\t';
        case 'r': return '\r';
        case 'b': return '\b';
        case 'f': return '\f';
        case 'u': return String.fromCharCode(parseInt(e.slice(1), 16));
        default: return e;
      }
    });
  }

  private scalar(): unknown {
    this.ws();
    const c = this.bytes[this.pos];
    if (c === 0x22) return this.string();
    // number / true / false / null: scan to delimiter
    const start = this.pos;
    while (this.pos < this.bytes.length) {
      const ch = this.bytes[this.pos];
      if (ch === 0x2c || ch === 0x7d || ch === 0x5d || ch === 0x20 ||
          ch === 0x0a || ch === 0x0d || ch === 0x09) break;
      this.pos++;
    }
    const text = new TextDecoder().decode(this.bytes.subarray(start, this.pos));
    if (text === 'true') return true;
    if (text === 'false') return false;
    if (text === 'null') return null;
    const n = Number(text);
    if (Number.isNaN(n)) throw new Error(`KDB JSON parse: bad scalar ${text} at ${start}`);
    return n;
  }

  private skipValue(): void {
    this.ws();
    const c = this.bytes[this.pos];
    if (c === 0x7b) { // {
      this.pos++;
      this.ws();
      if (this.bytes[this.pos] === 0x7d) { this.pos++; return; }
      for (;;) {
        this.string();
        this.expect(0x3a);
        this.skipValue();
        this.ws();
        if (this.bytes[this.pos] === 0x2c) { this.pos++; continue; }
        this.expect(0x7d);
        return;
      }
    }
    if (c === 0x5b) { // [
      this.pos++;
      this.ws();
      if (this.bytes[this.pos] === 0x5d) { this.pos++; return; }
      for (;;) {
        this.skipValue();
        this.ws();
        if (this.bytes[this.pos] === 0x2c) { this.pos++; continue; }
        this.expect(0x5d);
        return;
      }
    }
    this.scalar();
  }

  /** Parse a value keeping only whitelisted structure; null = pruned away. */
  private value(): unknown {
    this.ws();
    const c = this.bytes[this.pos];
    if (c === 0x7b) return this.object();
    if (c === 0x5b) {
      this.pos++;
      const out: unknown[] = [];
      this.ws();
      if (this.bytes[this.pos] === 0x5d) { this.pos++; return out; }
      for (;;) {
        const v = this.value();
        if (v !== null && v !== undefined) out.push(v);
        this.ws();
        if (this.bytes[this.pos] === 0x2c) { this.pos++; continue; }
        this.expect(0x5d);
        return out;
      }
    }
    return this.scalar();
  }

  private object(): Node | null {
    this.expect(0x7b);
    const out: Node = {};
    let hasChild = false;
    this.ws();
    if (this.bytes[this.pos] === 0x7d) { this.pos++; return null; }
    for (;;) {
      const key = this.string();
      this.expect(0x3a);
      if (SCALAR_KEYS.has(key)) {
        const v = this.scalar();
        out[key] = typeof v === 'string' ? this.intern(v) : v;
      } else if (ARRAY_KEYS.has(key)) {
        const v = this.value();
        if (Array.isArray(v) && v.length) {
          out[key] = v;
          hasChild = true;
        }
      } else {
        this.skipValue();
      }
      this.ws();
      if (this.bytes[this.pos] === 0x2c) { this.pos++; continue; }
      this.expect(0x7d);
      break;
    }
    const type = out.type as string | undefined;
    if (!hasChild && !(type && KEEP_TYPES.has(type))) return null;
    this.retainedNodes++;
    return out;
  }

  parse(): Node {
    const root = this.value();
    if (!root || typeof root !== 'object') throw new Error('KDB JSON parse: empty tree');
    return root as Node;
  }
}

// ---------------------------------------------------------------------------
// Protobuf wire encoding (chunked)
// ---------------------------------------------------------------------------

class ProtoWriter {
  chunks: Uint8Array[] = [];
  private buf: number[] = [];
  length = 0;

  private flush(): void {
    if (this.buf.length) {
      const chunk = new Uint8Array(this.buf);
      this.chunks.push(chunk);
      this.length += chunk.byteLength;
      this.buf = [];
    }
  }

  bytes(data: Uint8Array): void {
    this.flush();
    this.chunks.push(data);
    this.length += data.byteLength;
  }

  varint(n: number): void {
    let v = n >>> 0;
    // values here fit u32 except driver ids (also u32 in practice)
    while (v >= 0x80) {
      this.buf.push((v & 0x7f) | 0x80);
      v >>>= 7;
    }
    this.buf.push(v);
    if (this.buf.length > 65536) this.flush();
  }

  tag(field: number, wire: number): void {
    this.varint((field << 3) | wire);
  }

  u32(field: number, v: number): void {
    if (!v) return;
    this.tag(field, 0);
    this.varint(v);
  }

  bool(field: number, v: boolean): void {
    if (!v) return;
    this.tag(field, 0);
    this.varint(1);
  }

  str(field: number, v: string | undefined): void {
    if (!v) return;
    const data = new TextEncoder().encode(v);
    this.tag(field, 2);
    this.varint(data.byteLength);
    this.bytes(data);
  }

  rawBytes(field: number, data: Uint8Array): void {
    if (!data.byteLength) return;
    this.tag(field, 2);
    this.varint(data.byteLength);
    this.bytes(data);
  }

  /** Encode a sub-message built by `build` into a scratch writer. */
  msg(field: number, build: (w: ProtoWriter) => void): void {
    const sub = new ProtoWriter();
    build(sub);
    const body = sub.finish();
    this.tag(field, 2);
    this.varint(body.byteLength);
    this.bytes(body);
  }

  finish(): Uint8Array {
    this.flush();
    if (this.chunks.length === 1) return this.chunks[0];
    const out = new Uint8Array(this.length);
    let offset = 0;
    for (const chunk of this.chunks) {
      out.set(chunk, offset);
      offset += chunk.byteLength;
    }
    this.chunks = [out];
    return out;
  }
}

// ---------------------------------------------------------------------------
// Conversion (port of spike convert.py, counts verified against it)
// ---------------------------------------------------------------------------

interface DtypeInfo {
  type: number;
  msb: number;
  lsb: number;
  typeName?: string;
  isPacked?: boolean;
  dims?: Array<[number, number, number]>;
  members?: Array<[string, DtypeInfo, number]>;
  enumLits?: Array<[string, number]>;
  signed?: boolean;
}

const str = (n: Node, k: string): string | undefined =>
  typeof n[k] === 'string' ? (n[k] as string) : undefined;
const arr = (n: Node, k: string): Node[] =>
  Array.isArray(n[k]) ? (n[k] as Node[]) : [];

function constVal(node: Node | undefined): number {
  const m = /^(?:\d+)?'[sS]?([bodh])([0-9a-fA-F_]+)/.exec(str(node ?? {}, 'name') ?? '');
  if (!m) return 0;
  return parseInt(m[2].replace(/_/g, ''), { b: 2, o: 8, d: 10, h: 16 }[m[1]] as number);
}

export async function convertVerilatorJsonToKdb(
  treeBytes: Uint8Array,
  metaBytes: Uint8Array,
  topName: string,
  sources: KdbSourceFile[],
  compress: (chunks: Uint8Array[], rawLength: number) => Promise<Uint8Array>,
  /** Map a meta filename to the path stored in the KDB file table. */
  pathMap: (path: string) => string = (p) => p,
): Promise<{ kdb: Uint8Array; stats: KdbStats }> {
  const start = performance.now();
  if (treeBytes.byteLength > KDB_JSON_CAP_BYTES) {
    throw new Error(
      `KDB generation skipped: elaborated AST JSON is ` +
        `${Math.round(treeBytes.byteLength / 1048576)} MiB, over the ` +
        `${KDB_JSON_CAP_BYTES / 1048576} MiB cap (design too large for in-browser KDB)`,
    );
  }
  const parser = new PrunedJsonParser(treeBytes);
  const tree = parser.parse();
  const meta = JSON.parse(new TextDecoder().decode(metaBytes)) as {
    files?: Record<string, { filename?: string }>;
  };

  // Index by addr.
  const byAddr = new Map<string, Node>();
  const indexWalk = (n: unknown): void => {
    if (Array.isArray(n)) { for (const v of n) indexWalk(v); return; }
    if (n && typeof n === 'object') {
      const node = n as Node;
      const addr = str(node, 'addr');
      if (addr) byAddr.set(addr, node);
      for (const v of Object.values(node)) indexWalk(v);
    }
  };
  indexWalk(tree);

  // Files: meta letter -> file_id; embed source by path/basename match.
  const byPath = new Map<string, Uint8Array>();
  const byBase = new Map<string, Uint8Array>();
  for (const s of sources) {
    byPath.set(s.path, s.content);
    const base = s.path.split('/').pop() ?? s.path;
    if (!byBase.has(base)) byBase.set(base, s.content);
  }
  const fileId = new Map<string, number>();
  interface FileEntry { path: string; content: Uint8Array }
  const files: FileEntry[] = [];
  for (const [letter, info] of Object.entries(meta.files ?? {})) {
    const name = info.filename ?? '';
    if (!name || name.startsWith('<')) continue;
    fileId.set(letter, files.length + 1);
    const content =
      byPath.get(name) ?? byBase.get(name.split('/').pop() ?? name) ?? new Uint8Array(0);
    files.push({ path: pathMap(name), content });
  }

  const loc = (node: Node): [number, number, number] => {
    const m = /^([a-z]+),(\d+):(\d+),(\d+):(\d+)/.exec(str(node, 'loc') ?? '');
    if (!m) return [0, 0, 0];
    return [fileId.get(m[1]) ?? 0, Number(m[2]), Number(m[4])];
  };

  const dtypeInfo = (dt: Node | undefined, depth = 0): DtypeInfo => {
    if (!dt || depth > 12) return { type: 3, msb: 0, lsb: 0 };
    const t = str(dt, 'type');
    if (t === 'REFDTYPE') {
      const inner = dtypeInfo(byAddr.get(str(dt, 'refDTypep') ?? ''), depth + 1);
      inner.typeName ??= str(dt, 'name');
      return inner;
    }
    if (t === 'BASICDTYPE') {
      const kw = str(dt, 'keyword') ?? '';
      const type = ({ logic: 3, bit: 4, integer: 5, int: 5, real: 6, wire: 1, reg: 2 } as
        Record<string, number>)[kw] ?? 3;
      let msb = 0;
      let lsb = 0;
      const range = str(dt, 'range');
      if (range) {
        const [a, b] = range.split(':');
        msb = Number(a); lsb = Number(b);
      } else if (kw === 'int' || kw === 'integer') msb = 31;
      else if (kw === 'byte') msb = 7;
      else if (kw === 'shortint') msb = 15;
      else if (kw === 'longint') msb = 63;
      return { type, msb, lsb, signed: Boolean(dt.signed) };
    }
    if (t === 'PACKARRAYDTYPE' || t === 'UNPACKARRAYDTYPE') {
      const inner = dtypeInfo(byAddr.get(str(dt, 'refDTypep') ?? ''), depth + 1);
      const rng = arr(dt, 'rangep')[0] ?? {};
      const left = constVal(arr(rng, 'leftp')[0]);
      const right = constVal(arr(rng, 'rightp')[0]);
      if (t === 'UNPACKARRAYDTYPE') {
        (inner.dims ??= []).unshift([Math.abs(left - right) + 1, left, right]);
      } else if (inner.msb === 0 && inner.lsb === 0) {
        inner.msb = Math.max(left, right);
        inner.lsb = Math.min(left, right);
      } else {
        const w = inner.msb - inner.lsb + 1;
        inner.msb = w * (Math.abs(left - right) + 1) - 1;
        inner.lsb = 0;
      }
      return inner;
    }
    if (t === 'STRUCTDTYPE' || t === 'UNIONDTYPE') {
      const members: Array<[string, DtypeInfo, number]> = arr(dt, 'membersp').map((mem) => [
        str(mem, 'name') ?? '',
        dtypeInfo(byAddr.get(str(mem, 'refDTypep') ?? ''), depth + 1),
        Number(mem.lsb ?? 0),
      ]);
      const total = Math.max(
        1,
        ...members.map(([, mi, mlsb]) => mlsb + (mi.msb - mi.lsb + 1)),
      );
      return {
        type: dt.packed ? 11 : t === 'STRUCTDTYPE' ? 9 : 10,
        msb: total - 1,
        lsb: 0,
        typeName: str(dt, 'typedefName') ?? str(dt, 'name'),
        isPacked: Boolean(dt.packed),
        members,
      };
    }
    if (t === 'ENUMDTYPE') {
      const inner = dtypeInfo(byAddr.get(str(dt, 'refDTypep') ?? ''), depth + 1);
      return {
        type: 12,
        msb: inner.msb,
        lsb: inner.lsb,
        typeName: str(dt, 'typedefName') ?? str(dt, 'name'),
        enumLits: arr(dt, 'itemsp').map((it) => [
          str(it, 'name') ?? '',
          constVal(arr(it, 'valuep')[0]),
        ]),
      };
    }
    return { type: 3, msb: 0, lsb: 0 };
  };

  const writeSignalDef = (w: ProtoWriter, name: string, di: DtypeInfo,
    extra: (w: ProtoWriter) => void): void => {
    w.str(2, name);
    extra(w);
    if (di.typeName) w.str(6, di.typeName);
    w.bool(7, Boolean(di.isPacked));
    for (const [size, msb, lsb] of di.dims ?? []) {
      w.msg(8, (d) => { d.u32(1, size); d.u32(2, msb); d.u32(3, lsb); });
    }
    for (const [mname, mi, ] of di.members ?? []) {
      w.msg(9, (m) => writeSignalDef(m, `${name}.${mname}`, mi, (x) => x.u32(3, mi.type)));
    }
    w.u32(10, di.msb);
    w.u32(11, di.lsb);
    for (const [lname, lval] of di.enumLits ?? []) {
      w.msg(12, (e) => { e.str(1, lname); e.u32(2, lval); });
    }
    w.bool(13, Boolean(di.signed));
  };

  // Definitions.
  const modNodes = arr(tree, 'modulesp').filter((m) => str(m, 'type') === 'MODULE');
  const moduleVars = (m: Node): Node[] => {
    const out: Node[] = [];
    const walk = (n: unknown, inFunc: boolean): void => {
      if (Array.isArray(n)) { for (const v of n) walk(v, inFunc); return; }
      if (!n || typeof n !== 'object') return;
      const node = n as Node;
      const t = str(node, 'type');
      if (t === 'VAR' && !inFunc && str(node, 'varType') !== 'BLOCKTEMP' && !node.isFuncLocal) {
        out.push(node);
      }
      const childInFunc = inFunc || t === 'FUNC' || t === 'TASK';
      for (const [k, v] of Object.entries(node)) {
        if (k === 'stmtsp' || k === 'genblocksp' || Array.isArray(v)) walk(v, childInFunc);
      }
    };
    walk(arr(m, 'stmtsp'), false);
    const seen = new Set<string>();
    return out.filter((v) => {
      const addr = str(v, 'addr') ?? '';
      if (seen.has(addr)) return false;
      seen.add(addr);
      return true;
    });
  };
  const moduleCells = (m: Node): Node[] => {
    const out: Node[] = [];
    const walk = (n: unknown): void => {
      if (Array.isArray(n)) { for (const v of n) walk(v); return; }
      if (!n || typeof n !== 'object') return;
      const node = n as Node;
      if (str(node, 'type') === 'CELL') out.push(node);
      for (const v of Object.values(node)) walk(v);
    };
    walk(arr(m, 'stmtsp'));
    return out;
  };

  const modules: Uint8Array[] = [];
  const defId = new Map<string, number>();
  const defVars = new Map<string, Node[]>();
  const defSigInfo = new Map<string, Array<[number, number]>>();
  let sigdefCount = 0;
  for (const m of modNodes) {
    const addr = str(m, 'addr') ?? '';
    defId.set(addr, modules.length + 1);
    const vars = moduleVars(m);
    defVars.set(addr, vars);
    sigdefCount += vars.length;
    const sigInfo: Array<[number, number]> = [];
    defSigInfo.set(addr, sigInfo);
    const w = new ProtoWriter();
    const name = str(m, 'origName') ?? (str(m, 'name') ?? '').replace(/__pi[0-9a-f]+$/, '');
    w.str(1, name);
    const [fid, startLine, endLine] = loc(m);
    if (fid) {
      w.msg(3, (d) => { d.u32(1, fid); d.u32(2, startLine); d.u32(3, endLine); });
    }
    for (const v of vars) {
      const di = dtypeInfo(byAddr.get(str(v, 'dtypep') ?? ''));
      sigInfo.push([di.msb, di.lsb]);
      const vt = str(v, 'varType');
      let type = di.type;
      if (vt === 'GPARAM') type = 7;
      else if (vt === 'LPARAM') type = 8;
      else if (vt === 'WIRE' && type === 3) type = 1;
      const direction = ({ INPUT: 1, OUTPUT: 2, INOUT: 3 } as Record<string, number>)[
        str(v, 'direction') ?? ''
      ] ?? 0;
      const [vfid, vline] = loc(v);
      const dtypeName = str(v, 'dtypeName');
      if (!di.typeName && dtypeName &&
          !['logic', 'bit', 'int', 'integer'].includes(dtypeName)) {
        di.typeName = dtypeName;
      }
      w.msg(4, (s) =>
        writeSignalDef(s, str(v, 'origName') ?? str(v, 'name') ?? '', di, (x) => {
          x.u32(3, type);
          if (vfid) x.msg(4, (d) => { d.u32(1, vfid); d.u32(2, vline); });
          x.u32(5, direction);
        }),
      );
    }
    modules.push(w.finish());
  }

  // Driver templates per definition.
  type DriverTemplate = [Node, Node, number, number, boolean];
  const collectDrivers = (m: Node): DriverTemplate[] => {
    const edges: DriverTemplate[] = [];
    const lhsVars = (n: unknown): Node[] => {
      const out: Node[] = [];
      if (n && typeof n === 'object' && !Array.isArray(n)) {
        const node = n as Node;
        const t = str(node, 'type');
        if (t === 'VARREF' || t === 'VARXREF') out.push(node);
        for (const k of ['fromp', 'lhsp']) {
          for (const v of arr(node, k)) out.push(...lhsVars(v));
        }
      }
      return out;
    };
    const rhsVars = (n: unknown): Node[] => {
      const out: Node[] = [];
      if (Array.isArray(n)) { for (const v of n) out.push(...rhsVars(v)); return out; }
      if (n && typeof n === 'object') {
        const node = n as Node;
        const t = str(node, 'type');
        if ((t === 'VARREF' || t === 'VARXREF') && str(node, 'access') === 'RD') out.push(node);
        for (const v of Object.values(node)) out.push(...rhsVars(v));
      }
      return out;
    };
    const walk = (n: unknown, edge: boolean): boolean => {
      if (Array.isArray(n)) {
        for (const v of n) edge = walk(v, edge) || edge;
        return edge;
      }
      if (!n || typeof n !== 'object') return edge;
      const node = n as Node;
      const t = str(node, 'type');
      if (t === 'SENTREE') {
        let e = edge;
        const sw = (x: unknown): void => {
          if (Array.isArray(x)) { for (const v of x) sw(v); return; }
          if (x && typeof x === 'object') {
            const xn = x as Node;
            if (str(xn, 'type') === 'SENITEM' &&
                !['ANYEDGE', 'COMBO', undefined].includes(str(xn, 'edgeType'))) e = true;
            for (const v of Object.values(xn)) sw(v);
          }
        };
        sw(node);
        return e;
      }
      if (t === 'ASSIGN' || t === 'ASSIGNDLY' || t === 'ASSIGNW') {
        const kind = { ASSIGN: 1, ASSIGNDLY: 2, ASSIGNW: 3 }[t];
        const [, line] = loc(node);
        for (const lv of lhsVars(arr(node, 'lhsp')[0] ?? {})) {
          for (const rv of rhsVars(arr(node, 'rhsp'))) {
            edges.push([lv, rv, line, kind, edge && kind === 2]);
          }
        }
        return edge;
      }
      for (const v of Object.values(node)) edge = walk(v, edge) || edge;
      return edge;
    };
    walk(arr(m, 'stmtsp'), false);
    return edges;
  };
  const defDrivers = new Map<string, DriverTemplate[]>();
  for (const m of modNodes) defDrivers.set(str(m, 'addr') ?? '', collectDrivers(m));

  // Instance expansion.
  const top = modNodes.find(
    (m) => (str(m, 'origName') ?? str(m, 'name')) === topName || str(m, 'name') === topName,
  );
  if (!top) throw new Error(`KDB generation: top module ${topName} not in elaborated AST`);
  interface SigInst { msb: number; lsb: number; parent: number; driverStart: number; driverCount: number }
  const sigInsts: SigInst[] = [];
  type Edge = [number, number, number, number, boolean];
  const driverEdges: Edge[] = [];
  let driversDropped = false;
  const pushEdge = (e: Edge): void => {
    if (driversDropped) return;
    if (driverEdges.length >= KDB_DRIVER_CAP) {
      driversDropped = true;
      driverEdges.length = 0;
      return;
    }
    driverEdges.push(e);
  };

  const expand = (
    modAddr: string,
    instName: string,
    parentId: number,
  ): [number, Map<string, number>] => {
    const m = byAddr.get(modAddr) as Node;
    const mid = modules.length + 1;
    modules.push(new Uint8Array(0));
    const startId = sigInsts.length;
    const varGlobal = new Map<string, number>();
    const vars = defVars.get(modAddr) ?? [];
    const sigInfo = defSigInfo.get(modAddr) ?? [];
    vars.forEach((v, i) => {
      varGlobal.set(str(v, 'addr') ?? '', sigInsts.length);
      sigInsts.push({
        msb: sigInfo[i][0], lsb: sigInfo[i][1], parent: mid, driverStart: 0, driverCount: 0,
      });
    });
    const childIds: number[] = [];
    const childMap = new Map<string, [number, Map<string, number>, Node]>();
    for (const cell of moduleCells(m)) {
      const modp = str(cell, 'modp') ?? '';
      if (!defId.has(modp)) continue;
      const [cid, cvg] = expand(modp, str(cell, 'origName') ?? str(cell, 'name') ?? '', mid);
      childIds.push(cid);
      childMap.set(str(cell, 'name') ?? '', [cid, cvg, cell]);
    }
    const w = new ProtoWriter();
    w.str(1, instName);
    w.u32(2, parentId);
    const [fid, startLine, endLine] = loc(m);
    if (fid) w.msg(3, (d) => { d.u32(1, fid); d.u32(2, startLine); d.u32(3, endLine); });
    w.bool(6, true);
    for (const cid of childIds) { w.tag(7, 0); w.varint(cid); }
    w.u32(8, defId.get(modAddr) ?? 0);
    w.u32(9, startId);
    modules[mid - 1] = w.finish();

    for (const [lv, rv, line, kind, edge] of defDrivers.get(modAddr) ?? []) {
      const dst = varGlobal.get(str(lv, 'varp') ?? '');
      if (dst === undefined) continue;
      let src: number | undefined;
      if (str(rv, 'type') === 'VARXREF' && str(rv, 'dotted')) {
        const cm = childMap.get((str(rv, 'dotted') ?? '').split('.')[0]);
        if (!cm) continue;
        src = cm[1].get(str(rv, 'varp') ?? '');
      } else {
        src = varGlobal.get(str(rv, 'varp') ?? '');
      }
      if (src !== undefined && src !== dst) pushEdge([dst, src, line, kind, edge]);
    }
    for (const cell of moduleCells(m)) {
      const cm = childMap.get(str(cell, 'name') ?? '');
      if (!cm) continue;
      const cvg = cm[1];
      for (const pin of arr(cell, 'pinsp')) {
        const childGid = cvg.get(str(pin, 'modVarp') ?? '');
        if (childGid === undefined) continue;
        const [, line] = loc(pin);
        const pvars: Node[] = [];
        const pw = (n: unknown): void => {
          if (Array.isArray(n)) { for (const v of n) pw(v); return; }
          if (n && typeof n === 'object') {
            const node = n as Node;
            if (str(node, 'type') === 'VARREF') pvars.push(node);
            for (const v of Object.values(node)) pw(v);
          }
        };
        pw(arr(pin, 'exprp'));
        const childVar = byAddr.get(str(pin, 'modVarp') ?? '') ?? {};
        for (const pv of pvars) {
          const pgid = varGlobal.get(str(pv, 'varp') ?? '');
          if (pgid === undefined) continue;
          if (str(childVar, 'direction') === 'OUTPUT') pushEdge([pgid, childGid, line, 4, false]);
          else pushEdge([childGid, pgid, line, 4, false]);
        }
      }
    }
    return [mid, varGlobal];
  };
  const [topId] = expand(str(top, 'addr') ?? '', topName, 0);

  // Driver slices in signal order.
  const byDst = new Map<number, Edge[]>();
  if (!driversDropped) {
    for (const e of driverEdges) {
      const list = byDst.get(e[0]);
      if (list) list.push(e);
      else byDst.set(e[0], [e]);
    }
  }
  const allDrivers: Edge[] = [];
  sigInsts.forEach((inst, gid) => {
    const edges = byDst.get(gid) ?? [];
    inst.driverStart = allDrivers.length;
    inst.driverCount = edges.length;
    allDrivers.push(...edges);
  });

  // Assemble KnowledgeBase into chunks, then stream-compress.
  const kb = new ProtoWriter();
  kb.msg(1, (h) => { h.str(1, KDB_GENERATOR_VERSION); h.str(2, topName); });
  for (const f of files) {
    kb.msg(2, (fi) => {
      fi.str(1, f.path);
      const content = f.content;
      let lines = 0;
      const offsets: number[] = [0];
      for (let i = 0; i < content.length; i++) {
        if (content[i] === 0x0a) {
          lines++;
          if (lines % 256 === 0) offsets.push(i + 1);
        }
      }
      if (content.length && content[content.length - 1] !== 0x0a) lines++;
      fi.u32(2, lines);
      for (const o of offsets) { fi.tag(3, 0); fi.varint(o); }
    });
  }
  for (const f of files) {
    kb.msg(3, (fc) => fc.rawBytes(1, f.content));
  }
  for (const m of modules) {
    kb.tag(4, 2);
    kb.varint(m.byteLength);
    kb.bytes(m);
  }
  kb.msg(5, (h) => { h.u32(1, topId); h.tag(2, 0); h.varint(topId); });
  for (const inst of sigInsts) {
    kb.msg(6, (s) => {
      s.u32(3, inst.msb);
      s.u32(4, inst.lsb);
      s.u32(5, inst.parent);
      s.u32(6, inst.driverStart);
      s.u32(7, inst.driverCount);
    });
  }
  for (const [, src, line, kind, edge] of allDrivers) {
    kb.msg(7, (d) => {
      d.u32(1, src);
      d.u32(2, line);
      d.u32(3, kind);
      d.bool(4, edge);
    });
  }
  kb.finish();
  const rawLength = kb.length;
  const compressed = await compress(kb.chunks, rawLength);
  const kdb = new Uint8Array(8 + compressed.byteLength);
  kdb.set([0x43, 0x57, 0x44, 0x4b], 0); // CWDK
  new DataView(kdb.buffer).setUint32(4, rawLength, true);
  kdb.set(compressed, 8);

  return {
    kdb,
    stats: {
      defs: modNodes.length,
      instances: modules.length - modNodes.length,
      sigdefs: sigdefCount,
      siginsts: sigInsts.length,
      drivers: allDrivers.length,
      driversDropped,
      files: files.length,
      jsonBytes: treeBytes.byteLength,
      rawBytes: rawLength,
      kdbBytes: kdb.byteLength,
      retainedNodes: parser.retainedNodes,
      convertMs: performance.now() - start,
    },
  };
}
