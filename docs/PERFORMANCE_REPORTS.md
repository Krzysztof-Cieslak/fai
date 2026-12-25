# Generated performance trackers

Three durable issues report the current validated checkpoint:

- **[Perceus memory guarantees and allocation evidence](https://github.com/Krzysztof-Cieslak/fai/issues/745):** source-identical Fai
  controls, reference-count/space guards, live objects and allocator backing.
- **[Memory footprint](https://github.com/Krzysztof-Cieslak/fai/issues/746):** isolated Fai/Rust/OCaml executables, raw peak RSS,
  repetition counts and same-executable floors.
- **[Runtime performance](https://github.com/Krzysztof-Cieslak/fai/issues/747):** warm AOT algorithm comparisons, library workloads,
  and separate end-to-end medians.

The issue bodies contain one current snapshot. Previous snapshots live in
versioned evidence archives linked from refresh comments. Concrete bugs and
implementation proposals remain ordinary issues linked from the trackers.

Here, **current** means the latest published measurement checkpoint.
Read each report's **Measured** date
and **Source** commit before citing its results. Later releases do not inherit
those measurements; release-specific performance claims need a checkpoint of the
corresponding source and build configuration.

## Run a fresh main checkpoint

Use a clean `main` checkout on Linux x86-64 with the
[compiler build prerequisites](DEVELOPMENT.md#building-the-self-hosted-compiler),
`taskset` and OCaml 5.5.1 built with Flambda. For example:

```sh
opam switch create fai-bench-5.5.1 ocaml-variants.5.5.1+options ocaml-option-flambda
python3 scripts/compiler.py fetch-producer
python3 scripts/performance.py run --ocaml "$(opam var --switch=fai-bench-5.5.1 bin)/ocamlopt"
```

Alternatively dispatch the manual [Benchmarks workflow](../.github/workflows/bench.yml)
on `main` with `comparison=true`. It requires the exact dispatch revision
and uploads the checkpoint for review. It has read-only permissions and
leaves issue bodies and releases untouched.

The runner fetches `origin/main` once, resolves its immutable commit, and creates
a detached measurement worktree. Compiler builds, fixtures and peers all come
from that worktree. Moving `main` during a run does not change its inputs.
The report generator must therefore already be merged before this command is used.

The complete run includes:

1. Three warm-AOT passes of 21 paired run/floor observations at both registered
   sizes, plus the matched supplemental components.
2. Three end-to-end passes with at least 100 observations per language/workload.
3. Independent memory-size curves and 1/16 complete invocations, using five fresh
   processes per side and mode. Each process is observed before the workload and
   after its result is consumed, with current and peak RSS kept distinct.
4. Optimized, source-identical allocation controls for unique and shared list
   rebuilding, sequence fusion and Float aggregate spreading.
5. The full [Fai ownership suite](../compiler/perceus/README.md) and native
   [storage tests](../crates/fai-runtime/tests/storage_retention.rs).

Builds and measurements run serially. `scripts/performance_build.py` builds a
counter-free, self-hosted release compiler from the pinned producer and checks
generation 3 against generation 2. The [benchmark harness](../benchmarks/)
calls its `bin/fai` to build the Fai peers before sampling. Allocation experiments
use the same compiler and adapter, with a separate `allocation-stats` runtime
archive. Their SDK must have identical standard sources, ABI and ordered linker
flags. This private SDK never enters a release or the installation cache.
The assertion-enabled `ci` kit builds and tests the ownership programs.
The three build receipts and their exact tools remain under `tools/`.
The Fai runner also saves the [pinned reference sources](../benchmarks/peers/rust.json)
under `tools/comparison`. Use a checkout with that commit available. Each
comparison checks the source digests before compiling the Rust peer. The
runner records the source revision and Cargo profile in its compiler metadata.
Measured executables are copied into the snapshot and losslessly compressed
after use. Identical compressed images share disk storage through hard links when
available. The runner removes only its own disposable build directory and can
release duplicate Cargo images after retaining the executable copies.

The default destination is `target/performance/<timestamp>-<revision>`; choose
another with `--output`. Linux and `taskset` are required for the complete RSS
matrix. `--cpu` selects an allowed CPU; the chosen CPU, host, toolchains and
relevant environment are recorded. Host load, memory, CPU accounting and available
frequency/governor observations bracket each suite, without correcting or filtering
its timings. The configured OCaml version and Flambda are checked before measurement.

## Resume and render

```sh
python scripts/performance.py resume path/to/snapshot
python scripts/performance.py render path/to/snapshot
```

Resumption keeps the same revision, host configuration, compiler configuration
and measurement settings. Completed steps are retained; failed step output is
archived before that step is repeated. A failure cannot turn an absent result
into zero. Fully completed snapshots are immutable once published.

The retained `bin/performance-report` is the same Fai program that runs
the comparisons. Its [validator](../benchmarks/src/BenchEvidence.fai) and
`bench-summary` share parsing and comparison eligibility. It verifies:

- Stored SHA-256 and logical BLAKE3 identities, including compressed artifacts.
- The complete source-reviewed workload matrix and all three peers.
- Source, compiler and executable-set agreement within each comparison, including
  each peer's source and Rust/OCaml compiler metadata.
- Pass/sample counts and measured floors.
- Untimed boundary-input answers, tied to the exact warm-worker executable hashes.
- Instrumentation boundaries, allocation accounting domains, and final live
  storage matching the retained harness baseline.
- Complete Fai test events matched to their declaration sites and unfiltered
  native storage test results.

Snapshot schema 3 ties every Fai peer to the complete self-hosted kit, checks
the allocation runtime identity and control instructions, and records the Fai
compiler identity in exported report data. It retains the versioned memory input
catalog and requires
`MEMSTAT3` observations (`isolated-memory-v3`) with paired before/after current
RSS as well as peaks. Render an older completed snapshot with its retained
validator. To resume a partial historical run, use its original source revision.
The [archive](https://github.com/Krzysztof-Cieslak/fai-old) retains the earlier
tools, compiler sources and build instructions.

After validation, `performance-report export SNAPSHOT OUTPUT` writes versioned
`report-data.json` and normalized `results.json`. The standalone Python package
`scripts/performance_report/` formats the three Markdown files from that data.
Ratios, omission reasons and statistics are computed in Fai; names, units,
wording and layout are Python presentation. Rendering the same data and evidence
URL is deterministic. `python3 scripts/benchmark.py bench-summary [INPUT] [JSON_OUT]`
reads captured output or stdin. It appends a best-effort Markdown summary
to `$GITHUB_STEP_SUMMARY` when set and otherwise prints to stdout. Only
the strict `export` command validates a complete snapshot.

Each workload's `validation.json` retains raw answers for its predeclared input
window; these run in separate processes before timed workers start. The catalog
records algorithm/materialization contracts and per-pair implementation notes.
Changing those contracts requires a new workload version and a fresh measurement;
an updated renderer cannot promote historical observations into the revised set.

A presentation-only preview needs Python alone:

```sh
python scripts/performance_report path/to/report-data.json /tmp/report-preview
python -m unittest discover -s scripts/performance_report/tests -v
```

The two renderer fixtures cover complete reports and omitted comparisons.
Formatting-only edits use Python-only CI and leave the compiler fingerprint
unchanged. Evidence/calculation changes retain their Rust checks.

`performance.py render` and `publish` revalidate with the retained exporter and
use the current Python presentation. An older snapshot can select a compatible
exporter with `--validator PATH --validator-revision FULL_SHA`; that fingerprinted
override is retained for subsequent refreshes. `render-info.json` records the
snapshot/data hashes, validator identity, Python version and presentation source
identity. Publication archives a new presentation revision while retaining the
original measurement manifest and executable. Earlier reports stay reproducible.

## Publish and migrate

```sh
python scripts/performance.py publish path/to/snapshot

# Initial setup, from a feature branch when recording issue IDs:
python scripts/performance.py publish path/to/snapshot \
  --create --migrate --record-ids
```

`scripts/performance-trackers.json` owns issue IDs, measurement settings, notes and
the explicit retirement list. Default titles live with the Python presentation;
a configuration can override them. The publisher can discover an existing tracker by
its unique generated marker; `--create` permits initial creation. It archives raw
logs, normalized data, source/build provenance and prior issue bodies in a
versioned gist. Full compressed executable bytes remain in the local snapshot;
their identities are included in the published manifest. `archivePublic` controls
the gist visibility.
Empty or whitespace-only logs are retained exactly in `blank-files.json`, since
GitHub rejects them as individual gist files.

Each issue body is replaced, then fetched again and verified. A short refresh
comment links the immutable evidence revision. Repeating publication is
idempotent; interrupted publication resumes from `publication.json`.
`--record-ids` updates the selected configuration file so the IDs can be committed.

`--migrate` closes only the explicitly configured superseded trackers, after all
three replacement bodies have been verified. Closing comments link the new
trackers and preserve the distinction between consolidating tracking and fixing
every performance gap. Already-closed issues remain closed; concrete work items
are not part of the retirement list.

## Interpretation

The runtime report has independent **Shared algorithms** and **Standard-library
workloads** sections, each with its own coverage, running-time measurements and
complete-process table. Shared-algorithm ratios require reviewed contracts and
overhead qualification. Their summary shows arithmetic and geometric means plus
nearest-rank p90 across included, unrounded case ratios. Library workloads retain
absolute timings and overhead measurements in the details; their native-library and
representation choices are described explicitly. End-to-end medians retain their
startup/shutdown scope and do not enter warm aggregates. Supplemental matched
components have an expandable section and contribute no main-summary weight.

The memory report uses the same two categories. Each owns its summary statistics,
paired coverage, peak-RSS table, post-workload residency table and input axes.
There is no blended all-case average: application ratios contribute only to the
application summary, and kernel ratios only to the kernel summary. Every
workload/input/repetition case within a category has equal weight; workloads with
more declared cases therefore receive more weight. P90 describes the distribution
of case ratios, not a percentile of individual RSS samples. These are descriptive
process-footprint summaries, not compiler-memory win counts.

The display labels correspond to the stable machine-readable `matched-kernel`
and `application` tags. Each section explains its scope once. Main tables omit
classification/status columns and use explicit **Time vs Rust/OCaml** or
**Memory vs Rust/OCaml** headings. A short note explains any omitted time ratios;
the paired overhead observations live in expandable details. The 10% overhead
exclusion applies only to timing. Both memory categories retain total-RSS ratios
when their pairs have compatible, uninstrumented observations and enough samples.
An unavailable third peer cannot suppress a valid pair.

The initial view shows readable benchmark names linked to source, grouped input
numbers and human-sized time/memory units. Its overview consistently selects the
largest registered input per benchmark; memory additionally selects the lowest
registered repetition count (one invocation in the current matrix). **Summary
statistics still cover all declared inputs and repetitions.** Expandable tables
retain every case, timing overhead, complete-process measurements, before/after
RSS, input definitions and reproducibility metadata. Detailed tables use the
source identifiers. Ratios are always calculated from unrounded observations,
independently of the display units. Perceus controls likewise show a largest-input
overview with all inputs and counters in details.

RSS is process footprint, not a common live-heap measure or a compiler-memory
win count. Perceus evidence uses its own Fai object/backing accounting domain.
All allocation controls retain reference counting; disabling reuse does not
disable RC or the runtime's ordinary uniqueness rules.

The memory matrix has separate size curves in
[`workloads.json`](../benchmarks/workloads.json). It includes the application workloads and ten
storage fixtures: Int/Float arrays, shared array snapshots, a linked list, a
complete binary tree, UTF-8 construction, distinct-key maps/sets, materialized
array-adjacency BFS and variable-count Float bodies. Whole-structure consumers
keep storage materialized without per-element optimizer barriers. Each reviewed
contract records the logical shape and remaining representation/policy differences.

The harness reads `/proc/PID/status` in the parent while each child is paused:
after setup and after workload-result consumption. The child stays alive until
the parent finishes observing it. Current RSS after work exposes retained pages;
the high-water mark remains a peak and cannot establish reclamation by itself.
No forced GC, allocator trimming or baseline subtraction changes the natural
language/runtime policy. The issue shows the largest input's before/after values
at each repetition count; every size's paired observations remain in the archive.

The two presentation fixtures live under `scripts/performance_report/tests/`.
Evidence and calculation tests live under
[`benchmarks/tests`](../benchmarks/tests); publisher/retention tests are in
`scripts/tests/test_performance.py` and run without GitHub credentials.
