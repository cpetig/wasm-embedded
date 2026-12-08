#!/usr/bin/env python3
"""Declare every memory of a multi-memory module with its used size, in bytes (custom page sizes).

    shrink-memories.py in.wasm out.wasm

meld's `--memory-page-size 1` only applies to its packed single memory; with `--memory multi` each
component keeps one 64 KiB page. The scalar components here never grow memory and never allocate
(`components/rt` refuses), so a component only ever touches its shadow stack and its data, both
below `__heap_base`. This script declares each memory as exactly that extent. meld drops the
`__heap_base` exports, so it is recovered as the smallest immutable i32 global at or above the end
of the memory's data and its stack (`.bss` past the last data segment is not written as data).

It refuses modules that use memory.size or memory.grow (the declared size would be observable)
and leaves the module unchanged otherwise. Stack-pointer globals are matched to memories by the
data segments: a stack-first component's stack pointer equals the start of its first data segment.
"""
import subprocess
import sys


def leb(b, i):
    r = s = 0
    while True:
        x = b[i]
        i += 1
        r |= (x & 0x7F) << s
        s += 7
        if x < 0x80:
            return r, i


def enc(n):
    out = bytearray()
    while True:
        x = n & 0x7F
        n >>= 7
        out.append(x | (0x80 if n else 0))
        if not n:
            return bytes(out)


def main(src, dst):
    wat = subprocess.run(["wasm-tools", "print", src], capture_output=True, text=True, check=True).stdout
    if "memory.size" in wat or "memory.grow" in wat:
        sys.exit("module uses memory.size/memory.grow: its memory sizes are observable")
    b = open(src, "rb").read()
    assert b[:8] == b"\0asm\1\0\0\0"
    sections = []
    i = 8
    while i < len(b):
        sid = b[i]
        n, j = leb(b, i + 1)
        sections.append((sid, b[j : j + n]))
        i = j + n
    ends = {}    # memory -> end of data
    starts = {}  # memory -> start of first data segment
    sps = []     # initial values of mutable i32 globals
    consts = []  # initial values of immutable i32 globals (the components' __heap_base among them)
    nmem = 0
    for sid, body in sections:
        if sid == 5:
            nmem, _ = leb(body, 0)
        if sid == 6:  # globals
            n, k = leb(body, 0)
            for _ in range(n):
                ty, mut = body[k], body[k + 1]
                k += 2
                assert body[k] == 0x41, "non-i32.const global initialiser"
                v, k = leb(body, k + 1)  # small positive values only
                assert body[k] == 0x0B
                k += 1
                if ty == 0x7F:
                    (sps if mut == 1 else consts).append(v)
        if sid == 11:  # data
            n, k = leb(body, 0)
            for _ in range(n):
                flag, k = leb(body, k)
                mem = 0
                if flag == 2:
                    mem, k = leb(body, k)
                assert flag in (0, 2), "passive data segment"
                assert body[k] == 0x41
                off, k = leb(body, k + 1)
                assert body[k] == 0x0B
                size, k = leb(body, k + 1)
                k += size
                ends[mem] = max(ends.get(mem, 0), off + size)
                starts[mem] = min(starts.get(mem, off), off)
    sizes = []
    for m in range(nmem):
        used = ends.get(m, 0)
        for sp in sps:
            if sp == starts.get(m):  # stack-first: the stack ends where the data starts
                used = max(used, sp)
        # .bss past the last data segment is still in use: extend to the component's __heap_base,
        # the smallest immutable global not below the used extent (each one matches one memory).
        heap_base = min((c for c in consts if c >= used), default=None)
        if heap_base is None:
            sys.exit(f"memory {m}: no __heap_base candidate >= {used}")
        consts.remove(heap_base)
        sizes.append((heap_base + 7) & ~7)
    out = bytearray(b[:8])
    for sid, body in sections:
        if sid == 5:
            new = bytearray(enc(nmem))
            for s in sizes:
                # flags: 0x01 has max | 0x08 custom page size; then min, max, log2(page size) = 0
                new += bytes([0x09]) + enc(s) + enc(s) + bytes([0])
            body = bytes(new)
        out += bytes([sid]) + enc(len(body)) + body
    open(dst, "wb").write(out)
    for m, s in enumerate(sizes):
        print(f"  memory {m}: {s} bytes")


if __name__ == "__main__":
    main(*sys.argv[1:])
