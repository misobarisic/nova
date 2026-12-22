import importlib.util
from pathlib import Path
import struct
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("relro", ROOT / "android/relro.py")
relro = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(relro)


def library(wide, protected):
    """An ELF with a writable segment 0x1a30..0x3648 and a RELRO of `protected` bytes."""
    start, size = 0x1A30, 0x1C18
    if wide:
        header = b"\x7fELF\x02\x01\x01".ljust(16, b"\0") + struct.pack(
            "<HHIQQQIHHHHHH", 3, 62, 1, 0, 64, 0, 0, 64, 56, 3, 0, 0, 0)
        entry = lambda kind, at, memory: struct.pack("<IIQQQQQQ", kind, 6, at, at, at, min(memory, size), memory, 1)
    else:
        header = b"\x7fELF\x01\x01\x01".ljust(16, b"\0") + struct.pack(
            "<HHIIIIIHHHHHH", 3, 40, 1, 0, 52, 0, 0, 52, 32, 3, 0, 0, 0)
        entry = lambda kind, at, memory: struct.pack("<IIIIIIII", kind, at, at, at, min(memory, size), memory, 6, 1)
    return header + entry(1, 0, 0x1000) + entry(1, start, size) + entry(relro.PT_GNU_RELRO, start, protected) + b"rest"


class RelroTests(unittest.TestCase):
    def test_a_range_past_its_segment_ends_with_it_and_nothing_else_changes(self):
        for wide in (True, False):
            with self.subTest(wide=wide), tempfile.TemporaryDirectory() as scratch:
                path = Path(scratch) / "lib.so"
                path.write_bytes(library(wide, 0x45D0))
                self.assertTrue(relro.excess(path.read_bytes()))
                relro.clamp(path)
                self.assertEqual(path.read_bytes(), library(wide, 0x1C18))
                self.assertFalse(relro.excess(path.read_bytes()))

    def test_a_range_inside_its_segment_is_left_alone(self):
        for size in (0x1000, 0x1C18):
            self.assertEqual(relro.excess(library(True, size)), [])

    def test_the_media_libraries_are_trimmed_when_staged(self):
        flake = (ROOT / "flake.nix").read_text()
        self.assertIn("${./android/relro.py}", flake)


if __name__ == "__main__":
    unittest.main()
