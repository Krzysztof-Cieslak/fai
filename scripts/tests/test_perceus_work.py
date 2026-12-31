"""Check attribution of native operations in persistent collection histories."""

from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import perceus_work as work


class HistoryWork(unittest.TestCase):
    def test_recursive_contexts_count_once_through_wrappers(self):
        name = "Deque.carryBlocks"
        prefix = work.symbol(name)
        data = (f"summary: 123\ncfn={prefix}value\ncalls=9 0\n"
                f"cfn={prefix}vvvvv_v\ncalls=3 0\ncfn={prefix}vvvvv_v'2\ncalls=6 0\n"
                "cfn=other\ncalls=50 0\ntotals: 123\n")
        self.assertEqual(work.calls(data, [name]), {name: 9})

    def test_missing_end_cannot_be_read_as_zero_work(self):
        with self.assertRaisesRegex(ValueError, "incomplete"):
            work.calls("summary: 50\n", ["Deque.borrowBlocks"])

    def test_unattributed_call_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "missing call target"):
            work.calls("summary: 50\ncalls=3 0\ntotals: 50\n", ["Deque.borrowBlocks"])

    def test_ten_carries_at_the_boundary(self):
        self.assertEqual(work.carries(4093) - work.carries(4092), 10)

    def test_sixty_four_successive_pushes_cross_sixty_seven_levels(self):
        self.assertEqual(work.carries(4092 + 64) - work.carries(4092), 67)
