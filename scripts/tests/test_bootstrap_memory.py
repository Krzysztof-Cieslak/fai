"""Only reviewed test additions can supply an embedded ownership fixture."""

import hashlib
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_memory as memory
from bootstrap_observations import Difference
import bootstrap_rebuild as rebuild


class LibraryFixtures(unittest.TestCase):
    def setUp(self):
        self.path = "<std>/networking/Http.fai"
        self.text = '\npublic probe : String\nlet probe = "λ"\n'
        self.key = hashlib.sha256(self.text.encode()).hexdigest()
        self.data = {"files": {}, "focus": self.path, "standard": {self.path: "1" * 64},
                     "mode": "default", "extension": [self.path, self.text]}
        self.catalog = {self.key: ("perceus_storage", "Http")}
        self.enterContext(patch.object(memory, "approved", return_value=self.catalog))

    def identify(self):
        return memory.extension(self.data, "perceus_storage::retained_mapped_headers_release_all_mappings")

    def test_requested_extension_is_compiled_in_once(self):
        self.assertEqual(self.identify(), (self.key, "Http", self.text))
        source = memory.fixtures({"a": self.data, "b": self.data}).decode()
        self.assertEqual(source.count(self.key), 1)
        self.assertIn(r'let probe = \"λ\"\n', source)

    def test_an_unrelated_name_does_not_authorize_an_addition(self):
        with self.assertRaisesRegex(Difference, "owner"):
            memory.extension(self.data, "array_sort::other")

    def test_an_ordinary_file_cannot_replace_the_test_entry(self):
        self.data["files"][self.path] = self.text
        with self.assertRaisesRegex(ValueError, "library entry"):
            self.identify()

    def test_text_changes_including_trailing_whitespace_need_review(self):
        self.data["extension"][1] += " "
        with self.assertRaisesRegex(ValueError, "unknown test extension"):
            self.identify()

    def test_the_correct_suffix_on_another_module_is_rejected(self):
        self.data["extension"][0] = "<std>/networking/Headers.fai"
        self.data["standard"][self.data["extension"][0]] = "2" * 64
        with self.assertRaisesRegex(ValueError, "fixture target"):
            self.identify()

    def test_an_unlisted_sdk_source_is_rejected(self):
        self.data["standard"].clear()
        with self.assertRaisesRegex(ValueError, "fixture target"):
            self.identify()

    def test_an_ordinary_user_source_is_never_embedded(self):
        generated = memory.fixtures({"a": {"files": {"<std>/Http.fai": self.text}}})
        self.assertNotIn(b"probe", generated)

    def test_a_control_may_not_replace_a_driver_run(self):
        self.data["mode"] = "no-static"
        with self.assertRaisesRegex(ValueError, "library fixture"):
            self.identify()

    def test_a_synthetic_pair_module_must_retain_its_name(self):
        self.catalog[self.key] = ("perceus_storage", "Pairs")
        self.data["extension"][0] = "<std>/Pairs.fai"
        with self.assertRaisesRegex(ValueError, "synthetic table"):
            self.identify()


class ReviewedSources(unittest.TestCase):
    def test_the_header_window_uses_the_exact_original_fixture(self):
        file = memory.FIXTURES.parents[2] / "crates/fai-tests/tests/perceus_storage.rs"
        text = file.read_text(encoding="utf-8").split('const RETAINED_HEADERS: &str = r#"', 1)[1].split('"#;', 1)[0]
        key = hashlib.sha256(text.encode()).hexdigest()
        self.assertEqual(memory.approved()[key], ("perceus_storage", "Http"))

    def test_only_the_private_table_example_is_relocated(self):
        self.assertEqual(memory.physical("Http"), "Http")
        self.assertEqual(memory.physical("Pairs"), "TextCells")


class DependencyValues(unittest.TestCase):
    def setUp(self):
        self.data = {"focus": "app/App.fai",
                     "files": {"app/App.fai": "module App", "left/Math.fai": "module Math\n",
                               "right/Math.fai": "module Math\n"},
                     "owners": {"app/App.fai": ["app", {"left": "left", "right": "right"}],
                                "left/Math.fai": ["left", {}], "right/Math.fai": ["right", {}]}}
        self.calls = []
        self.units = {memory.dependency_scope(self.data) + ".compute":
                      {"functions": [{"blocks": [{"ops": self.calls}]}]}}
        for owner, value in (("left", 10), ("right", 20)):
            name = "P" + memory.fingerprint(owner) + "$L$Math.value"
            signature = {"name": "ff_" + memory.fingerprint(name) + "__i", "params": [], "returns": ["i64"]}
            self.calls.append({"call": [signature["name"], []]})
            entry = {"signature": signature, "export": True, "blocks": [{"ops": [{"const": ["i64", value]}]}]}
            self.units[name] = {"settings": {"pic": False}, "functions": [entry]}

    def test_the_two_same_named_values_are_used_by_the_importer(self):
        memory.verify_dependencies(self.units)

    def test_an_alias_cannot_bind_both_names_to_one_package(self):
        self.data["owners"]["app/App.fai"][1]["right"] = "left"
        with self.assertRaisesRegex(Difference, "dependency owners"):
            memory.dependency_scope(self.data)

    def test_two_calls_to_one_symbol_cannot_supply_both_values(self):
        self.calls[1] = self.calls[0]
        with self.assertRaisesRegex(ValueError, "missing dependency call"):
            memory.verify_dependencies(self.units)

    def test_swapped_definitions_fail_even_when_the_sum_is_unchanged(self):
        for name in memory.dependency_values():
            item = self.units[name]["functions"][0]["blocks"][0]["ops"][0]["const"]
            item[1] = 30 - item[1]
        with self.assertRaisesRegex(Difference, "dependency initializer"):
            memory.verify_dependencies(self.units)

    def test_a_nullary_constant_has_no_uniform_arguments(self):
        name = min(memory.dependency_values())
        self.units[name]["functions"][0]["signature"]["params"].append("i64")
        with self.assertRaisesRegex(Difference, "dependency entry"):
            memory.verify_dependencies(self.units)


class ByteClasses(unittest.TestCase):
    def setUp(self):
        # Three bytes in two vector lanes; both halves share a low nibble.
        table = [int(i in (63, 169, 195)) for i in range(256)] + [0] * 32
        table[256 + 15], table[272 + 9], table[272 + 3] = 8, 4, 16
        self.entry = {"name": "class_keys", "bytes": table, "align": 8, "export": False,
                      "writable": False, "relocations": []}
        self.args = [0, 1]
        self.ops = [{"address": "class_keys"}, {"call": ["fai_string_bytes_all_table", self.args]}]
        self.unit = {"data": [self.entry], "functions": [{"blocks": [{"params": ["i64"], "ops": self.ops}]}]}

    def verify(self):
        memory.byte_class("Bytes.fixedText", self.unit)

    def test_complete_scalar_and_vector_domains(self):
        self.verify()

    def test_a_missing_scalar_member_fails(self):
        self.entry["bytes"][195] = 0
        with self.assertRaisesRegex(Difference, "scalar and vector"):
            self.verify()

    def test_a_vector_bit_in_another_half_fails(self):
        self.entry["bytes"][256 + 3] = 16
        with self.assertRaisesRegex(Difference, "scalar and vector"):
            self.verify()

    def test_unused_table_cannot_replace_a_reader_argument(self):
        self.args[1] = 0
        with self.assertRaisesRegex(Difference, "address passed"):
            self.verify()

    def test_a_variable_mask_cannot_acquire_the_fixed_table(self):
        self.ops[-1]["call"][0] = "fai_string_bytes_all_raw"
        with self.assertRaisesRegex(ValueError, "dynamic input"):
            memory.byte_class("Bytes.varyingText", self.unit)


class BufferRelease(unittest.TestCase):
    def setUp(self):
        self.test = {"imm": ["eq", 1, 1]}
        self.branch = [2, [1, [0]], [2, [0]]]
        self.guard = {"params": ["i64"], "ops": [{"atomicLoad": 0}, self.test], "exit": {"branch": self.branch}}
        self.free = {"params": ["i64"], "ops": [{"const": ["i64", 0]}, {"store": [1, 0, 0]},
                                                {"call": ["fai_free", [0]]}], "exit": {"return": []}}
        self.slow = {"params": ["i64"], "ops": [{"call": ["fai_drop", [0]]}], "exit": {"return": []}}
        self.blocks = [self.guard, self.free, self.slow]
        self.op = ["repeatLeaf"]
        self.entry = {"blocks": [{"steps": [["eval", 1, 2, ["native", self.op]]]}]}

    def verify(self, leaf="floats"):
        definition = {"id": ["Main", leaf], "entry": self.entry}
        proof = {"definition": definition, "owned": rebuild.digest(definition)}
        memory.array_release("Main." + leaf, {"functions": [{"blocks": self.blocks}]}, proof)

    def test_single_local_and_shared_release_paths(self):
        self.verify()

    def test_boxed_integers_keep_their_scan(self):
        self.op[0] = "repeat"
        with self.assertRaisesRegex(Difference, "leaf release selection"):
            self.verify("integers")

    def test_the_count_must_be_read_atomically(self):
        self.guard["ops"][0] = {"load": ["i64", 0, 0]}
        with self.assertRaisesRegex(ValueError, "atomic array count"):
            self.verify()

    def test_another_reference_cannot_share_the_free_path(self):
        self.test["imm"][2] = 2
        with self.assertRaisesRegex(Difference, "one local reference"):
            self.verify()

    def test_the_actual_count_comparison_must_drive_the_branch(self):
        self.branch[0] = 1
        with self.assertRaisesRegex(ValueError, "unverified branch"):
            self.verify()

    def test_a_second_path_cannot_bypass_the_guard(self):
        self.slow["exit"] = {"jump": [1, [0]]}
        with self.assertRaisesRegex(ValueError, "unguarded"):
            self.verify()

    def test_inverted_inline_free_is_rejected(self):
        self.branch[1], self.branch[2] = self.branch[2], self.branch[1]
        with self.assertRaisesRegex(ValueError, "inverted"):
            self.verify()

    def test_the_header_must_be_cleared_before_release(self):
        self.free["ops"][1]["store"][2] = 8
        with self.assertRaisesRegex(Difference, "zero count"):
            self.verify()

    def test_aliased_buffers_use_the_runtime_drop(self):
        self.slow["ops"].clear()
        with self.assertRaisesRegex(Difference, "shared buffer"):
            self.verify("shared")


class ScopedSources(unittest.TestCase):
    def setUp(self):
        self.files = {"SqliteTest.fai": "module SqliteTest",
                      "packages/sql/src/Sql.fai": "module Sql",
                      "packages/sqlite/src/Sqlite.fai": "module Sqlite",
                      "packages/uuid/src/Uuid.fai": "module Uuid"}
        self.owners = {
            "SqliteTest.fai": ["sqlite-app-fixture", {"sql": "sql-fixture", "sqlite": "sqlite-fixture"}],
            "packages/sql/src/Sql.fai": ["sql-fixture", {"uuid": "uuid-fixture"}],
            "packages/sqlite/src/Sqlite.fai": ["sqlite-fixture", {"sql": "sql-fixture", "uuid": "uuid-fixture"}],
            "packages/uuid/src/Uuid.fai": ["uuid-fixture", {}],
        }
        self.data = {"files": self.files, "owners": self.owners, "focus": "SqliteTest.fai"}
        self.metadata = {p.split("/")[1]: {Path(p).name: memory.fingerprint(text)}
                         for p, text in self.files.items() if p.startswith("packages/")}

    def verify(self):
        return memory.package_scope(self.data, "SqliteTest", self.metadata)

    def test_package_qualified_entry_and_literal_source_paths(self):
        app = memory.fingerprint("sqlite-app-fixture")
        self.assertEqual(self.verify(), f"P{app}$L$SqliteTest")
        folder = Path(self.enterContext(tempfile.TemporaryDirectory()))
        memory.package_request(folder, self.data)
        fields = (folder / "request").read_bytes().decode().split("\0")
        self.assertEqual(fields[:3], ["fai-workspace-1", "image", memory.fingerprint("SqliteTest.fai")])
        self.assertEqual(fields.count("use"), 5)
        self.assertEqual(len(list(folder.glob("*.fai"))), 4)
        self.assertFalse((folder / "packages").exists())

    def test_a_missing_dependency_is_rejected(self):
        self.owners["SqliteTest.fai"][1].pop("sql")
        with self.assertRaisesRegex(Difference, "application owner"):
            self.verify()

    def test_the_source_package_content_must_match_the_qualification_revision(self):
        self.files["packages/uuid/src/Uuid.fai"] += "\n// changed\n"
        with self.assertRaisesRegex(Difference, "fixture sources"):
            self.verify()

    def test_a_scope_without_a_matching_input_is_rejected(self):
        self.owners.pop("packages/uuid/src/Uuid.fai")
        with self.assertRaisesRegex(ValueError, "misplaced package"):
            self.verify()
