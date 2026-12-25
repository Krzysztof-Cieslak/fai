# Checking the private compiler against Fai 0.2.0

This is a historical audit. Run the commands below in the
[comparison checkout](https://github.com/Krzysztof-Cieslak/fai/tree/0075b33b5725de679e6591b7d5aba711d0ebabf8).
For current builds, see [Compiler development tools](README.md).

The [pinned compiler](seed.toml) and [published Fai 0.2.0](https://github.com/Krzysztof-Cieslak/fai/releases/tag/v0.2.0)
are independent Rust producers. The release is also a reference client. The
private `bin/fai` installation includes a Fai compiler, its low-level adapter
and its own runtime SDK. It has a separate build identity and cache.

## Source audit

The seed is `41a02ceef724e5aa2db37b5e93b4e4281dd235dc`. The annotated tag
`v0.2.0` resolves to `0917a19969d170b8a7b9fdc8ed890148e24b3d56`.
The range contains **54 commits touching 287 distinct paths**, including
the old name of a renamed driver. The net diff contains 286 paths.
`bootstrap_release.py` records the paths for every commit, with renames
expanded, and checks their combined SHA-256 before accepting the result.

```sh
git log --no-renames --name-only --format=commit:%H 41a02cee..0917a199
git diff 41a02cee 0917a199 -- crates/fai-types/src crates/fai-codegen/src crates/fai-runtime/src std
git diff 0917a199 HEAD -- std
```

Five commits in the range changed the existing compiler or runtime source
and their internal tests. The new adapter, SDK exporter and oracle are
bootstrap tools. The remaining paths include the private compiler, packages,
samples, documentation, CI and release metadata.

| Change | How it reaches a Fai-built program | Checks |
|---|---|---|
| `0415bb22` — forwarded effects in local and expression types | Fai retains one effect variable across the declared callback, its local alias and the application. | `InferenceEditTests` inspects all three types, then edits and reverts the annotation. The original local type assertion receives the Fai reply. |
| `8d7dda9a` — transfer of uniquely owned buffers | The shared SDK runtime moves independent local owners through channels and publishes shared graphs. | `RuntimeTransfer` sends raw bytes, retained aliases, a view, boxed numbers and nested data. `perceus_storage` also checks the original slab and mapping lifetimes. |
| `c1b4998e` — scheduling of the channel tests | This change orders the test setup. | The transfer fixture queues the message before starting the receiver. It also tests closed-channel discard. |
| `13114857` — structural kind dispatch | The SDK supplies structural comparison, equality and hashing for boxed values. | Lookups use equal keys built from different representations, distinguish signed zeros and preserve full-width integers across tasks. |
| `6e385733` — scheduled unary application | `NativeOps.apply` passes one owned word to `fai_apply_one`. Multiple arguments use `fai_apply_n`. | The two original instruction predicates, `NativeCallTests`, captured callbacks across suspension, partial calls and direct native execution cover both conventions. |

The release and the private SDK contain 50 standard modules. Forty-nine are
byte-identical. In `Http.fai`, five private pooled readers admit `Concurrency`
on their transport because accessing a scoped connection takes a read gate.
The comment changed with them. All 50 public declarations in the module are
unchanged. The comparison pins both complete file digests. The Rust runtime
continues to provide allocation, reference counts, task publication and the
host primitives. Runtime unit tests remain tests of that shared implementation.

## Reproduction

Use a clean checkout with the seed and release commits in its history. First
build the [native installation](https://github.com/Krzysztof-Cieslak/fai/blob/0075b33b5725de679e6591b7d5aba711d0ebabf8/bootstrap/README.md#native-client-qualification). Keep
the same Rust toolchain, profile, SDK and linker. On Linux x86-64, with a
GitHub CLI supporting `release verify`:

```sh
mkdir -p target/released-0.2.0
gh release verify v0.2.0
gh release download v0.2.0 -D target/released-0.2.0 \
  -p release.json -p fai-0.2.0-x86_64-unknown-linux-gnu.tar.gz
gh release verify-asset v0.2.0 target/released-0.2.0/release.json
gh release verify-asset v0.2.0 target/released-0.2.0/fai-0.2.0-x86_64-unknown-linux-gnu.tar.gz
tar -xzf target/released-0.2.0/fai-0.2.0-x86_64-unknown-linux-gnu.tar.gz \
  -C target/released-0.2.0 bin/fai
python3 -B scripts/bootstrap_release.py target/released-0.2.0/release.json \
  target/released-0.2.0/bin/fai "target/bootstrap/native/RUN/relocated candidate"
```

Replace `RUN` with the directory printed by `bootstrap_portable.py`. The
comparison verifies the release manifest and the executable digest before
running the binary. The Linux artifacts used for the audit have these SHA-256s:

| File | SHA-256 |
|---|---|
| `release.json` | `e4b43055edd3f0f453e224e5f5fa46a2bb94afad105f167ecdf0693e820760a0` |
| `fai-0.2.0-x86_64-unknown-linux-gnu.tar.gz` | `ae4433d39f032744b572e2aeb0a8748d7cd12be6c22a2cfaad98fee05c70e5f3` |
| `bin/fai` | `0872acf136071bacf4e42998b29f22b48232e8bd0f01560b8431b344b89e3470` |

The release builds the first compiler. That compiler builds the second,
which builds the third. The pinned seed separately builds a first compiler
and its self-built successor. The three self-builds must agree on all linked
definitions, type and ownership snapshots, instructions, object bytes and
executable bytes. Each uses fresh output and cache directories. The comparison
also exercises a relocated installation made from the new third generation.
`target/bootstrap/release-comparison/run-*/report.json` identifies both
producers, the exact source, installation, SDK, generation reports and
comparison results. `history.json` contains the audited revision inventory.

## Independent answers

The [transfer fixture](fixtures/compatibility/RuntimeTransfer.fai) and
malformed editor inputs compare replies from both clients. The
[higher-order integer fixture](fixtures/compatibility/HigherOrderNumbers.fai)
uses independent expected results. Invoke it with `unary partial binary unknown`
after `--` for `run`, or as four ordinary arguments to the native executable.
With one or two workers the correct output is `ok:ok:ok:wrong`. The last
argument is a negative control. Run each argument separately when examining
the release: on Linux x86-64 the published compiler's unary case aborted in
the JIT and the native process received `SIGSEGV`; the binary case printed
`wrong`. The partial case succeeded. A candidate must pass each mode even
when the release fails.

`RecursiveInferenceTests` separately checks equations such as
`let bad x = [bad x]`. The result would have to be its own list element
type. Fai reports `FAI3002` and publishes no executable definition. It also
requires recursive peers to propagate effects and rejects an undeclared
capability. The release comparison records the complete `check` and
`query symbols` replies for 19 small programs in `comparisons/recursive-equations.json`.
Six control programs agree. In 12 others the release accepts an invalid
recursive equation. In one more it reports only a secondary caller error.
Eighteen symbol replies agree; the remaining one gives different provisional
types for the invalid `let f x = f (x,x)`. These checks use the type rules
as the authority. The private
compiler additionally generalizes certain local functions, aliases and known
partial applications. See [structural comparisons](https://github.com/Krzysztof-Cieslak/fai/blob/0075b33b5725de679e6591b7d5aba711d0ebabf8/bootstrap/README.md#comparing-the-compilers-own-types)
for the exact limits of the compatibility claim.

## Writing code for both compilers

Two small programs distinguish source compatibility from native execution
on Linux x86-64. The pinned seed and the published compiler agree on both.

- [RowCallbacks](fixtures/qualification/RowCallbacks.fai) passes with one
  record layout. Change the second record from `{ a = -9, key = 22 }` to
  `{ key = 22, z = -9 }`. Each saved callback now receives `key` at two
  different offsets. Both Rust producers report seven `FAI3001` errors, one
  at each application to `right`. The Fai compiler accepts the two layouts
  and preserves the output, including a single `once` line. While targeting
  both compilers, put the polymorphic callback at module scope or use a
  common layout.
- The [driver comparison](https://github.com/Krzysztof-Cieslak/fai/blob/0075b33b5725de679e6591b7d5aba711d0ebabf8/scripts/bootstrap_driver.py) uses the original
  `public lt : Int -> Int -> Bool` and `let lt = (<)` example. Both Rust
  producers accept `check` and then report `FAI7001` at `(<)` during `run`
  and `build`. The Fai compiler prints `lt` through JIT and AOT. Writing
  `let lt x y = x < y` produces the same result on all three compilers.

The [wide constructor example](fixtures/qualification/WideFields.fai) is
a control. All three compilers print `same` in both execution modes when
the final bitmap field and the first field beyond it carry different
floating-point values.
