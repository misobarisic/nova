#!/usr/bin/env python3
"""Keep a library's read-only range inside the memory Android reserves for it.

LLD before 18 rounds GNU_RELRO up to 16 KiB pages without growing the segment it
protects. When that segment is the last one, a 4 KiB device has nothing mapped
there, and older Android versions refuse the library ("can't enable GNU RELRO
protection: Out of memory"). Ending the range with its segment protects exactly
the same bytes on both page sizes.

`relro.py LIBRARY...` rewrites the libraries in place.
"""
from pathlib import Path
import struct
import sys

PT_LOAD = 1
PT_GNU_RELRO = 0x6474E552


def _headers(data):
    if data[:4] != b"\x7fELF" or data[5] != 1 or data[4] not in (1, 2):
        raise ValueError("not a little-endian ELF library")
    wide = data[4] == 2
    table = struct.unpack_from("<Q", data, 32)[0] if wide else struct.unpack_from("<I", data, 28)[0]
    size, count = struct.unpack_from("<HH", data, 54 if wide else 42)
    # p_vaddr and p_memsz, as offsets into one program header.
    word, address, memory = ("<Q", 16, 40) if wide else ("<I", 8, 20)
    for index in range(count):
        at = table + index * size
        yield (struct.unpack_from("<I", data, at)[0], struct.unpack_from(word, data, at + address)[0],
               struct.unpack_from(word, data, at + memory)[0], word, at + memory)


def excess(data):
    """`(field format, field offset, size to write)` of every range that is too long."""
    headers = list(_headers(data))
    loads = [(start, start + size) for kind, start, size, *_ in headers if kind == PT_LOAD]
    found = []
    for kind, start, size, word, field in headers:
        if kind != PT_GNU_RELRO:
            continue
        end = next((end for begin, end in loads if begin <= start < end), None)
        if end is None:
            raise ValueError("GNU_RELRO is outside every segment")
        if start + size > end:
            found.append((word, field, end - start))
    return found


def clamp(path):
    data = bytearray(Path(path).read_bytes())
    for word, field, size in excess(data):
        struct.pack_into(word, data, field, size)
    Path(path).write_bytes(data)


if __name__ == "__main__":
    for library in sys.argv[1:]:
        clamp(library)
