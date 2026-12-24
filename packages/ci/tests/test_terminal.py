"""A terminal fixture must observe the requested frame before sending its exit key."""

import os
from pathlib import Path
import sys
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "fixtures"))
if os.name != "nt":
    import tui_terminal


@unittest.skipIf(os.name == "nt", "Unix PTY fixtures")
class TerminalTests(unittest.TestCase):
    def test_slow_child_finishes_before_ctrl_c(self):
        frames = [b"\x1b[?1049hProcess task runner", b"running", b"comp\x1b[0;39;49mleted"]
        written = []
        elapsed = 0
        child = Mock(returncode=None)
        child.poll.side_effect = lambda: child.returncode

        def read(_):
            nonlocal elapsed
            elapsed += 2
            return frames.pop(0)

        def write(_, keys):
            written.append((keys, elapsed))
            if keys == b"\x03":
                child.returncode = 0
                frames[:] = [b"\x1b[?1049l\x1b[?25hTUI terminal modes restored"]

        self.enterContext(patch.object(tui_terminal.pty, "openpty", return_value=(7, 8)))
        self.enterContext(patch.object(tui_terminal.fcntl, "ioctl"))
        self.enterContext(patch.object(tui_terminal.subprocess, "Popen", return_value=child))
        self.enterContext(patch.object(tui_terminal.os, "killpg"))
        self.enterContext(patch.object(tui_terminal.os, "close"))
        self.enterContext(patch.object(tui_terminal.os, "write", side_effect=write))
        self.enterContext(patch.object(tui_terminal.time, "monotonic", side_effect=lambda: elapsed))
        self.enterContext(patch.object(tui_terminal.select, "select", side_effect=lambda *_: (frames, [], [])))
        self.enterContext(patch.object(tui_terminal, "read_pty", side_effect=read))
        tui_terminal.exercise(["task"], b"Process task runner", b"\r", b"\x03", expected=b"completed")
        self.assertEqual(written, [(b"\r", 2), (b"\x03", 6)])
