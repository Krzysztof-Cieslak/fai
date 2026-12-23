"""A persistent cache hit must agree with the bytes emitted in an independent process."""

from copy import deepcopy
import hashlib
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bootstrap_cache as cold
import bootstrap_driver as driver
from bootstrap_observations import Difference
import bootstrap_rebuild as rebuild


def artifact(name, extra=b""):
    key = hashlib.sha256(name.encode() + extra).hexdigest()
    data = b"\x7fELF" + name.encode() + b"\0" + extra
    stored = hashlib.sha256(key.encode() + data).digest() + data
    item = [key, hashlib.sha256(data).hexdigest(), False]
    if name == cold.PROBE:
        item.append(stored.hex())
    return item, hashlib.sha256(stored).hexdigest()


def build(inputs, token=False):
    prefix = b"ff_" + hashlib.sha256(b"Helper.sink").hexdigest().encode()
    symbol = prefix + (b"_r2i_v" if token else b"_i_v")
    result = {"inputs": rebuild.digest(inputs), "program": "b" * 64, "output": "3\n",
              "objects": {}, "cache": {}}
    for name in ("Main.main", "$launcher", cold.SINK, cold.PROBE):
        item, stored = artifact(name, symbol if name in (cold.SINK, cold.PROBE) else b"")
        result["objects"][name] = item
        result["cache"][item[0]] = stored
    return result


def warm(before, fresh):
    result = deepcopy(fresh)
    for item in result["objects"].values():
        item[2] = item[0] in before["cache"]
    result["cache"].update(before["cache"])
    return result


class DriverSelection(unittest.TestCase):
    def setUp(self):
        self.folder = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.names = sorted([*cold.DRIVER_IMAGES, cold.DRIVER_WORKER, "cache::tests::check", "unrelated"])
        self.expected = [cold.DRIVER_WORKER, "cache::tests::check"]
        self.record = {"names": self.names, "worker": cold.DRIVER_WORKER, "program": "e" * 64,
                       "incompatible": "f" * 64, "stdout": "100\n"}

    def verify(self):
        rebuild.write(self.folder / "profile.json", self.record)
        return cold.driver_receipt(self.folder, self.expected)

    def test_driver_build_and_cache_modules_have_separate_image_and_private_tests(self):
        self.assertEqual(self.verify(), self.record)

    def test_a_removed_image_case_requires_review(self):
        self.names.remove(min(cold.DRIVER_IMAGES))
        with self.assertRaisesRegex(ValueError, "missing driver"):
            self.verify()

    def test_a_new_test_in_the_cache_module_cannot_vanish_from_the_ledger(self):
        self.names.insert(0, "cache::tests::another")
        with self.assertRaisesRegex(Difference, "driver test selection"):
            self.verify()

    def test_a_worker_that_skipped_its_body_has_no_output(self):
        self.record["stdout"] = ""
        with self.assertRaisesRegex(ValueError, "opposite-profile worker"):
            self.verify()

    def test_a_worker_must_retain_the_incompatible_key(self):
        self.record["incompatible"] = "cache"
        with self.assertRaisesRegex(ValueError, "opposite-profile worker"):
            self.verify()


class DriverProfile(unittest.TestCase):
    def setUp(self):
        self.inputs = ["module Main"]
        self.foreign = build(self.inputs)
        self.current = build(self.inputs)
        for code, entry in ((b"incompatible", self.foreign), (b"current", self.current)):
            entry.update(output="100\n", cache={}, objects={})
            for name in ("Main.main", "Main.repeat", "$launcher"):
                row, stored = artifact(name, code)
                row[1] = hashlib.sha256(name.encode()).hexdigest()
                entry["objects"][name] = row
                entry["cache"][row[0]] = stored
        self.key = self.foreign["objects"]["Main.repeat"][0]
        self.current["cache"][self.key] = hashlib.sha256(driver.MARKER).hexdigest()
        self.hits = warm(self.current, self.current)

    def verify(self):
        return driver.check_profile(self.inputs, [self.foreign, self.current, self.hits])

    def test_one_preloaded_marker_survives_a_miss_and_a_hit(self):
        self.assertEqual(self.verify()["incompatible"], self.key)

    def test_removing_a_foreign_entry_is_not_cache_isolation(self):
        del self.current["cache"][self.key]
        with self.assertRaisesRegex(ValueError, "disk cache"):
            self.verify()

    def test_an_unchanged_program_with_a_substituted_object_is_rejected(self):
        self.hits["objects"]["Main.repeat"][1] = "0" * 64
        with self.assertRaisesRegex(Difference, "restored objects"):
            self.verify()

    def test_a_changed_executable_is_not_a_warm_hit(self):
        self.hits["program"] = "0" * 64
        with self.assertRaisesRegex(Difference, "cached program"):
            self.verify()

    def test_a_program_without_the_array_result_cannot_pass(self):
        self.current["output"] = ""
        with self.assertRaisesRegex(Difference, "array program results"):
            self.verify()


class RemoteFusion(unittest.TestCase):
    def setUp(self):
        self.results = {}
        for name, (_, _, cost) in driver.PIPELINES.items():
            native = build(driver.pipeline_sources(name))
            native["output"] = "27\n" if name == "partial" else "524800\n"
            native["counters"] = {"domain": "fai-object-storage-v1", "allocations": 3,
                                  "baselineLiveObjects": 0, "finalLiveObjects": 0,
                                  "baselineLiveBytes": 0, "finalLiveBytes": 0}
            for symbol in ["Helper.step", "Main.run$loop$1", *(["Main.run$loop$2"] if name == "partial" else [])]:
                item, stored = artifact(symbol)
                native["objects"][symbol] = item
                native["cache"][item[0]] = stored
            baseline = {"native": native, "jit": native["output"]}
            off = deepcopy(baseline)
            off["native"]["counters"]["allocations"] += cost
            self.results[name] = {"default": baseline, "no-fusion": off}

    def test_removing_the_list_spine_keeps_every_result(self):
        self.assertEqual(driver.check_pipelines(self.results)["list"], {"default": 3, "no-fusion": 1027})

    def test_a_fused_partial_map_is_rejected(self):
        native = self.results["partial"]["default"]["native"]
        item = native["objects"].pop("Main.run$loop$2")
        del native["cache"][item[0]]
        with self.assertRaisesRegex(Difference, "fused loop count"):
            driver.check_pipelines(self.results)

    def test_a_wrong_worker_result_cannot_be_hidden_by_a_native_pass(self):
        self.results["array"]["default"]["jit"] = "0\n"
        with self.assertRaisesRegex(Difference, "pipeline output"):
            driver.check_pipelines(self.results)

    def test_the_control_must_materialize_its_buffer(self):
        self.results["array"]["no-fusion"]["native"]["counters"]["allocations"] = 3
        with self.assertRaisesRegex(Difference, "allocation difference"):
            driver.check_pipelines(self.results)

    def test_remote_code_cannot_be_copied_into_the_caller(self):
        native = self.results["list"]["default"]["native"]
        item = native["objects"].pop("Helper.step")
        del native["cache"][item[0]]
        with self.assertRaisesRegex(ValueError, "retain its external entry"):
            driver.check_pipelines(self.results)


class DriverComparison(unittest.TestCase):
    def setUp(self):
        self.inputs = driver.fixtures(driver.sources(Path(__file__).resolve().parents[2]))
        self.probe = self.inputs["probe"]
        dynamic = driver.variant(self.probe, "variable")
        self.ordinary = build(dynamic, True)
        self.control = build(dynamic, False)
        self.long = build([driver.MAIN.replace("work 64", "work 16384"), *dynamic[1:]], True)
        self.shared = build([driver.SHARED, *dynamic[1:]], True)
        self.shared["output"] = "106\n"
        stats = {"domain": "fai-object-storage-v1", "baselineLiveObjects": 0, "baselineLiveBytes": 0,
                 "finalLiveObjects": 0, "finalLiveBytes": 0, "peakLiveBytes": 120, "peakLiveObjects": 2,
                 "peakBackingBytes": 65536}
        self.ordinary["counters"] = {**stats, "allocations": 4}
        self.long["counters"] = {**stats, "allocations": 4}
        self.control["counters"] = {**stats, "allocations": 67}

    def verify(self):
        report = {"default": {"variable": self.ordinary}, "no-tokens": self.control,
                  "long": self.long, "shared": self.shared}
        return driver.costs(report, self.probe)

    def test_the_actual_driver_sources_are_used(self):
        self.assertIn("Constants.zero", self.probe[1])
        self.assertIn("Helper.sink a", self.probe[2])
        self.assertIn("Array.withCapacity 16", self.inputs["worker"][0])
        self.assertIn("let lt = (<)", self.inputs["operator"][0])
        self.assertEqual(driver.variant(self.probe, "restored"), self.probe)

    def test_only_the_first_carried_owner_needs_a_copy(self):
        self.assertEqual(self.verify()[0], [4, 67, 4])

    def test_each_additional_iteration_must_reuse_one_cell(self):
        self.control["counters"]["allocations"] -= 1
        with self.assertRaisesRegex(ValueError, "allocation cost"):
            self.verify()

    def test_growth_of_live_bytes_is_not_constant_space(self):
        self.long["counters"]["peakLiveBytes"] += 1
        with self.assertRaisesRegex(ValueError, "storage grew"):
            self.verify()

    def test_the_original_alias_must_still_hold_its_independent_value(self):
        self.shared["output"] = "6\n"
        with self.assertRaisesRegex(ValueError, "caller"):
            self.verify()

    def test_a_long_run_needs_the_same_caller_object(self):
        self.long["objects"][cold.PROBE] = self.control["objects"][cold.PROBE]
        self.long["cache"] = self.control["cache"]
        with self.assertRaisesRegex(ValueError, "caller|cache"):
            self.verify()

    def test_a_leaking_run_cannot_establish_an_allocation_saving(self):
        self.ordinary["counters"]["finalLiveObjects"] = 1
        with self.assertRaisesRegex(ValueError, "unbalanced"):
            self.verify()


class DiskCache(unittest.TestCase):
    def setUp(self):
        self.data = ["module Main", "module Helper", "module Probe"]
        self.original = build(self.data)
        self.prior = self.original["cache"]
        self.after = warm(self.original, self.original)

    def verify(self):
        return cold.checked(self.after, self.data, self.prior)

    def test_a_new_process_observes_four_hits(self):
        self.assertEqual(cold.checked(self.original, self.data, {}), [0, 4])
        self.assertEqual(self.verify(), [4, 0])

    def test_the_key_must_have_been_on_disk(self):
        self.prior = {}
        with self.assertRaisesRegex(ValueError, "disk hit"):
            self.verify()

    def test_a_different_input_cannot_supply_the_reply(self):
        self.data[1] += "\nlet hidden = 0"
        with self.assertRaisesRegex(Difference, "cold build inputs"):
            self.verify()

    def test_preserve_the_fresh_caller_bytes(self):
        self.after["objects"][cold.PROBE][3] += "ff"
        with self.assertRaisesRegex(ValueError, "caller bytes"):
            self.verify()

    def test_the_header_authenticates_the_key(self):
        entry = self.after["objects"][cold.PROBE]
        key = entry[0] = "a" * 64
        self.after["cache"][key] = hashlib.sha256(bytes.fromhex(entry[3])).hexdigest()
        entry[2] = False
        with self.assertRaisesRegex(ValueError, "caller bytes"):
            self.verify()

    def test_missing_cache_entry(self):
        del self.after["cache"][self.after["objects"]["Main.main"][0]]
        with self.assertRaisesRegex(ValueError, "incomplete"):
            self.verify()

    def test_repeated_source_still_requires_all_original_queries(self):
        with self.assertRaisesRegex(Difference, "cold build queries"):
            cold.validate(cold.ORDINARY, [{"name": "prog1", "kind": "coldBuild"}], [])


class ConventionChange(unittest.TestCase):
    def setUp(self):
        after = ["module Main", "module Helper\nlet sink x = if x <= 0 then { a = 0, b = 0 } else sink (x - 1)",
                 "module Probe"]
        before = [after[0], after[1].replace("then { a = 0, b = 0 }", "then zero"), after[2]]
        self.inputs = [{"kind": kind, "name": name, "library": "sdk", "query": True,
                        "files": list(zip(("Main.fai", "Helper.fai", "Probe.fai"), data, strict=True)),
                        "expected": True if name == "probe" else "3\n"}
                       for (kind, name), data in zip(cold.REUSE, [before, after, after, after], strict=True)]
        original = build(before)
        self.first = build(cold.transition(after, False))
        self.clean = build(cold.transition(after, True), token=True)
        self.warm = warm(self.first, self.clean)
        self.trials = [self.first, self.warm, self.clean]
        self.proof = [
            {"evidence": {"answer": "3\n", "build": original}},
            {"evidence": {"answer": "3\n", "build": warm(original, build(after))}},
            {"evidence": {"answer": True, "fresh": build(after), "transition": self.trials}},
            {"evidence": {"answer": "3\n", "build": build(after)}},
        ]

    def verify(self):
        cold.validate(cold.ADDING, self.inputs, self.proof)

    def test_real_token_change_in_addition_to_the_folded_initializer(self):
        self.verify()

    def test_the_wrong_argument_convention_fails_despite_identical_output(self):
        self.warm["objects"][cold.PROBE] = deepcopy(self.first["objects"][cold.PROBE])
        self.warm["objects"][cold.PROBE][2] = True
        del self.warm["cache"][self.clean["objects"][cold.PROBE][0]]
        with self.assertRaisesRegex(ValueError, "callee convention"):
            self.verify()

    def test_the_clean_comparison_cannot_share_the_active_cache(self):
        self.trials[-1] = self.warm
        with self.assertRaisesRegex(ValueError, "disk hit"):
            self.verify()

    def test_original_edit_direction_is_checked(self):
        self.inputs[0]["files"] = self.inputs[1]["files"]
        self.proof[0]["evidence"]["build"]["inputs"] = self.proof[-1]["evidence"]["build"]["inputs"]
        with self.assertRaisesRegex(ValueError, "original callee reuse edit"):
            self.verify()
