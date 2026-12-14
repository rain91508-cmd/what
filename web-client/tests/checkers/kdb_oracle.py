#!/usr/bin/env python3
"""Tier-2 oracle: parse a raw (decompressed) WHAT KDB protobuf into JSON.

Usage: kdb_oracle.py <raw.kdb> [out.json]
Field numbers from interpreter/proto/kdb.proto.
"""
import sys, json

def read_varint(buf, pos):
    result = 0; shift = 0
    while True:
        b = buf[pos]; pos += 1
        result |= (b & 0x7F) << shift
        if not (b & 0x80): break
        shift += 7
    return result, pos

def fields(buf):
    pos = 0
    while pos < len(buf):
        tag, pos = read_varint(buf, pos)
        fno, wt = tag >> 3, tag & 7
        if wt == 0:
            v, pos = read_varint(buf, pos); yield fno, wt, v
        elif wt == 2:
            ln, pos = read_varint(buf, pos); yield fno, wt, buf[pos:pos+ln]; pos += ln
        elif wt == 5:
            yield fno, wt, buf[pos:pos+4]; pos += 4
        elif wt == 1:
            yield fno, wt, buf[pos:pos+8]; pos += 8
        else:
            raise ValueError(f"bad wire type {wt} at {pos}")

def packed_varints(buf):
    out, pos = [], 0
    while pos < len(buf):
        v, pos = read_varint(buf, pos); out.append(v)
    return out

TYPES = {0:"UNKNOWN",1:"WIRE",2:"REG",3:"LOGIC",4:"BIT",5:"INTEGER",6:"REAL",
         7:"PARAMETER",8:"LOCALPARAM",9:"STRUCT",10:"UNION",11:"PACKED_STRUCT",12:"ENUM"}

def parse_enumlit(buf):
    name, value = None, None
    for fno, wt, v in fields(buf):
        if fno == 1: name = v.decode("utf-8", "replace")
        elif fno == 2: value = v
    return {"name": name, "value": value}

def parse_signaldef(buf):
    d = {"name": None, "type": "UNKNOWN", "type_name": None, "is_packed": None,
         "msb": None, "lsb": None, "array_dims": [], "lits": [], "members": []}
    for fno, wt, v in fields(buf):
        if fno == 2: d["name"] = v.decode("utf-8", "replace")
        elif fno == 3: d["type"] = TYPES.get(v, str(v))
        elif fno == 6: d["type_name"] = v.decode("utf-8", "replace")
        elif fno == 7: d["is_packed"] = bool(v)
        elif fno == 8:
            dim = {}
            for f2, w2, v2 in fields(v):
                if f2 == 1: dim["size"] = v2
                elif f2 == 2: dim["msb"] = v2
                elif f2 == 3: dim["lsb"] = v2
            d["array_dims"].append(dim)
        elif fno == 9: d["members"].append(parse_signaldef(v))
        elif fno == 10: d["msb"] = v
        elif fno == 11: d["lsb"] = v
        elif fno == 12: d["lits"].append(parse_enumlit(v))
        elif fno == 13: d["is_signed"] = bool(v)
    return d

def parse_module(buf):
    m = {"name": None, "parent_module_id": None, "is_instance": None,
         "child_module_ids": [], "def_module_id": None, "signal_defs": []}
    for fno, wt, v in fields(buf):
        if fno == 1: m["name"] = v.decode("utf-8", "replace")
        elif fno == 2: m["parent_module_id"] = v
        elif fno == 4: m["signal_defs"].append(parse_signaldef(v))
        elif fno == 6: m["is_instance"] = bool(v)
        elif fno == 7:
            if wt == 2: m["child_module_ids"].extend(packed_varints(v))
            else: m["child_module_ids"].append(v)
        elif fno == 8: m["def_module_id"] = v
    return m

def parse_kdb(path):
    data = open(path, "rb").read()
    kb = {"modules": [], "hierarchies": [], "file_infos": [],
          "n_signal_insts": 0, "n_driver_locations": 0, "type_definitions": []}
    for fno, wt, v in fields(data):
        if fno == 2:
            fi = {}
            for f2, w2, v2 in fields(v):
                if f2 == 1: fi["path"] = v2.decode("utf-8", "replace")
                elif f2 == 2: fi["total_lines"] = v2
            kb["file_infos"].append(fi)
        elif fno == 4:
            kb["modules"].append(parse_module(v))
        elif fno == 5:
            h = {}
            for f2, w2, v2 in fields(v):
                if f2 == 1: h["top_module_id"] = v2
            kb["hierarchies"].append(h)
        elif fno == 6: kb["n_signal_insts"] += 1
        elif fno == 7: kb["n_driver_locations"] += 1
        elif fno == 8:
            td = {}
            for f2, w2, v2 in fields(v):
                if f2 == 1: td["name"] = v2.decode("utf-8", "replace")
                elif f2 == 2: td["kind"] = TYPES.get(v2, str(v2))
                elif f2 == 7: td.setdefault("lits", []).append(parse_enumlit(v2))
            kb["type_definitions"].append(td)
    for i, m in enumerate(kb["modules"]):
        m["id"] = i + 1
    return kb

if __name__ == "__main__":
    kb = parse_kdb(sys.argv[1])
    out = json.dumps(kb, indent=1, sort_keys=True)
    if len(sys.argv) > 2:
        open(sys.argv[2], "w").write(out)
    print(f"modules={len(kb['modules'])} files={len(kb['file_infos'])} "
          f"signal_insts={kb['n_signal_insts']} drivers={kb['n_driver_locations']} "
          f"typedefs={len(kb['type_definitions'])}")
    for m in kb["modules"]:
        print(f"  module id={m['id']} name={m['name']} parent={m['parent_module_id']} "
              f"inst={m['is_instance']} def={m['def_module_id']} children={m['child_module_ids']} "
              f"signals={len(m['signal_defs'])}")
