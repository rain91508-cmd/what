#!/usr/bin/env python3
"""Signal-width regression check (oracle-level, no browser).

Guards the defect class found 2026-11-28 on cva6: instance SignalInst
slices under-collected (79 vs 133 in i_frontend) so clients pairing
def[i] <-> inst[start+i] read shifted records, and parameter entries
carried uninitialized msb garbage (128) into the records they shifted
onto -- the panel showed every affected signal as [128:0].

Invariants checked per raw KDB:
  A. For every module, its SignalInst slice length equals the signal
     def count of its def module (the pairing contract).
  B. PARAMETER / LOCALPARAM defs never carry an inst msb (parameters
     have no width; a value there is uninitialized-memory garbage).
  C. cva6 spot widths (only when work@cva6.i_frontend is present):
     bht_q=1, btb_q=64, npc_q=63, boot_addr_i=63, rvi_*=1, if_ready
     scalar -- on the i_frontend instance slice.

Usage: check_widths.py <raw.kdb> [more.kdb ...]
Exit code 0 iff all checks pass.
"""
import sys, os, ctypes
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from kdb_oracle import fields, parse_signaldef


def decompress_cwdk(data):
    if data[:4] != b"CWDK":
        return data
    if len(data) < 8:
        raise ValueError("truncated CWDK header")
    original_size = int.from_bytes(data[4:8], "little")
    compressed = data[8:]
    lib = ctypes.CDLL("libzstd.so.1")
    lib.ZSTD_decompress.argtypes = [
        ctypes.c_void_p, ctypes.c_size_t, ctypes.c_void_p, ctypes.c_size_t]
    lib.ZSTD_decompress.restype = ctypes.c_size_t
    lib.ZSTD_isError.argtypes = [ctypes.c_size_t]
    lib.ZSTD_isError.restype = ctypes.c_uint
    out = ctypes.create_string_buffer(original_size)
    src = ctypes.create_string_buffer(compressed)
    n = lib.ZSTD_decompress(out, original_size, src, len(compressed))
    if lib.ZSTD_isError(n):
        raise ValueError(f"zstd decompression failed for CWDK payload (size {len(compressed)})")
    return out.raw[:n]


def load(path):
    data = decompress_cwdk(open(path, "rb").read())
    modules, insts = [], []
    for fno, wt, v in fields(data):
        if fno == 4:
            m = {"name": None, "is_instance": False, "def_id": None,
                 "start": None, "defs": []}
            for f2, w2, v2 in fields(v):
                if f2 == 1: m["name"] = v2.decode("utf-8", "replace")
                elif f2 == 4: m["defs"].append(parse_signaldef(v2))
                elif f2 == 6: m["is_instance"] = bool(v2)
                elif f2 == 8: m["def_id"] = v2
                elif f2 == 9: m["start"] = v2
            modules.append(m)
        elif fno == 6:
            inst = {"msb": None}
            for f2, w2, v2 in fields(v):
                if f2 == 3: inst["msb"] = v2
            insts.append(inst)
    for i, m in enumerate(modules):
        m["id"] = i + 1
    return modules, insts


def slice_len(m, modules, n_insts):
    starts = sorted(x["start"] for x in modules if x["start"] is not None)
    later = [s for s in starts if s > m["start"]]
    return (min(later) if later else n_insts) - m["start"]


def check(path):
    modules, insts = load(path)
    by_id = {m["id"]: m for m in modules}
    fails = []
    # A: slice/def alignment
    n_align_bad = 0
    for m in modules:
        if m["start"] is None:
            continue
        dm = by_id.get(m["def_id"]) if m["is_instance"] else m
        if dm is None:
            continue
        sl = slice_len(m, modules, len(insts))
        if sl != len(dm["defs"]):
            n_align_bad += 1
            if n_align_bad <= 3:
                fails.append(f"A: module {m['name']} slice {sl} != def count {len(dm['defs'])}")
    if n_align_bad > 3:
        fails.append(f"A: ... and {n_align_bad - 3} more misaligned modules")
    # B: parameters carry no width
    n_param_bad = 0
    for m in modules:
        if m["start"] is None:
            continue
        dm = by_id.get(m["def_id"]) if m["is_instance"] else m
        if dm is None:
            continue
        for i, d in enumerate(dm["defs"]):
            if d["type"] in ("PARAMETER", "LOCALPARAM"):
                gi = m["start"] + i
                if gi < len(insts) and insts[gi]["msb"] is not None:
                    n_param_bad += 1
                    if n_param_bad <= 3:
                        fails.append(f"B: {m['name']}.{d['name']} param inst msb={insts[gi]['msb']}")
    if n_param_bad > 3:
        fails.append(f"B: ... and {n_param_bad - 3} more parameter-width leaks")
    # C: cva6 spot widths
    fe = next((m for m in modules if m["name"] == "work@cva6.i_frontend"), None)
    if fe is not None:
        dm = by_id[fe["def_id"]]
        idx = {d["name"]: i for i, d in enumerate(dm["defs"])}
        spots = {"bht_q": 1, "btb_q": 64, "npc_q": 63, "boot_addr_i": 63,
                 "rvi_return": 1, "rvi_call": 1, "rvi_branch": 1,
                 "rvi_jalr": 1, "rvi_jump": 1, "if_ready": None}
        for name, want in spots.items():
            if name not in idx:
                fails.append(f"C: {name} missing from frontend defs")
                continue
            got = insts[fe["start"] + idx[name]]["msb"]
            if got != want:
                fails.append(f"C: i_frontend.{name} inst msb={got}, want {want}")
    return fails


def main():
    total_fail = 0
    for path in sys.argv[1:]:
        fails = check(path)
        tag = os.path.basename(path)
        if fails:
            total_fail += len(fails)
            print(f"FAIL {tag}:")
            for f in fails:
                print(f"  - {f}")
        else:
            print(f"PASS {tag}: slice alignment + parameter cleanliness"
                  + (" + cva6 spot widths" if "cva6" in tag else ""))
    print(f"check_widths: {'FAIL' if total_fail else 'PASS'} ({total_fail} failures)")
    return 1 if total_fail else 0


if __name__ == "__main__":
    sys.exit(main())
