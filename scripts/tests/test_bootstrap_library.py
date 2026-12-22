"""Coverage of the authenticated standard files and their native entry points."""

import hashlib
from pathlib import Path
import re
import unittest


ROOT = Path(__file__).resolve().parents[2]
LIBRARY = ROOT / "compiler/src/resolution/Library.fai"
PRIMITIVES = ROOT / "compiler/src/core/Primitive.fai"
ADAPTER = ROOT / "crates/fai-clif-adapter/src/runtime.rs"


class LibraryTests(unittest.TestCase):
    def test_every_standard_source_has_an_exact_digest(self):
        files = sorted((ROOT / "std").rglob("*.fai"))
        expected = {p.relative_to(ROOT / "std").as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
                    for p in files}
        items = re.findall(r'item "(\w+)" "(\w+)" "([a-f0-9]{64})"', LIBRARY.read_text())
        self.assertEqual(len(items), len(expected))
        self.assertEqual({f"{folder}/{name}.fai": value for folder, name, value in items}, expected)

    def test_compiler_covers_all_standard_primitive_uses(self):
        text = "\n".join(p.read_text(encoding="utf-8") for p in (ROOT / "std").rglob("*.fai"))
        names = set(re.findall(r"\bPrim\.(\w+)", re.sub("//[^\n]*", "", text)))
        declared = re.findall(r'\| "(\w+)" ->', PRIMITIVES.read_text())
        self.assertTrue(names)
        self.assertEqual(set(declared), names)
        self.assertEqual(len(declared), len(names))

    def test_every_standard_foreign_symbol_is_available_to_jit(self):
        text = "\n".join(p.read_text(encoding="utf-8") for p in (ROOT / "std").rglob("*.fai"))
        symbols = set(re.findall(r'\bforeign\s+"(\w+)"', text))
        available = re.findall(r"^\s+(fai_\w+),$", ADAPTER.read_text(), re.MULTILINE)
        self.assertTrue(symbols)
        self.assertEqual(symbols - set(available), set())
        self.assertEqual(len(available), len(set(available)))
