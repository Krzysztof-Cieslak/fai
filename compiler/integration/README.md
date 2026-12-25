# Installed compiler scenarios

Run `python3 scripts/host_tools.py client --fai /path/to/bin/fai --integration`
to exercise the public command and editor interfaces. Each named Fai test starts
with its own temporary workspace and the verified installed compiler. The
integration suites do not require a checkout of a previous compiler.

The input files, requests and expected replies in `fixtures/` preserve the
command and editor scenarios exercised against the preceding client. Add cases
to the corresponding named suite and JSON object together. Review changes to
diagnostic locations, rendered text, source files and protocol fields directly.

- `EditorReplay` sends byte-framed LSP messages through a child process.
  `$workspace` expands to the test's file URI. Completion file IDs are private
  to a compiler session; results compare the name and type information.
  Separate interactive checks exercise file watching, standard library
  navigation, unsaved edits and background package restoration.
- `CommandReplay` runs the command in the fixture's project and, for native
  builds, executes the resulting binary. It checks that input sources remain
  intact. Summary durations vary; JSON results require nonnegative integer
  milliseconds. The temporary directory fixture verifies deletion before
  replacing its name with `$temporary`.
- The independent `scripts/tests/client_*.py` programs cover duplex pipes,
  daemon shutdown and restart, native C libraries, XML parsing, linked
  programs and local Git repositories.
