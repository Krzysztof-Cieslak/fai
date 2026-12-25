"""The timing compiler and the allocation runtime have separate verified identities."""

from copy import deepcopy
import json
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import performance_build as build


class DiagnosticSdkTests(unittest.TestCase):
    def setUp(self):
        self.normal = {"archive": "libfai_runtime.a", "allocationCounters": False,
                       "compiler": {"debugAssertions": False, "profile": "release",
                                    "sourceId": "source", "toolBuildId": "host"},
                       "nativeFlags": ["-lm", "-lc"],
                       "files": {build.ARCHIVE: "normal", "std/core/Prelude.fai": "p",
                                 "runtime-abi.json": "layout"}}
        self.measured = deepcopy(self.normal)
        self.measured["allocationCounters"] = True
        self.measured["compiler"]["toolBuildId"] = "instrumented"
        self.measured["files"][build.ARCHIVE] = "measured"

    def test_only_the_archive_and_its_exporter_change(self):
        build.compare_sdks(self.normal, self.measured)

    def test_cannot_use_the_same_runtime_for_both_roles(self):
        self.measured["files"][build.ARCHIVE] = "normal"
        with self.assertRaisesRegex(ValueError, "measured archive"):
            build.compare_sdks(self.normal, self.measured)

    def test_cannot_measure_footprint_with_counters(self):
        self.normal["allocationCounters"] = True
        with self.assertRaisesRegex(ValueError, "separate allocation"):
            build.compare_sdks(self.normal, self.measured)

    def test_cannot_collect_allocation_evidence_in_debug_mode(self):
        self.measured["compiler"]["debugAssertions"] = True
        with self.assertRaisesRegex(ValueError, "different SDK"):
            build.compare_sdks(self.normal, self.measured)

    def test_a_changed_standard_source_prevents_pairing(self):
        self.measured["files"]["std/core/Prelude.fai"] = "q"
        with self.assertRaisesRegex(ValueError, "different SDK"):
            build.compare_sdks(self.normal, self.measured)

    def test_different_native_link_order_prevents_pairing(self):
        self.measured["nativeFlags"].reverse()
        with self.assertRaisesRegex(ValueError, "different SDK"):
            build.compare_sdks(self.normal, self.measured)


class ObservationTests(unittest.TestCase):
    def setUp(self):
        self.stats = {"domain": "fai-object-storage-v1", "baselineLiveBytes": 64, "finalLiveBytes": 64,
                      "baselineLiveObjects": 1, "finalLiveObjects": 1}

    def observe(self, stdout=b"42\n", copies=1):
        stderr = (b"fai-allocation-stats: " + json.dumps(self.stats).encode() + b"\n") * copies
        result = subprocess.CompletedProcess([], 0, stdout, stderr)
        with patch.object(build.subprocess, "run", return_value=result):
            return build.observe("program", 5, 42)

    def test_allow_an_unchanged_argument_baseline(self):
        self.assertEqual(self.observe(), self.stats)

    def test_reject_retained_owners(self):
        self.stats["finalLiveObjects"] += 1
        with self.assertRaisesRegex(ValueError, "unbalanced"):
            self.observe()

    def test_reject_wrong_answer(self):
        with self.assertRaisesRegex(ValueError, "incorrect answer"):
            self.observe(b"43\n")

    def test_reject_multiple_windows(self):
        with self.assertRaises(ValueError):
            self.observe(copies=2)

    def test_reject_missing_window(self):
        with self.assertRaises(ValueError):
            self.observe(copies=0)
