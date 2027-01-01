#!/usr/bin/env python3
"""Apply the WHAT browser patches to vendored frontend host JS.

Usage: patch-host.py <host-dir> <ratchet-commit>

The upstream JS host (ratchet frontend/host/{ratchet-host,elab,
fst,kdb}.mjs) targets Node: fst.mjs writes the FST through node:fs,
compresses the time table with node:zlib, and builds bytes with
Buffer. The browser has none of those, so the vendored copies in
web-client/public/ratchet/host/ differ by exactly:

  - a provenance/license header on each file (below);
  - fst.mjs: no node: imports; FstWriter accumulates the file in
    memory (growable Uint8Array, positional writeAt for the header
    fixups) and finish() returns the bytes; the zlib time-table
    compression is dropped (the writer already falls back to the
    raw table when compression does not shrink it, and fst-writer
    readers accept the raw form; the FST is valid but larger than
    the Node host's); Buffer replaced by Uint8Array/TextEncoder;
  - kdb.mjs: header only (already browser-safe: no node: imports,
    Buffer, or unguarded process; emitKdb returns the KDB bytes);
  - ratchet-host.mjs: finishTrace() returns the FST bytes from
    writer.finish() (startTrace's path argument is now just a
    label; nothing is written to a filesystem).

Every replacement is exact-match and this script fails if upstream
text drifts, so a re-vendor cannot silently ship an unpatched or
half-patched host.
"""
import sys
from pathlib import Path

HEADER = """// Vendored from the ratchet repository, frontend/host/{name},
// commit {commit} (pin: ../PIN.json), license MIT OR Apache-2.0
// (full texts in ../THIRD-PARTY-NOTICES.txt). WHAT browser
// patches, applied by tools/ratchet-frontend/patch-host.py (see
// that script for the exact list): in-memory FST bytes instead
// of node:fs/zlib/Buffer. Do not edit by hand; re-vendor with
// tools/ratchet-frontend/build.sh.
"""


def patch(path, commit, replacements):
    text = path.read_text()
    for old, new in replacements:
        if text.count(old) != 1:
            sys.exit(f"ERROR: {path.name}: expected exactly one "
                     f"occurrence of {old[:60]!r}, found "
                     f"{text.count(old)}; upstream drifted, update "
                     f"patch-host.py")
        text = text.replace(old, new)
    header = HEADER.format(name=path.name, commit=commit)
    path.write_text(header + text)


def main():
    host_dir = Path(sys.argv[1])
    commit = sys.argv[2]

    patch(host_dir / "elab.mjs", commit, [])
    patch(host_dir / "kdb.mjs", commit, [])

    patch(host_dir / "ratchet-host.mjs", commit, [
        ("""  finishTrace(sim) {
    if (!sim.trace) return;
    const trace = sim.trace;
    sim.trace = null;
    this.uninstallTraceHooks(sim, trace.layout);
    trace.writer.finish();
    if (trace.error) throw new Error(trace.error);
  }""",
         """  finishTrace(sim) {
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
  }"""),
    ])

    patch(host_dir / "fst.mjs", commit, [
        ("""import fs from 'node:fs';
import zlib from 'node:zlib';
""",
         """// WHAT browser patch: no node:fs/zlib/Buffer here (see the
// vendored-file header). FstWriter is in-memory and finish()
// returns the FST bytes; the time table is stored raw (the
// writer's own not-smaller fallback form, which fst-writer
// readers accept).
"""),
        ("    this.fd = fs.openSync(path, 'w');\n",
         "    this.data = new Uint8Array(1 << 16);\n"),
        ("""  write(buf) {
    fs.writeSync(this.fd, buf, 0, buf.length, this.pos);
    this.pos += buf.length;
  }
  writeAt(buf, pos) {
    fs.writeSync(this.fd, buf, 0, buf.length, pos);
  }""",
         """  write(buf) {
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
  }"""),
        ("    const compressed = zlib.deflateSync(tt, { level: 3 });",
         "    const compressed = tt; // raw time table (browser patch)"),
        ("""  finish() {
    if (this.finished) return;""",
         """  finish() {
    if (this.finished) return this.data.slice(0, this.pos);"""),
        ("    fs.closeSync(this.fd);\n",
         "    return this.data.slice(0, this.pos);\n"),
        # ByteWriter: Buffer -> Uint8Array/TextEncoder.
        ("""  u8(v) {
    this.push(Buffer.from([v & 0xff]));
  }
  i8(v) {
    this.push(Buffer.from([v & 0xff]));
  }
  u64be(v) {
    const b = Buffer.alloc(8);
    b.writeBigUInt64BE(BigInt(v));
    this.push(b);
  }
  f64le(v) {
    const b = Buffer.alloc(8);
    b.writeDoubleLE(v);
    this.push(b);
  }
  cstr(s) {
    this.push(Buffer.from(s, 'utf8'));
    this.u8(0);
  }
  cstrFixed(s, maxLen) {
    const bytes = Buffer.from(s, 'utf8');
    if (bytes.length >= maxLen) {
      throw new Error(`FST header string too long (max ${maxLen}): ${s}`);
    }
    this.push(bytes);
    this.push(Buffer.alloc(maxLen - bytes.length));
  }""",
         """  u8(v) {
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
  }"""),
        ("    this.push(Buffer.from(bytes));\n  }\n  varI64(v) {",
         "    this.push(Uint8Array.from(bytes));\n  }\n  varI64(v) {"),
        ("    this.push(Buffer.from(bytes));\n  }\n  bytes() {",
         "    this.push(Uint8Array.from(bytes));\n  }\n  bytes() {"),
        ("""  bytes() {
    return Buffer.concat(this.chunks, this.length);
  }""",
         """  bytes() {
    return concatBytes(this.chunks, this.length);
  }"""),
        ("""function concatBytes(chunks) {
  return Buffer.concat(chunks);
}""",
         """function concatBytes(chunks, length) {
  const total = length ??
    chunks.reduce((n, c) => n + c.length, 0);
  const out = new Uint8Array(total);
  let off = 0;
  for (const c of chunks) {
    out.set(c, off);
    off += c.length;
  }
  return out;
}"""),
        ("    out.push(Buffer.from(values, 'latin1'));",
         "    out.push(Uint8Array.from(values, (c) => c.charCodeAt(0) & 0xff));"),
        ("    out.push(Buffer.from(input.subarray(start)));",
         "    out.push(input.slice(start));"),
        ("    out.push(Buffer.from(input.subarray(literalStart, literalStart + litLen)));",
         "    out.push(input.slice(literalStart, literalStart + litLen));"),
        ("    out.push(Buffer.from([offset & 0xff, (offset >> 8) & 0xff]));",
         "    out.push(Uint8Array.of(offset & 0xff, (offset >> 8) & 0xff));"),
    ])


if __name__ == "__main__":
    main()
