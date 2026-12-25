# Changelog

## [Unreleased]

### Added

- The Fai benchmark runner measures native and JIT programs, warm workers,
  process memory, sorting, tree lookup and concurrency. Run it with
  `python3 scripts/benchmark.py SUITE` and `FAI_BENCH_COMPILER` pointing at
  a release installation. Cross-language runs verify a pinned independent
  Rust reference and use the selected OCaml compiler when available. On
  Linux, `python3 scripts/benchmark.py --integration` runs the named JIT,
  AOT and worker-protocol checks against the installed compiler. Sorting
  reference checksums preserve 64-bit sums on large custom inputs.
- `SystemHost.childIds` returns the child process IDs of an open supervised
  session in pipeline order. Custom `SystemHost.System` instances must supply
  the new method. Closed sessions return an empty list.
- Installed command, editor and package regression suites now run as named
  Fai tests. Run the edit-to-test benchmark with `python3 scripts/benchmark.py
  test_loop` and `FAI_BENCH_COMPILER` set to the installed `bin/fai`.
  The benchmark supervises one daemon per workspace, so a Windows client
  exiting cannot stop it. Cold samples include daemon startup. Each sample
  checks the same process identity and rejects local fallback.
- Fai prepares the runtime SDK and checks its source and library identities.
  A linked probe reads the archive's actual layout, assertions and allocation
  counters. Builds can reuse the raw runtime and adapter after Fai edits.
- The installed `fai` client, workspace daemon, language server transport,
  package manager and publication commands are now built from Fai sources.
  The compiler verifies the complete SDK, preserves the existing lock formats
  and uses the same protocol for warm builds, streamed runs and test reports.
  Argument tests check daemon reuse with a multibyte Unix socket path at
  the macOS byte limit.
- Windows JIT images, object caches, link responses and executables now
  retain native separators under verbatim temporary and SDK paths.
  Git receives drive or UNC paths, extensionless build outputs gain `.exe`,
  and relative diagnostic labels use `/` across platforms. Windows daemon
  connections reserve space for a complete write in each direction.
- `fai daemon stop` reaps idle compiler workers before acknowledging shutdown,
  releasing their project directories and temporary files. A worker finishing
  an existing request cannot repopulate the closed pool.
- Closing the language server during project restoration no longer risks
  waiting on an uninitialized metadata cache after cancellation.
- Interactive `fai run --no-daemon` workers share the caller's terminal
  process group. `SystemHost.System` implementations must provide
  `runForeground`, which waits for a child with inherited standard streams.
- `SystemHost.arguments` checks native argument encoding and
  `SystemHost.permissions` reads file modes. `Env.args` now replaces invalid
  native text instead of aborting the program.
- `LocalHost.Local` exposes local byte streams, including Unix-domain sockets,
  Windows named pipes and bounded stdin reads. Pending reads are distinct
  from EOF even on an empty nonblocking pipe. `SystemHost.monotonicNanos`
  measures elapsed time. `Crypto.blake3` hashes binary data.
- Native programs can opt into `SystemHost.System` for process identity,
  normal exit status, forwarding, detached launch, nonblocking advisory
  locks, file permissions and streaming file digests.

### Changed

- Large HTTPS downloads, including `fai toolchain install`, now handle a
  socket read that completes multiple TLS records across the receiver's
  plaintext buffer limit. Buffered bytes retain their order and EOF checks.
- Host and benchmark tests run `fai fmt --check` on the assembled Fai
  programs, including the generated diagnostic catalogue and benchmark assets.
  The CLI reference documents concurrent workspace snapshots, MessagePack
  framing and foreground terminal access with `fai run --no-daemon`.
- The Fai package manager preserves canonical target names across metadata
  commands, platform predicates, lockfiles and vendor snapshots. Abbreviated
  Linux targets and Apple architecture aliases reuse existing graphs.
  Manifest syntax diagnostics retain the full range of unexpected Unicode
  characters, including in unsaved editor documents.
  Large lockfiles, vendor inventories and wide TOML arrays and tables can
  be read without growing the native stack per entry.
  Change reports follow requested target order while lockfiles retain their
  canonical ordering.
  `fai add` and `fai remove` handle dependency subtables, dotted assignments
  and inline tables without changing unrelated fields or comments.
- The Cargo workspace now contains only `fai-runtime` and `fai-clif-adapter`.
  `check-graph` rejects targets outside their owning crate. Use
  `python3 scripts/benchmark.py SUITE` for the former Cargo benchmarks.
  Linux CI prepares the pinned comparison inputs even with a sparse checkout.
- Native test selection now partitions property tests by module path.
  The cross-platform test planner flags exclusions for removed binaries.
- The launcher and version manager are written in Fai. They read existing
  inventories, project pins and installation receipts. Release downloads
  validate every redirect and verify the complete archive before registration.
- Updated the development, testing and benchmark guides for the self-hosted
  compiler and fixed broken links in the native API documentation.
  Historical build instructions are available in `fai-old`.
- The original bootstrap comparisons, test mappings and private list
  experiment now live in the archive. Use `compiler/tests/NativeListTests.fai`
  for list lowering and `scripts/bootstrap_sensitivity.py` for fault coverage.
- The compiler now builds exclusively from Fai sources and the pinned Fai
  installation. The [Rust compiler archive](https://github.com/Krzysztof-Cieslak/fai-old)
  preserves the previous implementation. Use `python3 scripts/compiler.py
  fetch-producer` followed by `python3 scripts/compiler.py ensure --profile ci`
  for a complete development kit. Cargo builds the runtime and Cranelift
  adapter; the optional Rust compiler and its worker entry points are gone.
- The `test_loop` benchmark uses an installed `FAI_BENCH_COMPILER`, exercises
  a package with a shared module and rejects failed or empty test selections.
  Native list emission tests now exercise the compiler directly from Fai source.
- `docs/ERROR_CODES.md` is now maintained directly. Tests check the catalogue
  against compiler emissions and native tooling definitions.
- Compiler fault checks use a reviewed list of named Fai tests and properties.
  A missing implementation edit, changed case kind or duplicate selection fails
  verification before any worker runs.
- `scripts/performance.py run` now builds and verifies the self-hosted compiler
  for a pinned `main` revision. New snapshots record the complete kits, separate
  allocation runtime and named guard results. Use a snapshot's retained exporter
  to render earlier measurements.
- Performance measurements can pair the same release compiler with a separately
  verified, counter-enabled runtime. Ownership checks use the named Fai suites
  and independent runtime tests for allocator retention and task transfer.
- Native workload comparisons build standalone programs with the selected
  self-hosted `FAI_BENCH_COMPILER`. The JIT command benchmark measures a
  complete `fai run` invocation separately from native execution.
- The Fai runner now validates snapshots, computes comparison statistics and
  exports report data. Set `FAI_BENCH_COMPILER` and run
  `python3 scripts/benchmark.py --out performance-report` for a standalone
  exporter. `bench-summary` reads captured timings and emits Markdown and JSON.
- Retired the Rust seed, compiler comparison and replay scripts. Use
  `scripts/compiler.py ensure` to build from the published Fai installation,
  `fai test` for named suites and `scripts/qualify_compiler.py` for rebuilds
  and benchmarks. Fai fault checks read the reviewed case links directly.
  Their filter counts now include inline contracts from compiler dependencies.
  `bootstrap/README.md` links to the historical comparison checkout.
- Removed the old `scripts/compiler.py build-tests` command and standalone
  Rust compiler cache format. Use `scripts/compiler.py ensure --profile ci`
  for a complete installation. CI prepares native test archives separately.
- Intermediate pull requests in native GitHub stacks run lint and affected
  Linux suites. The lowest unmerged PR and the top retain macOS and Windows
  coverage. The top and full reruns include both the immediate diff and all
  changes since `main`, including affected source packages. Run
  `python3 scripts/ci.py merge-point PR_NUMBER` before merging a stack;
  it identifies any intermediate PR that needs a full rerun.
- Retired the two manual compiler qualification workflows used for the alpha.
  Use the Release workflow with `build_only=true` to check all six release
  targets without publishing. Isolated and native checks remain available
  locally through `scripts/qualify_compiler.py`.
- Compiler CI runs native tests, Fai compiler tests and integration fixtures
  concurrently on each host. Fai source edits can reuse the cached native
  tools and pinned bootstrap installation. CI saves the published compiler
  immediately after verifying it. Compiler tests overlap with execution
  checks, and the launcher smoke test reuses the integration build. Unchanged
  native tests can run from cached nextest archives against each new compiler.
  The `ci` profile omits debug symbols and keeps assertions and leak checks.
- The daemon disconnect test holds the running program at a stdin read,
  so a slow CI runner cannot finish the program before shutdown.
- Concurrent builds preserve an identical object already published to the
  shared cache. On Windows the compiler briefly retries a busy file transfer
  without replaying compilation. Damaged entries are still replaced atomically.
- Package changes run in a separate workflow using the published Fai
  0.3.0-alpha release pinned in `packages/ci/compiler.json`. Compiler-only
  edits skip the package matrix. Package jobs check out only `packages/` and
  require all selected JUnit reports. Run package integrations locally with
  `python3 packages/ci/integrations.py PACKAGE`.
- Compiler builds now start from the published Fai 0.3.0-alpha installation
  on all six hosts. Run `python3 scripts/compiler.py fetch-producer` once, or
  point `FAI_BOOTSTRAP_COMPILER` at `bin/fai` in a complete alpha installation
  (`bin/fai.exe` on Windows). Fai 0.2.0 remains the stable release.
- The installed compiler now parses commands, generates help, locates the
  owning workspace and selects execution in Fai. Usage diagnostics and help
  have new wording. Global flags, exit codes, JSON commands and application
  arguments after `run --` keep their existing meanings. An unexpected
  positional argument still reports a usage error before a later `--help`.
- The Fai client builds typed package requests and renders package,
  publication, toolchain and daemon reports. Human package changes show
  source paths and version numbers directly. Machine output keeps its
  existing schema and notices stay on standard error.
- Fai now renders workspace diagnostics, `check`, `fmt` and `build` reports,
  and `test` progress, summaries, JSON and JUnit XML. If the daemon disconnects
  after test submission, the CLI reports `FAI0008`
  and exits with status 3 without running the tests again. A requested
  JUnit report records the lost result as an error.
- Dependency resolution and lock checks now run in Fai. The solver shares
  version and source rules between fresh selections and frozen builds, and
  keeps each root's candidate cache separate. Fai selects update targets
  and reconciles personal pins when the shared graph changes.
- Workspace member and executable selection, target choice and source
  ownership now run in Fai. Consumed packages contribute only their
  library sources. Native directory reads retain symlink containment checks.
- Package templates, inferred dependency aliases and requirements, update
  reports, dependency explanations and release version changes now use Fai.
  Fai also selects publication batches and destinations, checks portability
  and compares public APIs with the prior eligible release.
  `fai add` previews the selected workspace member even when another
  member has a lock graph for the same target.
- A single Fai session now directs each package command from selection to
  reporting. `fai add` and `fai vendor` detect changes to personal overrides
  during preparation and report `FAI0825` before publishing stale metadata.
  Retry after checking the active configuration. `--no-local` continues to
  ignore personal overrides.
- The language server now handles LSP requests, document edits, diagnostic
  publication, background restore generations and UTF-8/UTF-16 positions in
  Fai. Editors continue to use `fai lsp` over standard I/O.
- The daemon runs its handshake, request admission, statistics and idle
  lifetime in Fai. A connection must complete the documented initialization
  handshake before requesting workspace operations.
- `fai query` and the language server share the Fai compiler's document
  index. Repeated requests reuse a workspace view while edits refresh
  affected locations, types, references and contract text. Rename checks
  a temporary copy of the affected sources before returning edits. Local
  navigation reads typed documents directly, avoiding a JSON round trip.
  Repeated editor reads now transfer only changed source files and reuse
  unchanged declarations. A change to package imports refreshes the view
  even if every source file has the same contents. Position lookups on
  long lines use the document's existing Unicode index. Rejected requests
  leave the previous editor snapshot available.
- The language server computes range and on-type formatting edits in Fai.
  Edits respect CR, LF and CRLF line endings and end at the actual document
  boundary when the last line has no terminator.
- Workspace requests and source updates use native path separators, including
  in Windows temporary directories with a verbatim path prefix.

## [0.3.0-alpha] - 2026-12-23

### Highlights

- Fai now compiles itself. The compiler used by `fai fmt`, `check`, `query`,
  `test`, `run`, `build` and the language server is written in Fai. It handles
  incremental queries, type inference, optimization, reference counting and
  instruction selection. The CLI, package manager, daemon and editor host
  still use Rust. The runtime and low-level Cranelift adapter remain native.
- This alpha is opt-in. Fai 0.2.0 remains the stable release and the last
  Rust compiler. Stable 0.3.0 is reserved for the migration of the surrounding
  tools to Fai.

### Upgrading from Fai 0.2

- Use the alpha's own versioned installation script. The 0.2.0 installer
  only understands the earlier archive format. Keep the complete compiler
  directory together when moving it. `fai build-info` reports the hashes of
  the Fai executable, native adapter and runtime SDK under `selfHosted`.
  An invalid installation stops with an error.
- Install both versions side by side. Use `fai +0.3.0-alpha check` in an
  unpinned project or pin the exact version. `fai toolchain default 0.2.0`
  restores the previous default. Upgrading the launcher preserves a newer
  alpha launcher while the stable channel tracks 0.2.0.
- An explicit `fai-version` must admit this prerelease. Use
  `^0.2.0 || 0.3.0-alpha` for a project tested with both. Omitting the
  requirement permits the selected local compiler. All repository packages
  now admit the alpha. Published tags retain their original constraints;
  use 0.2.0 for the published `json` 0.1.1 example.

### Changed

- Generalize eligible local functions, aliases and known partial applications
  across different record layouts. Computed data retains a single type.
  See `samples/LocalRows.fai`. First-class operators such as `(<)` work when
  passed to higher-order functions.
- Keep exported signatures and unaffected editor results cached across
  private edits. Restore source coordinates after comments or source moves,
  keep independent symbols visible around invalid definitions, and report
  operator references and nested capability calls at their use sites.
- Preserve strict evaluation order and last-use cleanup when fusing sequence
  operations, transferring array elements through callbacks and reusing
  uniquely owned records, lists and balanced-tree nodes. Shared values keep
  their original contents.
- Reuse prepared code across large named test suites. Cases still run in
  isolated processes with independent arguments, deadlines and cleanup.
- Bootstrap each host from the verified 0.2.0 executable. Release builds
  compare successive self-builds down to typed and owned IR, native objects
  and executable bytes. CI runs the Fai compiler, ownership and standard
  library suites without compiling the Rust language implementation.
- Run source-package publication checks once on Linux x86-64, retaining
  dependency checks for macOS and Windows. Native PR checks and all six
  compiler release targets stay in place.

### Fixed

- Report an incompatible project's `fai-version` at its manifest value
  (`FAI0809`) before dependency resolution, including on a locked build.
- Shorten Unix daemon socket names when a prerelease version and the
  temporary directory would exceed the platform path limit. The endpoint
  still distinguishes workspaces and compiler builds.
- Use native paths for test worker requests and shared images so Windows
  verbatim temporary directories support staging, replacement and cleanup.
- Reject recursive equations that require infinite types (`FAI3002`), such
  as `let bad x = [bad x]`. Give recursive functions a consistent argument
  and result type, and declare any capability effects reached through peers.
- Check effect bounds through interface method values, aliases and partially
  applied functions. Pooled HTTP readers account for their concurrency gate.
- Preserve full-width integers through higher-order calls, exact Float bits
  through generic comparison and hashing, and all native return registers
  across storage reuse. Integer literals inferred as `Float` now use their
  binary64 representation.
- Report repeated record updates (`FAI3010`) and refutable parameter patterns
  (`FAI4001`). Assign each field once and use `match` for partial patterns.
- Isolate TCP, UDP and regex tests that allocate Fai values so parallel
  runtime tests can check live objects and bytes reliably.

## [0.2.0] - 2026-12-22

### Highlights

- HTTP/1.1 servers now keep connections open across requests and send
  pipelined responses in order. A bounded writer lets handlers make progress
  while earlier responses are being sent.
- Search binary data with `Bytes.find` and `Bytes.findIn`, join chunks with
  `Bytes.concatMany`, split text at the first separator with `String.splitOnce`,
  and read a single decoded query parameter with `Url.queryValue`.
- Native code now allocates fewer temporary objects when working with
  `Result`, closures, byte buffers and streams. The scheduler also reduces
  the cost of passing messages and managing large groups of tasks.
- The compiler avoids exponential memory growth on repeated nested patterns.
  Fixes cover or-pattern bindings, captured local functions, mutual recursion
  and incorrect field reads in `Result` branches.

### Upgrading from Fai 0.1

- Run `fai upgrade` to select the latest stable compiler. Update your project's
  `fai-version` requirement and any exact toolchain pin to permit `0.2.0`.
  For the separately released libraries, use `web` 0.2.0 and the other
  packages' 0.1.1 releases. Run `fai update` to refresh dependency pins.
- **Custom `Net` implementations** must provide `sendMany`. A simple fallback
  calls the existing send function with `Bytes.concatMany chunks`.
- **HTTP servers** can send `Connection: close` to keep one request per
  connection. Handler invocation does not guarantee delivery of the previous
  reply. Use `Http.bodyBytes` or `Http.bodyText` when you need one combined
  request body.
- **Or-patterns** must bind the same names exactly once in each alternative,
  with compatible types. Use `_` or separate arms when the bindings differ.

<details>
<summary>Full list of changes</summary>

### Added
- Allow release preparation to keep explicitly deferred changelog entries
  under `[Unreleased]` across compiler releases.
- Add `Url.queryValue` for the first decoded value of a case-sensitive query
  key, without building all pairs or copying plain keys.
- Add read-only diagnostics for fresh-root locality and publication barriers in
  ownership IR, without changing reference counting or native code generation.
  Extend the diagnostics with bounded helper publication/result summaries and
  representation-aware field provenance.
- Add a standalone published-JSON example with a portable dependency lock,
  executable serialization contract, and README walkthrough.

### Changed
- Pass one argument directly to the runtime for scheduled calls through a
  function value. Captured functions keep their environments until return.
- Reuse the checked runtime kind when comparing or hashing structural keys,
  reducing repeated header reads in generic hash collections.
- Transfer exclusively owned inline buffers and boxed numbers through channels
  without atomic counting, including direct fields of a unique compact message.
  Retained aliases and substring views keep shared publication.
- Pass completed HTTP response chunks directly to the sender or the bounded
  writer for simple keep-alive replies. Admission still counts the full head
  and body, and a failed buffered body sends no prefix.
- Keep immutable text-pair tables built from permanent lists in static
  storage in scheduled code, including constant HTTP headers.
- Transfer a byte buffer directly into `Bytes.slice` at its final owned use,
  including calls through the first-class function.
- Inline eligible forwarding calls to standard primitives while preserving
  evaluation order. User functions wrapping native `Result` operations keep
  their call boundary so edits to slice bounds leave caller code cached.
- Borrow the source of `Bytes.slice` across direct calls. Small windows
  still own independent storage and full ranges retain the original buffer.
- Reduce the cost of encoding ordered text pairs by specializing iterator
  reads for their backing storage, including list-backed HTTP headers.
- Prepare byte-class masks inside the selected SSSE3 or NEON scanner,
  reducing setup work for long binary and text scans.
- Reuse a task's channel registration across blocking sends and receives.
  Repeated waits avoid allocating a separate notification object.
- Share partial applications with constant arguments in scheduled programs,
  avoiding repeated heap allocation and cross-task reference counts.
- Precompute byte membership and vector masks for constant text and binary
  scans, reducing the work of validating HTTP headers.
- Avoid allocating a result cell for each successful scheduled TCP or UDP send.
- Skip empty prefixes and suffixes when formatting integers in a frame slot.
- Avoid a heap allocation when a short decimal String is read immediately
  for its length, a comparison, a search or a text encoding.
- Keep buffered HTTP request fields and chunks together until dispatch.
  Collect byte streams directly and use the stored length of a single chunk
  when sending a buffered message.
- Reduce work in runtime reference counting by testing the sharing and
  immortality flags directly and checking the updated local count for zero.
- Reuse small private field indexes as header tables when there is space,
  avoiding a separate allocation while retaining the original field order.
- Build small native results with precomputed data layouts. Socket, channel,
  TLS, console and environment operations keep the same values and ownership.
- Transfer up to eight uniform fields from a consumed compact value in one
  operation under the scheduler, including full-width integers.
  Scalar-only reads keep integer boxes with the parent until its release.
- Release compact data fields directly when their children remain shared.
  Only pending siblings need worklist storage, with the same destruction order.
- Scan incoming HTTP field names in byte spans and parse length text without
  a temporary byte buffer. Keep unframed requests on the validated empty-body
  path when no Connection or Expect fields require processing.
- Avoid a full scan of existing sibling tasks on each spawn. Large groups of
  live tasks and concurrent connections now take linear registration work.
- Avoid clearing unused TCP receive capacity on Unix. Short reads and EOF
  expose only the bytes returned by the socket, including on recycled storage.
- Call known top-level value initializers directly at each read, preserving
  effects and avoiding an intermediate box for scalar Float results.
  Keep unrelated native objects cached when an edit introduces a new read.
- Let scheduled programs update or append within the capacity of uniquely
  owned array buffers, including raw Float slots, after an atomic ownership check.
- Compare short String literals inline, including in patterns, with a byte
  length check and at most two unaligned reads.
- Validate HTTP tokens, field values, reason phrases and request targets
  directly on UTF-8 strings, avoiding temporary byte buffers and byte lists.
- Rebuild small boxed `Result` values and their tuple or record payloads
  without temporary field arrays when calling through a function value.
- Return `Result` payloads containing verified opaque data directly, including
  application values, URLs, headers and calendar values. Preserve the release
  order of native handles and resource-bearing data.
- Evaluate a top-level initializer in source order before later argument
  computations. A local binding of a function-valued initializer now runs
  it once, including when the local is unused or called multiple times.
- Keep constructor and list layout information on nested pattern tests and
  field reads, including when a `Result` payload travels in a register.
- Avoid a temporary reference-count increment and release when a nested
  pattern borrows a value solely to inspect its constructor tag.
- Preserve constant stack use for tail calls returning several registers
  when another branch uses a temporary callback. This fixes stack overflows
  on long SemVer requirements. A closure or partial application carried
  into the next iteration keeps its own storage.
- Release temporary values borrowed by calls that return multiple values
  in registers. This fixes a leak when passing a top-level value directly
  to a function returning a `Result` or tuple. Preserve the original value
  when the same argument is both borrowed and consumed by one call.
- Fix incorrect field reads and crashes when the two arms of a `Result`
  use different record header sizes or store `Float` fields differently,
  including locally constructed values retained across a call.
- Return `Result` values containing concrete unions without a wrapper when
  every variant is free of observable cleanup. Preserve the ordinary layout
  for opaque representations and resource-bearing variants.
- Keep eligible `Result` values in registers when a branch selects a direct
  call or constructor and the next operation matches or returns the result.
- Let a busy single worker serve other tasks before reading from a TCP
  connection it just wrote to. Poll readiness more often during these handoffs.
- Fix crashes in mutually recursive functions whose parameters differ in
  type or number. Preserve a caller's borrowed values across the shared loop.
- Park a single socket reader or writer without allocating a registration or
  a waiter list. Concurrent operations still wake together on readiness.
- Fix incorrect results from or-patterns that bind variables. Each alternative
  must bind the same names exactly once (`FAI2025`) with compatible types
  (`FAI3001`). Use `_` or separate arms for different names. Independent
  choices now share their arm body and avoid eager expansion during checking.
- Prevent exponential compiler memory use in `match` expressions with repeated
  list and other nested patterns. Multiple failure paths now share later arms.
- Decode buffered HTTP chunks and trailers by byte offset, avoiding repeated
  copies of following chunks and messages. Scan plain hex sizes in place
  and handle single decimal lengths without splitting a header list.
- Return a decoded HTTP request, close decision and receive cursor in one
  internal value. Clean EOF between requests remains distinct from a failed read.
- Share HTTP response preparation between direct and pipelined sends. Reuse
  exact standard status lines and avoid temporary field lists for simple
  buffered responses while preserving custom reasons and validation order.
- Keep complete, chunked and failed HTTP response preparation in one value
  so successful responses need no extra result wrapper. Retain the wire
  length to avoid a second walk over the body before queuing.
- Return pipelined HTTP output capacity per completed batch. Isolated requests
  on the same connection can resume direct writes after earlier replies drain.
- Accumulate small pipelined replies in wire order, with a separate buffer for
  the active send. `Bytes.concat` can reuse spare capacity when a buffer passed
  between tasks has one owner again.
- Stabilize runtime storage tests by releasing each test thread's cached
  allocations before another test reads the process-wide counters.
- Keep empty and list-backed streams free of suspensions. `Stream.toList`
  can return an existing list in constant time, including buffered HTTP
  request chunks and single-buffer responses. `Stream.iterate` now yields each
  successor with one deferred tail, preserving the timing of effects.
- Fold available stream elements directly over their list. `Stream.map` and
  `Stream.filter` retain the remaining list in a suspension and evaluate
  callbacks only when pulled, skipping rejected elements without wrapping them.
- Advance through buffered HTTP request heads and fixed-length bodies by
  byte offset, avoiding repeated copies of subsequent requests. Parse request
  lines directly from validated bytes and construct origin-form URLs once.
- Reduce atomic reference counting when channels transfer a uniquely owned
  compact message. Pipelined HTTP servers also reuse the connection's read
  transport and track completion once per batch of small responses.
- Complete partial applications with up to four combined arguments using
  stack storage. `Net.sendMany` initializes only the occupied vector slots
  and resumes partial writes without traversing the input list again.
- Format `Int.toString` directly from a full-width register. Append decimal
  digits and a following literal to a String builder without a temporary String.
  Both paths render two digits at a time using a small fixed table.
- Reduce temporary allocations in `Url.parse` by slicing query and fragment
  components directly and building the final URL once. Speed up single-byte
  delimiter searches for URLs and `String.splitOnce`.
- Read UTF-8 bytes directly in integer, URL and date/time parsers, including
  substring views. Percent-encode URL components in linear time and keep
  unchanged unreserved text without copying.
- Store URLs without authority or fragment in one compact value. Parsing,
  HTTP origin-form requests and resolution retain the same component order
  and distinguish missing queries from empty ones.
- Share closed literal data in scheduled programs, including nested compact
  constructors, lists and full-width integer constants stored in data fields.
  Skip child reference counts when unpacking permanent cells for reconstruction.
- Keep byte-search bounds and offsets in integer registers. Short delimiter
  searches check a bounded number of candidate positions before falling back
  to the general substring matcher.
- Return eligible pairs and `Result` record fields in registers at direct
  calls, avoiding temporary cells while preserving ownership of unused
  fields and the boxed representation at first-class boundaries. Forwarded
  `Result` fields now convert to the destination's raw `Int` convention.
- Skip unnecessary reference-count calls for immediate and immortal values in
  concurrent programs. Loops can also reuse an unchanged, exactly saturated
  static callback after checking its header atomically.
- Skip destruction worklists for inline strings, byte buffers, boxed numbers,
  arrays and closures without boxed children, and nonbranching compact cells.
  Compact reuse resets release children directly in reverse field order.
- Pass up to four uniform fields directly to runtime constructors in concurrent
  code, avoiding temporary arrays when the fields, header and optional reuse
  token fit in argument registers.
- Reduce reference counting in concurrent programs when a match extracts every
  field of a small data value and immediately releases or reuses its storage.
- Reuse up to 64 released 15 KiB TCP receive buffers per worker for large
  HTTP uploads. Other buffer sizes and large-object reclamation are unchanged.
- Batch up to 128 nonempty buffers per Linux `Net.sendMany` write to reduce
  separate sends for large responses. Other platforms keep batches of 16.
- Local cell reuse skips incompatible known field counts and selects nearby
  matching constructions while retaining death-point releases and runtime layout checks.
- Private temporary data cells can be removed after ownership insertion while
  preserving field acquisition, destruction order, and resource lifetimes.
- Borrowing of resource-free projected fields now extends through consecutive
  cleanup operations, avoiding redundant ownership while preserving resource release order.
- Encode ordinary HTTP response heads directly from ordered text pairs into one
  checked byte buffer, avoiding intermediate field-line Strings while preserving
  validation, duplicate order, framing and immutable input values.
- Buffer small pipelined HTTP server responses in a bounded per-connection writer.
  Handlers remain sequential, but later handlers may run before an earlier socket
  write completes or fails. Applications must not use handler invocation as proof
  that the previous response was delivered. Streaming, informational replies and
  large responses flush earlier output first; cancellation joins the writer.
- Transfer uniquely owned incoming HTTP heads into retained header text after
  byte parsing, avoiding a whole-head copy. UTF-8 validation and error order
  are preserved; retained headers may keep normal buffer growth capacity.
- Validate the variable reason in internally assembled HTTP response status
  lines directly, avoiding temporary slices while preserving wire bytes and
  validation before body evaluation.
- Accelerate long byte-class scans with per-call vector lookup tables on
  supported x86-64 and ARM64 processors, retaining scalar short-input and
  fallback paths, exact bounds, and arbitrary byte classes.
- Skip empty HTTP protocol-metadata transformations after head validation,
  preserving framing defaults, expectation handling, and error order.
- Keep spare `Bytes.concat` capacity below the 16 KiB independent-mapping
  boundary when the required data fits below it, then resume normal doubling
  sizes. Large buffers retain prompt final-drop release.
- Construct text-response headers directly, avoiding an intermediate empty
  header collection and replacement work.
- Scan incoming HTTP field values with a native byte-class span operation,
  reducing work on long values while preserving validation, whitespace trimming,
  field order and error precedence.
- Keep received HTTP headers in immutable text views, with selective lookup and
  bulk enumeration. Parsed and constructed headers retain the same equality,
  ordering, hashing, duplicate order and immutable-update behavior.
- Analyze ordinary HTTP response headers once per response, reusing validated
  classifications for connection policy, framing and rendering while preserving
  field order, errors and body evaluation.
- Preserve native Boolean predicates across known branch results, avoiding
  repeated tagging and testing when a Boolean is reused locally.
- Inline cached allocation lookups while keeping slab refill outside the hot path.
- Discard socket readiness that predates a locked `WouldBlock` probe before registering
  its waiter, avoiding a redundant retry while retaining lost-wakeup protection.
- Search byte patterns natively with `Bytes.find` and bounded `Bytes.findIn`.
  HTTP delimiter searches use the same borrowing search engine, and request
  metadata parsing rejects unrelated header names before lowercasing them.
- Pass opted-in native `Result` outputs as a tag and owned payload, avoiding
  temporary wrappers during immediate inspection. Checked UTF-8 slicing uses
  this convention while stored and first-class results keep their usual form.
- Lower immediately tested, single-use Boolean decisions through shared branch
  targets, avoiding intermediate tagged results while preserving short-circuit
  effects, traps and ownership releases.
- Borrow the source String for checked UTF-8 byte-range slicing, avoiding
  temporary reference-count operations in repeated extraction and parser loops.
- Track native primitive ownership per argument, allowing byte reads and checked
  text slices to borrow their buffer while consuming boxed scalar indices.
- Direct calls can return eligible `Result` values as a tag and owned components,
  eliminating temporary wrappers and small resource-free tuple payloads. Uniform
  first-class boundaries reconstruct ordinary values.
- Parse decimal integers directly from bytes with the existing wrapping rules.
- Add `String.splitOnce` and use first-separator searches in HTTP and URL parsing,
  avoiding full split lists and reconstructed suffixes.
- Reuse unchanged lowercase/trimmed/split strings and one immortal empty Bytes
  buffer. Integer formatting writes directly from bounded stack storage.
- Eliminate reference-count operations on proven permanent String literals and
  capture-free closures, including in concurrent code.
- Resume incomplete HTTP header and framing-line searches at their unexamined
  suffix, avoiding quadratic rescanning under highly fragmented input.
- Inline read-only Array length and element access in concurrent programs,
  preserving shared ownership, raw Float slots and bounds diagnostics.
- Receive large TCP payloads into their final byte allocation, compacting short
  reads and releasing private buffers on failure.
- Add `Net.sendMany` for bounded vectored writes and use it for managed plain-HTTP
  buffered responses. Custom `Net` instances must implement the new method; a
  fallback may pass `Bytes.concatMany chunks` to their existing send operation.
  Bundle transport tests and benchmarks use the production deep-bundle decoder
  to cover the larger capability dictionary.
- Transfer uniquely owned inline buffers between String and Bytes without
  copying, while preserving UTF-8 validation, substring views and shared aliases.
- Pass `Bytes.slice` and String slice indices in integer registers. Locate a
  Unicode substring's end from its start without rescanning the preceding text,
  and count long UTF-8 prefixes in blocks.
- Read buffered HTTP request bodies in bounded 15 KiB batches, reducing transient
  page mappings while retaining normal large-body reclamation and streaming
  response chunk sizes.
- Add `Bytes.concatMany` for one-allocation chunk collection and use it when
  buffering HTTP bodies. Buffered sends join the head and body chunks once,
  preserving stream failures, checked lengths and chunk order.
- Compile byte lengths and indexed reads to native loads, including concurrent
  code, while preserving bounds faults and full-width integer arguments.
- Borrow byte buffers for length, indexing and UTF-8 validation, avoiding
  temporary reference-count traffic in reader functions and loops.
- Transfer full-range Bytes slices without copying their buffer, retaining
  clamped indexing, immutable aliases and prompt release of large buffers.
- Let repository documentation checks accept package Unreleased entries during
  development; prepared release candidates still require promoted release notes.
- Append into uniquely owned byte buffers with geometric growth, avoiding
  repeated prefix copying when collecting large HTTP bodies. Shared byte values
  keep their contents; concatenation with an empty buffer returns the other value.
- Collect request framing, expectation and connection metadata during the
  validated field scan, avoiding repeated header lookups and case conversion.
- Render computed HTTP Content-Length fields directly without constructing a
  temporary replacement header collection, preserving validation and wire order.
- Concatenate Bytes directly into one final buffer with checked allocation size,
  avoiding an intermediate native vector and an extra full-payload copy.
- Parse HTTP request fields in one validation/whitespace scan, materializing the
  final names and values without split/rejoin buffers and preserving field order.
- Use bounded coroutine-stack scratch buffers for TCP reads up to 4 KiB,
  avoiding a temporary native heap allocation while returning independent Bytes.
- Drive network readiness and timers directly from an idle single scheduler
  worker, avoiding reactor-thread handoffs. Multi-worker execution retains its
  dedicated reactor; cancellation and off-thread work still wake idle workers.
- Preserve URL components without percent escapes directly, avoiding replacement
  buffers while keeping Unicode, literal plus signs, and malformed escapes intact.
- Avoid temporary punctuation lists and repeated length reads during HTTP header
  validation; validate outgoing response heads once before framing their bodies.
- Keep HTTP/1.1 server connections alive across sequential and pipelined requests,
  preserving buffered bytes and scoped response-writer lifetimes. Send
  `Connection: close` in a request or response to retain one-request behavior;
  HTTP/1.0 remains close-by-default. Server termination also releases idle connections.
  Request bodies remain fully read but may contain multiple independent chunks;
  use `Http.bodyBytes` or `Http.bodyText` when a combined payload is required.

### Fixed
- Let Windows release the relocated compiler after daemon shutdown when
  cleanup reports access denied. The packaging check still fails if the
  executable remains locked after 30 seconds.
- Prevent a single scheduler worker from blocking in its first I/O poll
  with runnable work already queued during reactor startup.
- Fix crashes when a closure captures a local function such as `let add x = x + 1`.
  The captured function now retains its type and ownership in JIT and native code.
- Do not forward reuse tokens to mutual-tail-recursion members whose standalone
  entries are replaced by combined-loop wrappers.
- Keep split-Result tag comparisons and tuple reconstruction in A-normal form,
  preserving ownership when result components are inspected, boxed and reused.
- Disconnected peers during vectored TCP sends now return an error instead of
  raising `SIGPIPE`, including native executables with default Unix signal
  handling. Custom process signal handlers are preserved.
- Keep timers and network events progressing under a continuously runnable
  single-worker queue by polling nonblocking between bounded task batches.
- Use full HTTPS package URLs in onboarding examples so they work with the
  released 0.1.0 compiler.

</details>

## [0.1.0] - 2026-10-15

### Added
- Add `[package] publish = false` for private workspace and example projects;
  both release planning and publication reject them. Keep example-specific tests
  outside published libraries and exclude private projects from release batches.
- Add a manual source-package release workflow with exact published-compiler
  qualification on Linux, macOS, and Windows, atomic package tags, and immutable
  per-package release notes without changing the compiler's Latest channel.
- Add `Test.property` for named property-based tests with explicit generators,
  runner-controlled seed/count/size, shrinking, and located assertion details.
  Hand-built `Test.Context` values must now include `trials` and `maxSize`;
  ordinary runner-supplied contexts include them automatically.
- Add the pure `CompressionEngine` native bridge for bounded gzip, zlib and raw
  DEFLATE snapshots, backing the optional `compression` source package.

### Changed
- Declare MIT licensing consistently across the compiler workspace and VS Code extension.
- Migrate dedicated source-package tests to named cases and properties, keeping
  inline examples and laws beside library implementations. Runtime scenarios now
  run through package test discovery, and provisioned PostgreSQL suites publish
  named JUnit results alongside their JIT/AOT checks.
- Run logging, regex, JSON, web, LLM, filesystem and process runtime scenarios as
  named Fai tests. Keep Python coverage for compiler diagnostics, independent
  OS/oracle checks, executable backends, relocation and terminal behavior.
- Add named `Test.Suite` scenarios, structured `Expect` checks, scoped fixtures,
  focus/skip metadata, `fai test --list`, and the `--deny-focused` CI guard. Cases
  run in fresh supervised workers with explicit capabilities and temporary roots.
  Test JSON uses schema version 2 for named identities and new outcome states;
  existing contract identities and generator behavior are unchanged. JUnit now
  includes named failures, operation errors and intentional skips. `Expect` is
  now a reserved standard module name; rename any user module with that name.
  Imported cases report their declaration's file and line while keeping the
  selected root suite's stable identity, without duplicating JUnit diagnostics
  when native path separators differ from report paths.
- Add `fai test --junit <path>` for atomic JUnit XML artifacts alongside human or
  JSON output, including diagnostics and preparation errors. Native package CI
  publishes these reports and summaries on success or failure.
- Give `fai test` Rust-style live results with source locations, grouped failure
  details, reproduction settings and timed summaries. Distinguish assertion
  failures, crashes, timeouts and blocked execution; add compatible JSON summary,
  configuration and location fields while preserving existing event identities.

### Fixed
- Allow bounded cold Windows PowerShell startup in installer archive tests while
  keeping validation failures and process timeouts fatal.
- Scope independent release, performance and JUnit tooling changes to their
  validation lanes, and avoid native-runner queues for documentation-only CI.
- Keep malformed JUnit timings and invalid report roots from crashing the CI
  summary renderer.
- Validate isolated VS Code extension changes with TypeScript, grammar and VSIX
  checks instead of the Rust suite; retain editor checks for full compiler changes.
- Reserve daemon-test fixture directories atomically so reused Windows process
  IDs cannot reopen stale Git repositories from earlier tests.
- Keep root and package documentation checks lightweight, and scope package
  test/integration edits without retesting unrelated production consumers.
- Compile only the Rust packages and target names needed by cross-platform CI,
  preserving its test policy and checking exact coverage against the full build.
- Reuse the compiler produced by CI's Rust test build for package and relocation
  checks, with profile-specific bundle identities instead of a second compiler build.
- Keep socket readiness delivery atomic with failed I/O probes and waiter
  registration, preventing concurrent operations from losing an edge and hanging.
- Restore usable Rust dependency caches in CI instead of reusing empty legacy
  entries, and report compiled cache contents separately from cache-key hits.
- Optimize CI test builds while retaining debug assertions, overflow checks,
  runtime leak guards, and the existing test selections.
- Limit package CI for workspace membership, overrides, and lock updates to affected
  packages and dependents while retaining whole-workspace locked validation.
- Discover authenticated draft releases before publication and resume a fully
  qualified release with its original tagged source and build artifacts.

## [0.0.1] - 2026-10-13

- Initial release.
