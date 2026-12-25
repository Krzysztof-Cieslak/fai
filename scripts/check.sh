#!/usr/bin/env sh
# Run the same gates CI enforces, in the same order. Run before pushing.
#
# The pinned toolchain (rust-toolchain.toml) is selected automatically by rustup.
set -eu

echo "== rustfmt =="
cargo fmt --all -- --check

echo "== clippy =="
python3 scripts/compiler.py check-graph
cargo clippy --all-targets --locked -- -D warnings

echo "== self-hosted compiler =="
export FAI_BUILD_PROFILE=ci
FAI_BOOTSTRAP_TEST_CLIENT=$(python3 scripts/compiler.py ensure --profile ci)
export FAI_BOOTSTRAP_TEST_CLIENT
python3 scripts/compiler_tests.py
python3 scripts/benchmark.py --test
if [ "$(uname -s)" = Linux ]; then
  python3 scripts/benchmark.py --integration
fi

echo "== test =="
# CI runs the suite with cargo-nextest (readable summaries) plus doctests
# separately. Mirror that when nextest is installed; otherwise fall back so this
# script works on a stock toolchain.
if command -v cargo-nextest >/dev/null 2>&1; then
  cargo nextest run --locked --cargo-profile ci
  cargo test --locked --profile ci --doc
  echo "== nextest lane partition =="
  # CI runs the unit and property tests in separate parallel lanes; assert they
  # still partition the suite (reuses the build above).
  ./scripts/check-nextest-partition.sh ci
else
  echo "(cargo-nextest not installed; using 'cargo test'. Install: https://nexte.st)"
  cargo test --locked --profile ci
fi

echo "All checks passed."
