// elf2hex: convert a linked ELF (32/64-bit, little-endian) into a
// $readmemh word image for a memory loaded at address 0: PT_LOAD
// segments land at their virtual addresses, gaps and bss are
// zero-filled, and word 0 is patched with a `jal x0, entry`
// trampoline so a core resetting to 0 reaches the ELF entry point
// wherever the linker placed it.
//
// Shared by the shell's elf2hex builtin and the debug session
// (Phase 5 grill 4: the ELF is the firmware source, so the debug
// RAM image is derived from the same ELF that carries the DWARF
// symbols and the two can never drift).

export function parseElfEntry(bytes: Uint8Array): number {
  if (bytes.length < 64 || bytes[0] !== 0x7f || bytes[1] !== 0x45 ||
      bytes[2] !== 0x4c || bytes[3] !== 0x46) {
    throw new Error('not an ELF file');
  }
  if (bytes[5] !== 1) throw new Error('only little-endian ELF is supported');
  const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const cls = bytes[4];
  if (cls === 1) return dv.getUint32(24, true);
  if (cls === 2) return Number(dv.getBigUint64(24, true));
  throw new Error(`bad ELF class ${cls}`);
}

export function elfToHex(bytes: Uint8Array, minSize: number): string {
  const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const bad = (msg: string) => new Error(msg);
  if (bytes.length < 64 || bytes[0] !== 0x7f || bytes[1] !== 0x45 ||
      bytes[2] !== 0x4c || bytes[3] !== 0x46) {
    throw bad('not an ELF file');
  }
  if (bytes[5] !== 1) throw bad('only little-endian ELF is supported');
  const cls = bytes[4];
  let entry = 0;
  let phoff = 0;
  let phentsize = 0;
  let phnum = 0;
  if (cls === 1) {
    entry = dv.getUint32(24, true);
    phoff = dv.getUint32(28, true);
    phentsize = dv.getUint16(42, true);
    phnum = dv.getUint16(44, true);
  } else if (cls === 2) {
    entry = Number(dv.getBigUint64(24, true));
    phoff = Number(dv.getBigUint64(32, true));
    phentsize = dv.getUint16(54, true);
    phnum = dv.getUint16(56, true);
  } else {
    throw bad(`bad ELF class ${cls}`);
  }
  interface Seg { off: number; vaddr: number; filesz: number; memsz: number }
  const segs: Seg[] = [];
  let maxEnd = 0;
  for (let i = 0; i < phnum; i++) {
    const off = phoff + i * phentsize;
    let pType = 0, pOff = 0, pVaddr = 0, pFilesz = 0, pMemsz = 0;
    if (cls === 1) {
      pType = dv.getUint32(off, true);
      pOff = dv.getUint32(off + 4, true);
      pVaddr = dv.getUint32(off + 8, true);
      pFilesz = dv.getUint32(off + 16, true);
      pMemsz = dv.getUint32(off + 20, true);
    } else {
      pType = dv.getUint32(off, true);
      pOff = Number(dv.getBigUint64(off + 8, true));
      pVaddr = Number(dv.getBigUint64(off + 16, true));
      pFilesz = Number(dv.getBigUint64(off + 32, true));
      pMemsz = Number(dv.getBigUint64(off + 40, true));
    }
    if (pType !== 1) continue; // PT_LOAD only
    segs.push({ off: pOff, vaddr: pVaddr, filesz: pFilesz, memsz: pMemsz });
    if (pVaddr + pMemsz > maxEnd) maxEnd = pVaddr + pMemsz;
  }
  if (!segs.length) throw bad('no PT_LOAD segments');
  if (minSize > 0 && maxEnd > minSize) {
    throw bad(`image needs ${maxEnd} bytes, more than --size ${minSize}`);
  }
  const wordCount = Math.ceil(Math.max(maxEnd, minSize) / 4);
  const words = new Uint32Array(wordCount);
  for (const seg of segs) {
    for (let i = 0; i < seg.filesz; i++) {
      const addr = seg.vaddr + i;
      // Clear-then-set: overlapping PT_LOAD segments (linker header
      // segment at vaddr 0) must overwrite, not OR together.
      words[addr >> 2] &= ~(0xff << (8 * (addr & 3)));
      words[addr >> 2] |= bytes[seg.off + i] << (8 * (addr & 3));
    }
  }
  if (entry !== 0) {
    if (entry >= 0x100000 || (entry & 3) !== 0) {
      throw bad(`entry 0x${entry.toString(16)} is out of trampoline range (needs 4-aligned, below 1 MiB)`);
    }
    const imm = entry;
    const word = (((imm >> 20) & 1) << 31) | (((imm >> 1) & 0x3ff) << 21) |
      (((imm >> 11) & 1) << 20) | (((imm >> 12) & 0xff) << 12) | 0x6f;
    words[0] = word >>> 0;
  }
  const lines = [`// elf2hex: ${wordCount} words, entry 0x${entry.toString(16)}`];
  for (const w of words) lines.push(w.toString(16).padStart(8, '0'));
  return lines.join('\n') + '\n';
}

/**
 * ELF -> $readmemh word image for RAM based at `base` (Tier A Verilator
 * wrapper): PT_LOAD segments land at vaddr-base, gaps/bss zero-filled.
 * No trampoline: the wrapper boot address is the ELF entry by contract
 * (template PROGADDR_RESET / boot_addr = entry). Segments outside
 * [base, base+size) are a named error, never silently clipped.
 */
export function elfToHexAt(bytes: Uint8Array, base: number, size: number): string {
  const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  if (bytes.length < 64 || bytes[0] !== 0x7f || bytes[1] !== 0x45 ||
      bytes[2] !== 0x4c || bytes[3] !== 0x46) {
    throw new Error('not an ELF file');
  }
  if (bytes[5] !== 1) throw new Error('only little-endian ELF is supported');
  const cls = bytes[4];
  let phoff = 0, phentsize = 0, phnum = 0;
  if (cls === 1) {
    phoff = dv.getUint32(28, true);
    phentsize = dv.getUint16(42, true);
    phnum = dv.getUint16(44, true);
  } else if (cls === 2) {
    phoff = Number(dv.getBigUint64(32, true));
    phentsize = dv.getUint16(54, true);
    phnum = dv.getUint16(56, true);
  } else {
    throw new Error(`bad ELF class ${cls}`);
  }
  const words = new Uint32Array(Math.ceil(size / 4));
  let segs = 0;
  for (let i = 0; i < phnum; i++) {
    const off = phoff + i * phentsize;
    let pType = 0, pOff = 0, pVaddr = 0, pFilesz = 0, pMemsz = 0;
    if (cls === 1) {
      pType = dv.getUint32(off, true);
      pOff = dv.getUint32(off + 4, true);
      pVaddr = dv.getUint32(off + 8, true);
      pFilesz = dv.getUint32(off + 16, true);
      pMemsz = dv.getUint32(off + 20, true);
    } else {
      pType = dv.getUint32(off, true);
      pOff = Number(dv.getBigUint64(off + 8, true));
      pVaddr = Number(dv.getBigUint64(off + 16, true));
      pFilesz = Number(dv.getBigUint64(off + 32, true));
      pMemsz = Number(dv.getBigUint64(off + 40, true));
    }
    if (pType !== 1 || pMemsz === 0) continue;
    segs++;
    if (pVaddr < base || pVaddr + pMemsz > base + size) {
      throw new Error(
        `ELF segment 0x${pVaddr.toString(16)}+${pMemsz} outside RAM ` +
        `0x${base.toString(16)}+${size}`);
    }
    for (let j = 0; j < pFilesz; j++) {
      const addr = pVaddr - base + j;
      words[addr >> 2] &= ~(0xff << (8 * (addr & 3)));
      words[addr >> 2] |= bytes[pOff + j] << (8 * (addr & 3));
    }
  }
  if (!segs) throw new Error('no PT_LOAD segments');
  const lines = [`// elf2hexAt: base 0x${base.toString(16)}, ${words.length} words`];
  for (const w of words) lines.push(w.toString(16).padStart(8, '0'));
  return lines.join('\n') + '\n';
}
