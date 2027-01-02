# Changelog

This file records notable changes to the Fai compiler, tools, runtime and
standard library. It follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
with an optional **Highlights** section for major changes and upgrade guidance.
Fai uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

[Unreleased]: https://github.com/Krzysztof-Cieslak/fai/compare/v0.3.3...main
[0.3.3]: https://github.com/Krzysztof-Cieslak/fai/compare/v0.3.2...v0.3.3
[0.3.2]: https://github.com/Krzysztof-Cieslak/fai/compare/v0.3.1...v0.3.2
[0.3.1]: https://github.com/Krzysztof-Cieslak/fai/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/Krzysztof-Cieslak/fai/compare/v0.3.0-alpha...v0.3.0
[0.3.0-alpha]: https://github.com/Krzysztof-Cieslak/fai/compare/v0.2.0...v0.3.0-alpha
[0.2.0]: https://github.com/Krzysztof-Cieslak/fai/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/Krzysztof-Cieslak/fai/compare/v0.0.1...v0.1.0
[0.0.1]: https://github.com/Krzysztof-Cieslak/fai/releases/tag/v0.0.1

## [Unreleased]

### Added

- `Vector 'a` is a persistent indexed sequence. Updates and slices share
  untouched subtrees, and `Test.vector` generates valid vectors. Replacing
  an item copies only the shared part of its path. `Vector` is now a
  reserved module name; rename application modules with that name.
  Local types named `Vector` still shadow the Prelude alias.
- `Deque 'a` provides a persistent double-ended queue with constant-time
  reversal and a `Test.deque` generator. Pushes and pops take amortized
  constant time along one update path. Branches from the same snapshot
  can each repeat a logarithmic carry. Rename any application module
  named `Deque`, which is now reserved.
- `PriorityQueue 'p 'a` is a persistent min-priority queue with logarithmic
  insert, merge and pop, constant-time peek and size, and a `Test.priorityQueue`
  generator. `PriorityQueue` is now a reserved standard module name; rename
  any application module with that name.
- `fai query memory <target>` reports static heap and stack bounds, storage
  reuse conditions and unresolved costs without executing the program.
  Use `--explain` for source locations and call paths, or
  `--message-format=human` for a text report. `fai query memory --std`
  lists the installed standard library's public functions and their current
  bounds. Reports include native result storage, cleanup callbacks and the
  ownership and layout needed to transfer buffers between Bytes and String.
  Compiler tests check zero-allocation guarantees and their ownership conditions.
- `Bytes` is supported in user `foreign` declarations. A `Bytes` argument is
  passed as a borrowed pointer and byte count like `String`, and a returned
  buffer is copied into an owned `Bytes` value, with a null pointer or
  nonpositive length yielding `Bytes.empty`. The out-length slot is zeroed
  before the call, so a pointer returned without writing the length yields an
  empty buffer. `FAI5003` now lists `Int`, `Float`, `Bool`, `String`, `Bytes`,
  and `Unit` as supported types.

### Changed

- The parser stores each node's index in its temporary link, then restores
  index order in a single pre-sized array. This cuts temporary allocations
  without changing syntax trees or source ranges.
- Editing a comment without moving any tokens lets cached revisions share
  the token array and parsed tree. Editor requests and formatting still
  use the latest source text.
- `Stream.range`, `iterate`, `unfold` and many stream transformations now
  keep suspended work in one cell, avoiding a separate closure per step.
  The same optimization applies to eligible private and opaque constructors
  in user code. Each pull still runs its effects on demand.
  Passing a chain of these states between tasks or abandoning it keeps
  temporary storage for permanent function entries bounded. The runtime
  checks for those entries only when the worklist is about to grow.
  See [StreamDemand](samples/StreamDemand.fai) and
  [BudgetedSearch](samples/BudgetedSearch.fai).
- A tail-recursive function that switches between differently sized
  constructors of a private union can carry the tag and fields in registers.
  This avoids rebuilding a heap cell on every switch. Stored values,
  including snapshots of earlier states, keep their original size.
- Direct calls returning `Result` can pass a tag and an intact union in
  registers, including unions with several type parameters and recursive
  fields with unchanged arguments. The compiler checks all alternatives
  for resource owners, including dictionary keys and values. A final
  `Result.map` or `Result.mapError` can use the same return path. A forwarded
  or stored result can keep its existing cell. Generic functions still share one
  implementation. See [ValidatedReadings](samples/ValidatedReadings.fai)
  and [StockUpdates](samples/StockUpdates.fai).
- A small integer recurrence such as `value + weight * score rest` can
  now run in constant stack space without allocating pending returns,
  even when the input list is shared. The compiler keeps wrapping
  arithmetic and still evaluates the rest when the weight is zero.
  See [ChunkScores](samples/ChunkScores.fai).
- Direct accessors can lend a field or array element to a caller that
  keeps the source alive through the last read. This avoids temporary
  reference counts during name resolution. Escaping results and first-class
  calls keep their own references.
- Native collection tests now measure branching updates and reuse after
  releasing snapshots. They distinguish repeated hash table growth from
  defensive copies and check that `HashDict.updateOr` avoids resizing on a hit.
- The compiler skips temporary sets when checking effect and loan
  membership and calculating common branch releases. Ownership verification
  and native import discovery traverse their existing indexes directly.
- `Set.toList (Set.difference a b)` can produce the sorted result directly
  for `Int`, `Float`, `Char`, `Bool` and `Unit` keys, including through an
  immediately consumed local binding. An empty `b` uses the ordinary
  traversal of `a`.
- `List.foldl` can run a small lambda directly over a materialized list,
  including steps that perform effects or can fail. Known binary functions
  also qualify with a scalar accumulator or element. For `List.foldl (step k)`
  the loop can pass an already evaluated, resource-free `k` directly to
  `step` on every visit. The input still finishes evaluating before the
  first step.
- The compiler can complete a partial application exposed by a pipe or
  forwarding helper with one direct call. It keeps arguments in evaluation
  order and preserves the release point of borrowed values.
- Array bounds analysis and native buffer length generation avoid building
  temporary callbacks when choosing between two operations.
- Borrowed list and tree scans can decode an `Int` field once per node
  for several comparisons. Full-width integers stay in their original
  boxes and short-circuit tests keep their evaluation order. Tree searches
  can defer loading a separate `Int` field until a hit returns `Some`.
- Integer array builders and scans can skip boxing and tag checks when
  every stored value fits the signed immediate range. This includes
  materialized zero-based ranges and small signed remainders. Nested
  `Array.foldl` callbacks can carry this information for each inner array.
  Proven integer updates can also skip releasing the overwritten slot,
  and equality can compare two known immediate integers directly. The
  last local owner can release a proven all-immediate integer array
  without scanning its slots.
- On Linux x86-64, standalone `Array.range` and `Array.repeat` can prepare
  writable pages in batches or use transparent huge pages for large fills.
  Capacity hints remain lazy and large mappings still release at final drop.
- Reads and in-place updates of `Array Bool`, `Array Char` and `Array Unit`
  skip reference counting for their elements. Eligible loops check for
  one local owner on entry. Shared buffers still copy on update. Arrays
  returned by direct calls can release their last local reference without
  scanning the elements.
- Eligible postorder reductions and short-circuit tree searches now run
  in one native frame, including small mutually recursive groups in one
  file. Pending calls can reuse up to four consumed cells, preserving
  shared inputs, full-width numbers and callback order. Integer tree sums
  can pass a running total directly into the second child. For binary
  reductions, up to 32 shared levels can fit in the frame. Small integer
  reductions can borrow a locally retained tree through those levels.
  `fai query memory` reports the traversal, this reservation (`stackContexts`) and
  any remaining costs. See [Postorder](samples/Postorder.fai).
- The compiler writes tokens directly into arrays and releases temporary
  layout data after parsing. Ordinary checks keep the standard library's
  syntax and referenced names without retaining its token buffers. Type
  inference reads expression and binder dictionaries without temporary pairs.
- Tree maps and folds can keep a captured callback or partial application
  in the caller's stack frame through the traversal. Callbacks stored in
  the result or applied to too few arguments retain heap storage.
- An immediate `Vector.pop` after `Vector.push` can skip building a temporary
  tree level. The result keeps the same alignment and spare slots as the two
  separate operations, including on slices and shared vectors.
- Eligible binary folds over user trees now run in constant traversal stack
  space. A consumed node can hold the next branch. Shared branches use
  bounded frame storage at the first 32 pending levels and heap storage
  beyond that depth.
- `Deque.append` and direct `Deque.filter` calls on resource-free items can
  transfer storage from consumed digits and pairs. When a shared cell cannot
  supply storage for constant padding, the compiler can use a permanent value.
- `Dict` and `Set` insertion and removal now rebalance in constant traversal
  stack space. Removing an interior key can reuse the promoted node and its
  path without building a temporary tuple. Shared versions stay intact.
- `Dict` and `HashDict` build key and value lists without temporary entry
  pairs. Eligible `HashDict.foldl` and `HashSet.foldl` calls scan the table
  directly, preserving callback order and resource lifetimes.
- `List.foldl` can now scan a `HashDict.toList` or `HashSet.toList` input
  directly, including a single-use local binding. Destructuring dictionary
  entries can also avoid allocating the intermediate pairs.
- `fai query memory` can distinguish a one-time base case from repeated work
  in recursive functions. It also follows ownership through temporary structural
  comparisons. For example, it can prove a one-node insertion bound on a
  uniquely owned priority queue, while reporting integer boxes separately.
- Eligible recursive tree maps, including `Dict.map`, now traverse with
  constant native stack space. Constructors can visit different numbers of
  children and use a nested product for storage. The compiler reuses consumed
  nodes and copies shared paths, preserving callback order.
  `fai query memory --explain` identifies the traversal as `contextLoop`.
- Moving a popped deque item straight to the opposite end can reuse its
  storage through a carry. Reinserting the minimum of a priority queue can
  likewise recycle its root. Both optimizations apply inside small inlined
  helpers. Retained snapshots keep their original contents.
- Direct calls can return a popped item and the remaining collection in
  registers. A match on an eligible `Deque`, `PriorityQueue` or `Vector` pop
  avoids its temporary tuple. `List.partition` and `Vector.splitAt` can
  transfer both results this way too. Saving the pair for multiple uses
  materializes one shared tuple. A pair of empty lists can use permanent
  storage when it crosses a value boundary.
- `List.partition` now uses constant stack space for long lists and recycles
  uniquely owned links. Its predicate still runs from right to left and both
  output lists keep their original order. The last call can consume the
  predicate's saved arguments.
- `List.drop` and `List.dropWhile` return the existing suffix even for
  shared inputs. `Set.isSubset` and `HashSet.isSubset` check membership
  without building key lists. `List.sum` and `Array.sum` keep a full-width
  integer accumulator even when passed as function values.
- Calendar field reads and offset date-time comparisons avoid temporary
  dates, times and instants. Short names and whole-hour offsets use permanent
  values. URL scheme and port queries avoid boxing options, and character
  and byte checks reject out-of-range integers before boxing.
- Integer bit operations, numeric conversions, square roots and byte readers
  avoid extra boxing inside standard-library functions passed as values.
  The compiler also recognizes that a loaded byte always fits an immediate.
- `Array.member` scans shared and private arrays without allocating a box
  per element. Generated searches keep numeric targets in registers. Generic
  equality and inequality can compare a freshly read slot directly with an
  existing value, preserving exact Float bits.
- `fai query memory` recognizes the borrowed header emptiness and JSON
  uniqueness checks. Byte loads, constant logical right shifts and their
  positive integer quotients can avoid unnecessary boxing checks, including
  when reading the length of an indexed JSON container.
- `Path.fromNativeBytes` keeps validated input bytes, and path classification
  and `Headers.contains` avoid temporary Fai values. `TextCells.width`
  returns a direct integer. `Crypto.equal` uses the existing constant-time
  comparison without copying the two buffers.
- `RegexEngine.isMatchText` and `isMatchBytes` skip the temporary match
  vector and use fixed results for successful checks and request errors.
- `Array.reverse` moves raw slots without per-element boxes, including for
  Float arrays. Private arrays reverse in place; a shared array needs at most
  one copy.
- `Array.sort` and `Array.sortBy` keep the pivot and partition boundaries
  in local variables, avoiding one temporary tuple per partition and
  repeated reads of the pivot. Comparator order is unchanged.

### Fixed

- `Test.string` now builds large draws in constant stack space with
  linear copying. The generated characters and final seed are unchanged.
- Large `Test.list` draws no longer exhaust the native stack while
  building the list. Generated values, element order and the returned
  seed are unchanged. This also covers lists used to generate arrays
  and recursive collection fields. Empty draws return directly after
  the length step.
- Non-blocking TCP connects on Windows now check `SO_CONNECT_TIME` instead of
  trusting `peer_addr`, avoiding premature `WSAENOTCONN` (`os error 10057`)
  failures on the first send. Reactor registration also publishes the socket
  token before registering so an immediate readiness event is never dropped.
- The compiler and bootstrap checks now reject a tree map that resumes
  through the wrong tag, miscounts pending visits or hands off its callback
  before the last invocation.
- Structural equality, ordering and hashing now handle long lists and deeply
  nested values without overflowing the native stack. Comparisons keep their
  short-circuit order and hash values are unchanged.

## [0.3.3] - 2026-12-29

### Highlights

**Fai 0.3.3 fixes a resource lifetime bug in forwarding closures.** A helper
that reads one field of a record could release another field too early.
The compiler now keeps the argument alive through the call. It also avoids
temporary allocations in common record lookups, pattern matches and HTTP
request parsing.

**Upgrading from 0.3.2:** Run `fai upgrade`. For a pinned project, run
`fai toolchain pin 0.3.3`. Rebuild native applications to pick up the
compiler fix and standard library changes.

### Changed

- The HTTP server reads simple request body lengths and chunked framing
  directly from validated header bytes. Handlers still see every field in
  order, and repeated or ambiguous fields retain the full framing checks.
- Small record readers and lookups can borrow a caller's retained argument
  through nested field reads. Last uses and first-class calls keep their
  original release timing.
- Matching a tuple of two to eight simple `Option` values can skip the
  temporary tuple and `Some` cells. All initializers still run once, in
  source order, before the first pattern test.
- Short byte searches and simple byte classes can check several positions
  at once. `Bytes.find` and `Bytes.findIn` can read a String pattern
  without allocating an intermediate `Bytes` buffer.
- Native code can group adjacent `Array Int` appends, update small uniform
  records directly and forward boxed integers between containers.
  Shared inputs keep their original contents.
- A closure can lend a callback or a chain of records to a conditional
  call or traversal. Last uses keep their original consuming entry.

### Fixed

- A forwarding closure could release a resource too early when a small
  helper read another field from its argument. The compiler now keeps
  the helper call when it cannot prove the argument's lifetime.

## [0.3.2] - 2026-12-28

### Highlights

**Fai 0.3.2 improves HTTP scheduling under load.** Busy connections give
other sockets and timers a chance to run. For handlers that return a
buffered response after a delay, `Http.delayedBody` lets the server wait
without keeping a handler stack on supported Linux connections.
`Clock.sleep` keeps its existing behavior.

**Upgrading from 0.3.1:** Run `fai upgrade`. Projects pinned to 0.3.1 can
switch with `fai toolchain pin 0.3.2`. Rebuild native applications to pick
up the runtime changes.

### Added

- `Http.delayedBody clock ms bytes` delays the first pull of a buffered
  body. A managed Linux server can schedule small plaintext replies for
  their deadline, freeing the handler's stack while the reply waits.

### Changed

- Native plaintext HTTP readers on Unix wait for the first request bytes
  before constructing a connection's callback and transport. This reduces
  memory use while newly accepted connections are idle and skips setup
  for connections that close without sending data.
- Busy Linux workers can batch small HTTP responses after a handler resumes
  from a wait. The connection keeps its stack through the send and waits for
  its own write result before reading the next request.
- Linux worker pools can reuse one returned HTTP reader stack per worker,
  reducing contention for the shared stack pool. All spares are released
  when the last task finishes.
- Linux worker pools limit simultaneous blocking waits on a shared network
  selector to two. Returning workers wake peers for remaining tasks before
  entering callbacks, reducing CPU use when traffic arrives in bursts.
- On Unix, the native plaintext HTTP reader can distribute reference-count
  updates across bounded copies of small immutable handler data. Captured
  channels, files and other native resources keep their identity.
- Repeated calls can borrow a callback that is already kept alive, including
  in the native HTTP reader. This avoids temporary reference-count updates
  while preserving argument ownership and the release of captured resources.

### Fixed

- A continuously readable TCP connection could prevent a worker from
  servicing timers, other sockets and queued writes. Long runs of immediate
  reads now give the worker a chance to service them.
- In a Linux pool sharing the I/O reactor, a callback could hold up tasks
  on its worker's queue while other workers continually found shared work.
  Busy workers now redistribute waiting tasks, including before the first
  HTTP reader starts.

## [0.3.1] - 2026-12-27

### Highlights

**Fai 0.3.1 reduces the cost of serving HTTP requests and working with JSON.**
Linux workers share network and timer waits. On Unix, idle plaintext HTTP
connections can return their stacks to the scheduler. The new `JsonDocument`
standard module lets applications inspect, transform and encode JSON without
rebuilding the entire document. The compiler also reuses more work when
you switch between builds and focused tests.

**Upgrading from 0.3.0:** Run `fai upgrade`. Projects pinned to 0.3.0 can
switch with `fai toolchain pin 0.3.1`. Rename any local `JsonDocument`
module before upgrading. Check the `Result` returned by HTTP and HTTPS
servers for listener failures. If you compare compressed output byte for
byte, review your fixtures because the encoder has changed.

### Added

- `JsonDocument` parses UTF-8 JSON into an immutable index with owned text.
  Inspect values, check duplicate names, change array order, and encode
  documents or selected subtrees directly to UTF-8. Invalid input reports
  the first mismatched or missing byte.
- `JsonDocument.rows` builds JSON arrays of objects from typed columns.
  Encoding reads the selected prefix of each column directly.
- `JsonDocument.copyMembers` keeps an object's fields independently so
  callers can release the surrounding JSON document. Copied fields use
  one byte of metadata per token.
- `Wire.reusePortNet` lets Linux services share a TCP port across processes.
  Each listener opts in. On other platforms `listen` returns `Err`.

### Changed

- The daemon keeps compiler queries for both package builds and focused tests
  cached when you switch between them.
- Adding a source or test file reuses unrelated name resolution and native
  call analysis. Adding a type also preserves unrelated signatures, inferred
  types and layout decisions.
- Tasks acquire a stack on their first turn, reducing peak memory when many
  short tasks are queued together. On Unix, workers can reuse up to 32
  completed stacks and release all spares when the last task finishes.
- Linux kernels with lightweight guard pages can keep adjacent task stacks
  in one virtual memory area, reducing pressure on the process mapping limit.
- Busy scheduler workers can reuse up to 208 KiB of recently freed page
  mappings. Idle workers release them and all spares are released before
  the scheduler reports completion.
- On Linux, TCP listeners now use the kernel's configured accept backlog so
  larger connection bursts can queue while the server dispatches clients.
- Accepted TCP connections request `TCP_NODELAY` so a short reply can follow
  a TLS handshake without waiting for a delayed acknowledgement.
- Short TCP reads and vectored writes use less coroutine stack space.
  On Unix each worker can reuse one 4 KiB receive window across connections.
- HTTPS handshake and application reads now reuse 15 KiB TCP buffers, avoiding
  a separate memory mapping for each ciphertext read.
- On Unix, idle HTTPS connections and pending HTTP body reads can return
  their empty 15 KiB receive buffers to the worker cache while waiting for input.
- On Unix, an idle plaintext HTTP connection can give its stack back to the
  scheduler between requests. Active handlers, partial requests, pipelined
  sessions and TLS retain their ordinary suspension behavior.
- The network reactor batches worker notifications for ready sockets and
  timers. A fully idle scheduler can wait without a periodic wakeup.
- On Linux, accepted TCP sockets start watching for readiness only when a
  read or write would block. A connection that completes immediately avoids
  the registration and teardown calls.
- Linux scheduler workers can now share the wait for network readiness and
  timers. An idle worker can resume a ready task directly, reducing wakeups
  between the reactor and scheduler.
- Concurrent sleeps register on separate worker queues, reducing contention
  while preserving deadline order and cancellation across worker migration.
- Completed `Clock.sleep` calls no longer scan pending timers. Cancellation
  removes one registration, and only a new earliest deadline wakes the poll.
- Busy Linux workers can submit short TCP replies together with `io_uring`.
  A plaintext HTTP reader can batch a complete reply of up to 2 KiB and
  release its stack while waiting. Packet storage stays at 32 KiB per worker.
  The ordinary send path remains available where the kernel or process
  policy restricts `io_uring`.
- Busy multi-worker servers can run other ready tasks between a TCP write
  and the next read on the same connection, reducing failed read attempts.
- Gzip, zlib and raw DEFLATE encoding reuse one compressor per encoding
  thread and size pending output to the bytes produced. Tasks reserve stack
  space for compressor initialization and snapshot copies only when needed.
  The encoder now uses Sirocco at the requested compression level and
  reuses its tables across level changes. Encoded bytes and sizes can
  differ from earlier releases.
- `JsonDocument` reuses the next input byte across parsing steps and reads
  complete literals and hexadecimal escapes together. Encoding copied
  fields initializes less temporary output space.
- Growing a `String` avoids a separate memory mapping when only its spare
  capacity would take the allocation to 16 KiB or more.
- Native code can check a `String` against a byte class directly when a
  forward scan of `Bytes.fromString` tests whether every byte matches.
  A successful check avoids the temporary byte buffer.
- Native code can decode `Bytes.toString (Bytes.slice start end bytes)`
  directly, avoiding a temporary buffer and validating just the chosen range.
- Native code can load more fields of small records, tuples and unions
  directly, including nested values. It can read an integer before releasing
  its parent and skip reference counting for immediate fields.
- Pure String and Bytes builders can borrow a matched, resource-free union
  while keeping independent ownership of the output buffer.
- String builders can append a local value and its two literal delimiters
  together. A successful byte-class check can lend the source to that append.
- `Array.map (f k) xs` can pass an already evaluated scalar directly to
  a known two-argument function on each iteration.
- `Option.map` and `Option.andThen` can call a known unary function
  directly for scalar, String and Bytes payloads, including in a pipeline.
- Functions that forward a callback's effects can return eligible pairs
  and `Result` payloads in registers when all value types are concrete.
- Native callers can keep the final projections of a product returned in
  registers without incrementing and decrementing the same references.
- The concurrency benchmark checks mixed HTTP/1.1 requests across 64
  persistent loopback connections at several scheduler worker counts.
- In confirmed PR stacks targeting `main`, only the top PR automatically runs
  macOS checks for the compiler and packages. The lowest unmerged PR keeps
  Windows checks. Rerun all jobs before merging through a lower PR.
- The compiler changelog is now `CHANGELOG.md`. CI checks its categories.
  To hold a change for a later release, start its bullet with `**Deferred:**`
  under the appropriate category. Release verification reads the original
  notes from the tagged commit.

### Fixed

- A reset or abort of a peer waiting to be accepted no longer stops the TCP
  listener. HTTP and HTTPS servers now return other listener errors, such as
  descriptor exhaustion, after shutting down their connection tasks. Check
  the returned `Result` for these failures. Cancellation still returns `Ok ()`.

## [0.3.0] - 2026-12-25

### Highlights

**Fai 0.3.0 is the first stable release in which Fai compiles itself.**
Fai now builds its own launcher, command-line client, package manager,
workspace daemon, language server, SDK exporter and benchmark runner.
Only the runtime and the Cranelift adapter remain in Rust.

- Prebuilt installations support Linux/glibc, macOS and Windows on x86-64 and
  ARM64. Each release compiler must reproduce its own instructions, object
  files and executable on its host.
- `fai query` and the language server share a document index. Type information,
  references and diagnostics follow the current source after edits.
- Local functions, aliases and known partial applications can generalize over
  different record layouts. The compiler also checks effect bounds through
  interface method values and nested callbacks.

**Upgrading from 0.2.0 or 0.3.0-alpha:** Update the launcher first. The
0.2.0 launcher can update itself, but it cannot install the new multi-file
compiler.

```sh
fai installer upgrade
fai upgrade
fai toolchain which
```

- For a fresh installation, see the [installation guide](https://github.com/Krzysztof-Cieslak/fai/blob/v0.3.0/docs/INSTALLATION.md).
  Keep `bin/`, `libexec/`, `candidate.json` and `sdk/` together when moving
  a compiler.
- `fai upgrade` preserves project pins. Check each dependency's compiler
  requirements before running `fai toolchain pin 0.3.0`. Neither `^0.2.0` nor
  an exact `0.3.0-alpha` admits 0.3.0. Use `fai-version = "^0.3.0"` for
  0.3.x, or `^0.2.0 || ^0.3.0` for projects tested on both stable lines.
- The source packages in the [0.3.0 tree](https://github.com/Krzysztof-Cieslak/fai/tree/v0.3.0/packages)
  admit 0.3.x. Existing package releases keep their original requirements.
  For projects using `json` 0.1.1, keep 0.2.0 installed alongside 0.3.0.
  Use `fai +0.2.0 check` in an unpinned project or `fai toolchain default 0.2.0`
  to restore the earlier default.
- If a program now reports `FAI3010` or `FAI4001`, assign each record field
  only once and use `match` for parameter patterns that can fail.

### Added

- Native programs can opt into `SystemHost.System` for process identity,
  normal exit status, forwarding, detached launch, nonblocking advisory
  locks, file permissions and streaming file digests.
- `SystemHost.System` includes `childIds` and `runForeground`. Custom
  instances must supply both methods. `childIds` returns child process IDs
  in pipeline order for an open supervised session and an empty list for a
  closed session. `runForeground` waits for a child with inherited streams.
- The `arguments` method checks native argument encoding, `permissions`
  reads file modes and `monotonicNanos` measures elapsed time.
- `LocalHost.Local` exposes local byte streams, including Unix-domain sockets,
  Windows named pipes and bounded stdin reads. It distinguishes pending reads
  from EOF even on an empty nonblocking pipe.
- `Crypto.blake3` hashes binary data.
- `python3 scripts/benchmark.py --integration` checks installed JIT, AOT and
  worker protocols on Linux. The JIT benchmark times a complete `fai run`
  invocation separately from native execution.
- `python3 scripts/benchmark.py --out performance-report` builds a standalone
  exporter that validates snapshots and computes comparison statistics.
  Keep the exporter to render historical measurements. `bench-summary`
  emits Markdown and JSON.
- `python3 scripts/ci.py merge-point PR_NUMBER` checks that the highest PR
  in a proposed stack merge has the required platform coverage.

### Changed

- The launcher reads existing inventories, project pins and installation
  receipts. It validates every download redirect and verifies the complete
  archive before registration. The client verifies the complete SDK.
- Interactive `fai run --no-daemon` workers share the caller's terminal
  process group.
- A single Fai session handles each package command. The solver uses the
  same version and source rules for fresh selections and frozen builds,
  caches candidates per root and reconciles personal pins after shared
  graph changes.
- Fai selects workspace members, executables, targets and source files.
  Dependencies contribute only library sources. Directory reads still
  check that symlinks stay within the source tree.
- The package manager reuses existing graphs for abbreviated Linux targets
  and Apple architecture aliases. Reports follow the requested target
  order. Lockfiles and vendor snapshots use canonical target names.
- Fai generates package templates, infers dependency aliases and requirements,
  selects update targets and explains dependency changes. For publication,
  it updates versions, selects batches and destinations, checks portability
  and compares public APIs with the prior eligible release.
- CLI help and usage diagnostics have new wording. Human package reports
  show paths and versions directly. Global flags, exit codes, JSON schemas,
  notices on standard error and application arguments after `run --` keep
  their existing behavior. An unexpected argument still takes precedence
  over a later `--help`.
- Fai renders diagnostics, `check`, `fmt` and `build` reports, and `test`
  progress, summaries, JSON and JUnit XML. The daemon manages its handshake,
  request admission, statistics and idle lifetime in Fai. The CLI reference
  documents initialization, concurrent snapshots and MessagePack framing.
  Warm builds, streamed runs and test reports retain the existing protocol
  and lock formats.
- The language server handles edits, diagnostics, background restore and
  UTF-8/UTF-16 positions in Fai. Editors still use `fai lsp` over standard I/O.
  Local navigation reads typed documents directly and reuses the Unicode
  index for long lines. Rename checks edits against a temporary snapshot.
- Repeated editor queries transfer only changed files and reuse unchanged
  declarations. Edits refresh affected locations, types, references and
  contract text. Import changes refresh the view even with unchanged source
  files. Rejected requests leave the previous snapshot available.
- The former Cargo benchmarks now run with `python3 scripts/benchmark.py SUITE`.
  Set `FAI_BENCH_COMPILER` to `bin/fai` in a complete release installation.
  The Fai runner measures native and JIT programs, warm workers, process
  memory, sorting, tree lookup and concurrency.
- Cross-language benchmarks verify a pinned independent Rust reference and
  use the selected OCaml compiler when available. Linux CI prepares the
  sources even with a sparse checkout.
- `scripts/performance.py run` verifies a pinned `main` revision, retains
  complete compiler kits and measures allocations with a separate runtime
  built with counters. Ownership and storage tests check allocator retention
  and task transfer.
- All six hosts bootstrap from the published 0.3.0-alpha installation.
  Run `python3 scripts/compiler.py fetch-producer` followed by
  `python3 scripts/compiler.py ensure --profile ci` for a development kit.
  `FAI_BOOTSTRAP_COMPILER` can point to the pinned installation's `bin/fai`
  (`bin/fai.exe` on Windows).
- The Cargo workspace contains only `fai-runtime` and `fai-clif-adapter`.
  `check-graph` checks target paths. The Fai SDK exporter checks source and
  library identities and reads the runtime layout, assertions and allocation
  counters from the linked archive.
- Installed command, editor and package regressions run as named Fai tests.
  They cover multibyte socket paths at the macOS byte limit and deterministic
  daemon disconnects. Host and benchmark tests check the formatting of
  assembled sources, including generated diagnostic and benchmark data.
- Tests compare `docs/ERROR_CODES.md` with compiler emissions and tooling
  definitions. Fault checks validate named test and property links before
  execution and account for inline contracts from compiler dependencies.
- CI runs native, compiler and integration suites concurrently. Cached native
  tools, verified bootstrap installations and nextest archives can be reused.
  The `ci` profile retains assertions and leak checks without debug symbols.
  Native properties are selected by module path.
- Package CI uses its own checkout and published compiler pin. It requires
  all selected JUnit reports. Run `python3 packages/ci/integrations.py PACKAGE`
  for local package integrations.
- Intermediate stacked PRs run lint and affected Linux suites. The lowest
  unmerged PR and the top retain macOS and Windows coverage in this release.
  The Release workflow's `build_only=true` option replaces the alpha
  qualification workflows for testing all six targets without publication.

### Removed

- The Rust compiler, bootstrap comparison and replay tools, test mappings
  and list experiment moved to the [Rust compiler archive](https://github.com/Krzysztof-Cieslak/fai-old).
- The `scripts/compiler.py build-tests` command and standalone Rust compiler
  cache are retired. Use `fai test` for named suites,
  `compiler/tests/NativeListTests.fai` for list emission and
  `scripts/qualify_compiler.py` for isolated rebuilds and benchmarks.

### Fixed

- Large HTTPS downloads, including `fai toolchain install`, preserve byte order
  and EOF checks when one socket read completes multiple TLS records across
  the receiver's plaintext buffer limit.
- `Env.args` replaces invalid native text instead of aborting the program.
- On Windows, JIT images, object caches, link responses and executables keep
  native separators in verbatim temporary and SDK paths. Git receives drive
  or UNC paths, extensionless outputs gain `.exe` and relative diagnostic
  labels use `/`. Daemon connections reserve space for a complete write in
  each direction.
- `fai daemon stop` reaps idle workers and releases their project directories
  and temporary files before acknowledging shutdown. A worker finishing a
  request cannot repopulate the closed pool.
- If the daemon disconnects after test submission, the CLI reports `FAI0008`
  and exits with status 3 without rerunning tests. A requested JUnit report
  records the lost result as an error.
- Closing the language server during project restoration no longer waits on
  an uninitialized metadata cache after cancellation.
- Range and on-type formatting preserve CR, LF and CRLF line endings and
  stop at the actual document boundary when the last line has no terminator.
- Concurrent builds preserve identical objects in the shared cache and replace
  damaged entries atomically. Windows retries busy file transfers without
  repeating compilation.
- Manifest errors cover the full span of unexpected Unicode characters,
  including in unsaved editor documents. Large lockfiles, vendor inventories
  and wide TOML arrays and tables use bounded stack space.
- `fai add` previews the selected workspace member even when another member
  has a lock graph for the same target. `fai add` and `fai remove` preserve
  unrelated fields and comments in dependency subtables, dotted assignments
  and inline tables.
- `fai add` and `fai vendor` report `FAI0825` if personal overrides change
  during preparation, preventing stale metadata writes. Check the active
  configuration and retry. `--no-local` still ignores personal overrides.
- Sorting benchmarks preserve 64-bit checksums on large custom inputs.
- `test_loop` supervises one daemon per workspace so exiting Windows clients
  cannot stop it. Cold samples include startup. The runner checks process
  identity and rejects local fallback, failures and empty selections.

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

**Upgrading from Fai 0.2:** Use the alpha's versioned installation script.
The 0.2.0 installer only understands the earlier archive format. Keep the
complete compiler directory together when moving it.

- Install both versions side by side. Use `fai +0.3.0-alpha check` in an
  unpinned project or pin the exact version. `fai toolchain default 0.2.0`
  restores the previous default. Upgrading the launcher preserves a newer
  alpha launcher while the stable channel tracks 0.2.0.
- An explicit `fai-version` must admit this prerelease. Use
  `^0.2.0 || 0.3.0-alpha` for a project tested with both. Omitting the
  requirement permits the selected local compiler. All repository packages
  now admit the alpha. Published tags retain their original constraints;
  use 0.2.0 for the published `json` 0.1.1 example.

### Added

- `fai build-info` reports the hashes of the Fai executable, native adapter
  and runtime SDK under `selfHosted`. An invalid installation stops with
  an error.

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

**Upgrading from Fai 0.1:** Run `fai upgrade` to select the latest stable
compiler. Update your project's `fai-version` requirement and any exact
toolchain pin to permit `0.2.0`. For the separately released libraries, use
`web` 0.2.0 and the other packages' 0.1.1 releases. Run `fai update` to refresh
dependency pins.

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

- `Bytes.find` and `Bytes.findIn` search for byte patterns, optionally within
  a bounded range. `Bytes.concatMany` collects chunks in one allocation.
- `String.splitOnce` splits at the first matching separator.
- `Net.sendMany` sends multiple buffers in bounded vectored writes. Custom
  `Net` instances must implement it.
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
- Return `Result` values containing concrete unions without a wrapper when
  every variant is free of observable cleanup. Preserve the ordinary layout
  for opaque representations and resource-bearing variants.
- Keep eligible `Result` values in registers when a branch selects a direct
  call or constructor and the next operation matches or returns the result.
- Let a busy single worker serve other tasks before reading from a TCP
  connection it just wrote to. Poll readiness more often during these handoffs.
- Park a single socket reader or writer without allocating a registration or
  a waiter list. Concurrent operations still wake together on readiness.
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
- HTTP delimiter searches use the native byte search engine, and request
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
- Use `String.splitOnce` in HTTP and URL parsing to avoid full split lists
  and reconstructed suffixes.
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
- Use `Net.sendMany` for managed plain-HTTP buffered responses.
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
- Use `Bytes.concatMany` to buffer HTTP bodies. Buffered sends join the head
  and body chunks once, preserving stream failures, checked lengths and chunk
  order.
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
- Fix crashes in mutually recursive functions whose parameters differ in
  type or number. Preserve a caller's borrowed values across the shared loop.
- Fix incorrect results from or-patterns that bind variables. Each alternative
  must bind the same names exactly once (`FAI2025`) with compatible types
  (`FAI3001`). Use `_` or separate arms for different names. Independent
  choices now share their arm body and avoid eager expansion during checking.
- Prevent exponential compiler memory use in `match` expressions with repeated
  list and other nested patterns. Multiple failure paths now share later arms.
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

### Changed

- Declare MIT licensing consistently across the compiler workspace and VS Code extension.
- Migrate dedicated source-package tests to named cases and properties, keeping
  inline examples and laws beside library implementations. Runtime scenarios now
  run through package test discovery, and provisioned PostgreSQL suites publish
  named JUnit results alongside their JIT/AOT checks.
- Run logging, regex, JSON, web, LLM, filesystem and process runtime scenarios as
  named Fai tests. Keep Python coverage for compiler diagnostics, independent
  OS/oracle checks, executable backends, relocation and terminal behavior.
- Give `fai test` Rust-style live results with source locations, grouped failure
  details, reproduction settings and timed summaries. Distinguish assertion
  failures, crashes, timeouts and blocked execution; add compatible JSON summary,
  configuration and location fields while preserving existing event identities.
- Scope independent release, performance and JUnit tooling changes to their
  validation lanes, and avoid native-runner queues for documentation-only CI.
- Validate isolated VS Code extension changes with TypeScript, grammar and VSIX
  checks instead of the Rust suite; retain editor checks for full compiler changes.
- Keep root and package documentation checks lightweight, and scope package
  test/integration edits without retesting unrelated production consumers.
- Compile only the Rust packages and target names needed by cross-platform CI,
  preserving its test policy and checking exact coverage against the full build.
- Reuse the compiler produced by CI's Rust test build for package and relocation
  checks, with profile-specific bundle identities instead of a second compiler build.
- Optimize CI test builds while retaining debug assertions, overflow checks,
  runtime leak guards, and the existing test selections.
- Limit package CI for workspace membership, overrides, and lock updates to affected
  packages and dependents while retaining whole-workspace locked validation.

### Fixed

- Allow bounded cold Windows PowerShell startup in installer archive tests while
  keeping validation failures and process timeouts fatal.
- Keep malformed JUnit timings and invalid report roots from crashing the CI
  summary renderer.
- Reserve daemon-test fixture directories atomically so reused Windows process
  IDs cannot reopen stale Git repositories from earlier tests.
- Keep socket readiness delivery atomic with failed I/O probes and waiter
  registration, preventing concurrent operations from losing an edge and hanging.
- Restore usable Rust dependency caches in CI instead of reusing empty legacy
  entries, and report compiled cache contents separately from cache-key hits.
- Discover authenticated draft releases before publication and resume a fully
  qualified release with its original tagged source and build artifacts.

## [0.0.1] - 2026-10-13

### Added

- Initial release.
