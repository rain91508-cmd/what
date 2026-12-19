#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
import sys
mem = bytearray(128 * 1024)
upper = 0
for line in open(sys.argv[1]):
    line = line.strip()
    if not line or line[0] != ':': continue
    b = bytes.fromhex(line[1:])
    n, addr, typ = b[0], int.from_bytes(b[1:3], 'big'), b[3]
    data = b[4:4+n]
    if typ == 4: upper = int.from_bytes(data, 'big') << 16
    elif typ == 0:
        start = upper + addr
        mem[start:start+n] = data
with open(sys.argv[2], 'w') as out:
    for i in range(0, len(mem), 4):
        out.write(mem[i:i+4][::-1].hex() + '\n')
