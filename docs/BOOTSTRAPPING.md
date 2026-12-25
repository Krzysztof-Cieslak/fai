# Bootstrapping the Fai compiler

Build the [compiler and its tools](../compiler/README.md) with the published
Fai installation pinned in [`bootstrap/producer.json`](../bootstrap/producer.json).
All six [release hosts](../scripts/release-targets.json) use the same source
package. An installed kit and a native linker suffice for ordinary Fai compiler
edits. Building a new kit from source also requires Python, Git, the pinned
Rust toolchain and the platform development tools.

## Build from a clean checkout

```sh
python3 scripts/compiler.py fetch-producer
python3 scripts/compiler.py check-graph
export FAI_BUILD_PROFILE=ci
export FAI_BOOTSTRAP_TEST_CLIENT="$(python3 scripts/compiler.py ensure --profile ci)"
"$FAI_BOOTSTRAP_TEST_CLIENT" build-info
python3 scripts/compiler_tests.py
```

See [Development](DEVELOPMENT.md#building-the-self-hosted-compiler) for
Windows setup, offline operation and caches. `fetch-producer` checks the
published release and its component digests without changing the system's
selected compiler. Keep `bin/`, `libexec/`, `sdk/` and `candidate.json`
together. `build-info` reports the source identity and the complete
installation identity, including the compiler, adapter and SDK.

| Generation | Producer | Inputs and purpose |
|---|---|---|
| 0 | Published Fai 0.3.0-alpha | Verified installation for this host |
| 1 | Generation 0 | Current compiler package with the published SDK and adapter |
| 2 | Generation 1 | Current compiler sources, current adapter and SDK; this compiler ships in the kit |
| 3 | Generation 2 | Same inputs and settings as generation 2; verifies reproducibility for releases |

Generation 1 also compiles the [SDK exporter](../compiler/sdk/) with the
current standard sources, runtime archive and native library search paths
reported by Cargo. The linked probe reads the runtime layout, assertion mode
and allocation counters from the archive. Fai selects the required import
libraries in search order and fingerprints the tool sources, build settings
and link inputs. The bootstrap checks every resulting file and verifies
the layout before using the SDK for generation 2.

Keep the sources readable by the pinned producer. Before using new language
features in the compiler itself, publish and qualify a producer that accepts
them. To change the pin, follow [Release qualification](RELEASING.md).

## Where each part runs

- [`compiler/src`](../compiler/src/) owns syntax, formatting, resolution,
  inference, typed IR, optimization, ownership, calling conventions, instruction
  selection, contracts and the incremental query engine. The Fai tooling modules
  provide CLI selection, package policy, reporting and editor operations.
- Generation 2 builds the [public client](../compiler/host/client/) against
  the current SDK. It verifies the installation, serves the daemon and LSP
  protocols, prepares package graphs and supplies immutable workspace snapshots
  to the private compiler. Its [source registry](../compiler/host/client/SourceView.fai)
  assigns standard-library identities only to verified SDK inputs.
- The [Cranelift adapter](../crates/fai-clif-adapter/) verifies low-level
  [instruction batches](../bootstrap/PROTOCOL.md), emits objects and runs
  isolated JIT workers. The [runtime](../crates/fai-runtime/) implements object
  storage, host capabilities and the scheduler. The SDK carries its archive,
  native link inputs, ABI description and authenticated standard sources.
- [`scripts/self_hosted.py`](../scripts/self_hosted.py) assembles and checks
  the installation. `check-graph` accepts exactly those two native crates,
  including their development dependencies and target paths. No checkout of
  another repository is required.
- The [benchmark runner and report validator](../benchmarks/) are ordinary
  Fai programs. Native comparisons retrieve an independent, checksum-pinned
  Rust reference from Git history into a temporary directory. Bootstrapping
  and running the compiler are independent of that reference.

## Verify a change

Use the [development commands](../bootstrap/README.md) to run focused named
tests against an installed compiler or try an edited compiler in a private kit.
Changes to standard sources also require updating `Library.fai` after formatting.
Run the relevant tests for the mechanism being changed:

| Property | Evidence |
|---|---|
| Syntax and semantics | [Named compiler tests](../compiler/tests/), exact diagnostic codes and byte spans, malformed input and recovery |
| Incremental correctness | Compare edits, failed revisions, repairs and retained snapshots with fresh evaluation; verify query execution counts and invalidation boundaries |
| Optimization | [Single-setting controls](../compiler/tests/OptimizationControlTests.fai), emitted instructions, strict evaluation, traps and effect order |
| Ownership | Check both valid and deliberately malformed schedules, including transfers on each branch and back-edge |
| Space | [Fai ownership tests](../compiler/perceus/README.md) and [native retention tests](../crates/fai-runtime/tests/storage_retention.rs) for live and backing storage |
| Test sensitivity | [Named fault probes](../bootstrap/README.md#checking-which-faults-the-tests-detect) must fail at the intended assertion twice and recover after repair |
| Performance | [Compiler edits and native workloads](BENCHMARK.md); measure elapsed time separately from deterministic work and storage checks |

Linux x86-64 also supports `python3 scripts/compiler_tests.py --controls`.
The private compiler exposes the switches needed for these checks; production
commands use the normal optimization settings.

## Reproducibility and recovery

From a clean commit run the [isolated Linux rebuild](../bootstrap/README.md#compiler-self-build)
or [native qualification](../bootstrap/README.md#native-client-qualification).
Compare generations 2 and 3 with fresh output directories and caches. Check
typed and ownership IR, representations, instructions, objects and linked
executables. The isolated Linux check also traces the linker inputs and verifies
that deliberate edits change the expected compiler behavior. Keep a failed
comparison for inspection. An unexplained difference blocks qualification.

A reproducible compiler can reproduce an error. Run the correctness tests as
well. The [build-only Release workflow](RELEASING.md) checks all six targets,
relocates the assembled kits and exercises installation and recovery. It creates
no release or tag. Use the previous verified installation to recover from a
broken edit; its daemon and object caches have their own identity.

## Historical sources

[fai-old](https://github.com/Krzysztof-Cieslak/fai-old) preserves the Rust
compiler, original tags, [comparison tools](https://github.com/Krzysztof-Cieslak/fai-old/tree/0075b33b5725de679e6591b7d5aba711d0ebabf8/bootstrap)
and [qualification history](https://github.com/Krzysztof-Cieslak/fai-old/blob/0251d3f4a7010ca4dd35611c7898a506656c0069/docs/BOOTSTRAPPING.md).
Published compiler binaries and package tags remain in `fai`. The
[0.2.0 manifest](../bootstrap/releases/0.2.0.json) is a compatibility fixture
for installation and rollback.
