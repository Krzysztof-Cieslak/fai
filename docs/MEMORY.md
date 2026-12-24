# Fai — Design Memory

The durable design rationale for the Fai compiler: the **locked decisions** and
the **standing risks** — the "why" behind the code. Read it alongside
`AGENTS.md`, which carries the project conventions and a summary table of the
locked decisions.

- Conventions, repository layout, coding standards: `AGENTS.md`.
- CLI surface and the daemon protocol: `docs/CLI.md`.
- Error-code catalog: `docs/ERROR_CODES.md`.
- The language by example: the `samples/` directory.
- **Remaining and proposed work lives in the issue tracker**, not here.

Performance evidence distinguishes compiler mechanisms from deployment footprint.
Cross-language kernels have explicit algorithm/representation contracts and use
one compiler-independent peer executable per workload. Source-identical optimized
allocation controls establish changes from fusion, reset/reuse and scalar replacement.
The optional allocation counters measure Fai object requests and owned backing
separately; they exclude host temporaries and OS rounding and are not interchangeable
with OCaml GC heap statistics. Process RSS includes startup and runtime policy, is
measured over size/repetition curves with exact-binary floors, and does not produce
a compiler-memory win count. See `docs/BENCHMARK.md` for the versioned methodology.

Decision and risk IDs are stable and never reused; a gap in the numbering is an
entry that was folded into a later one (consolidated) or whose mitigation is
fully realized.

---

## Risk register

Standing and residual risks (fully-realized one-time integration risks are
retired; IDs are not reused).

| # | Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|---|
| R1 | Cranelift integration + linking harder than expected | Med | High | Driven early via a thin native slice on a tiny subset; runtime ABI kept minimal and stable. Realized; platform-specific codegen/link edge cases remain (tracked in #9, #10). |
| R2 | RC correctness (leaks / double-free), esp. with closures & existentials | Med | High | Plain RC first; a debug leak counter in every e2e test; precise reuse added only after green. Standing invariant. |
| R6 | Exhaustiveness checking bugs (rows/literals) | Med | Med | A known algorithm (Maranget-style); golden tests for false pos/neg. An unresolved/ill-typed pattern that left an arity-inconsistent matrix row once panicked the checker (#27); such rows are now lowered to a distinct unmatchable value and the matrix splits guard against short rows. |
| R8 | Scope creep from "AI-first" features | Med | Med | Effect rows are built (D115); extension/restriction remains a proposal (#36). The package system has a bounded design and pure metadata foundation (D160, #37); compiler integration proceeds through explicit package/source boundaries. |
| R9 | Docs drifting from implementation | Med | Low | Self-hosted check: `samples/` files are part of the test suite (DoD #6). |
| R11 | salsa API churn / version instability | Med | Med | Pin a version; wrap behind `fai-db` so the engine is swappable; keep query definitions framework-agnostic. |
| R12 | Incremental-cache correctness (stale results → wrong diagnostics) | Med | High | Incremental-vs-clean **verifier** in CI; content-addressed keys stamped with compiler version + flags; determinism is a locked invariant. |
| R13 | Span/position instability collapses incrementality | Med | High | Position-independent item tree + spans in a side-table; edit-churn test asserts "add a comment → near-zero recompute". |
| R14 | Daemon lifecycle: stale/version-mismatch, spawn races, memory growth | Med | Med | Version handshake + auto-restart; version-stamped socket path + spawn-lock; LRU eviction + idle-timeout shutdown. `stop`/`restart` are synchronous — they block until the prior daemon's endpoint refuses connections, so `restart` spawns a genuinely fresh daemon instead of reattaching to the one still shutting down. The Windows spawn clears inheritance on the client's std handles so the detached daemon no longer holds them open; the daemon e2e suite runs on Windows CI. |
| R15 | JIT'd user code crashes/hangs the toolchain | Med | High | Run in an isolated **worker process** with timeouts/resource limits; the daemon survives worker death. `run` *and* `test` both supervise isolated workers (D63–D65, D103). |
| R16 | Large mutually-recursive SCCs reduce per-def granularity | Low | Med | SCCs computed from actual references (usually small); consider a lint for accidental large cycles. |
| R18 | The editor grammars (TextMate, tree-sitter) re-encode the lexer/parser and drift from the canonical `fai-syntax` | Med | Low | The hand-written `fai-syntax` stays the single source of truth; grammars are highlighting/structure aids only, pinned with tests over `samples/` so drift fails CI. The TextMate grammar (in `editors/vscode/`) and its samples tokenization test (no `invalid`/unscoped spans) are realized (D103); the tree-sitter grammar (no `ERROR` nodes) remains a stretch goal to bound the dual-maintenance cost. Tracked in #31, #33 (#32 done). |

---

## Decision log

- Ordinary HTTP response heads use a pure, generic terminated text-pair encoder
  after response-local validation and field selection. It sizes the complete
  output with checked arithmetic and copies into one independent Bytes buffer.
  Formatting strings, label masks and row direction are supplied by the caller;
  the runtime contains no HTTP framing or validation policy. Classified rows can
  encode directly in reverse order without materializing another pair list.
  Inputs, including String views, are borrowed through the two traversals and
  retain immutable value semantics; scalar mask/direction arguments are consumed.
  Managed direct and pipelined responses share preparation. Exact known status
  and reason pairs use immutable status lines. Other reasons still undergo
  control-byte validation. For a body-bearing persistent reply with no fields
  or a sole `Content-Type`, validate its value and encode the original rows
  with a computed length suffix. Unusual framing, close and suppression rules
  go through full classification. No request data or rendered head is cached.
  Classify the response mode together with the status line and field list.
  A simple reply returns its complete wire size and owned chunks directly
  to either sender. Detailed preparation can instead return a deferred
  chunked stream or suppress the body entirely. A protocol error waits for
  field validation. Both paths preserve failures before a transport write,
  and a buffered body fails as a whole.
  Complete responses retain the head-plus-body byte count for admission.
  A negative sum signals overflow of the two checked nonnegative lengths.

- HTTP serving buffers small complete responses once pipelining is observed.
  A scoped writer may drain them while a later handler is blocked; handler order
  remains sequential, but socket write failures can be observed after later
  handlers have run. Queued and in-flight messages share a finite admission bound.
  Reads, informational replies, streaming producers, large responses and normal
  completion flush preceding output. Cancellation may abandon pending bytes and
  joins the writer. Response validation and rendering still happen per response;
  no response-head cache is introduced.
  Queue state holds one growing buffer in wire order, total outstanding count and
  a waiter flag. The sole producer registers for progress under that lock,
  then rechecks capacity or drain after each completion. The writer releases
  only its batch count. On failure it publishes the error and discards pending
  bytes before waking the producer. A flush never reserves a slot. Buffered
  requests use one flushing transport. After a drain, a fresh read without
  surplus resumes direct sending, retaining the writer for later pipelines.
  The writer moves out the current buffer before sending. Under the lock, the
  producer appends at most two chunks per small reply. Longer lists, including
  arbitrary runs of empty chunks, are coalesced before admission. The limits
  remain 16 outstanding replies and 4096 bytes per queued reply.

- Scheduled programs use runtime count operations that already skip immortal
  headers. A closed compact construction can therefore live in the native
  data section if every evaluated uniform slot is a tagged constant or a
  relocation to other immortal data. Wide Int literals use the ordinary box
  layout with an immortal count. Whole-cell field transfers can skip child
  acquisitions for this transitive permanent graph; a reset still returns
  no storage token. Each operand still runs in order. Scalar
  slots, dynamic pointers, reuse tokens and destination-passing loops keep
  ordinary construction. Serial fixed-shape decrements may omit the immortal
  guard and retain their original allocation policy.

- On x86-64 System V and AArch64 a monomorphic direct call may return two
  independently owned uniform tuple fields. Eligible fields are strings, bytes,
  lists, arrays, Prelude options and nested structural aggregates whose contents
  have no observable resource finalization. A matching pair parameter preserves
  the existing boxed return, allowing transfer or in-place reconstruction.
  Scalar conventions are unchanged. Direct callers own each result and release
  unused components. First-class wrappers rebuild a standard tuple. An exactly
  returned self-call can carry both owners through a loop under the scheduler.

- Direct calls may return monomorphic, resource-free `Result` values as a tag
  and uniform payload components. This extends aggregate scalar replacement
  across call boundaries without depending on callee bodies. Tuple and closed
  record payloads of two through seven uniform fields fit the eight-word native
  return budget. An immediately tested conditional can bind the same components
  locally across branches produced by eligible direct calls or constructors.
  A bounded scan checks branch tails. A local merge uses its own Result layout
  even inside a function returning a different shape. A selected result forwarded
  unchanged can instead flow directly into the function's return convention.
  The chosen branch retains its argument order, effects and independent owners.
  A caller owns each initializer it lends to the callee, including a direct
  reference to a top-level value. Ordinary and multi-result calls use the
  same operand ownership rules; temporary owners are released after all
  the result registers have been bound. Passing the same value to owned
  and borrowed parameters reserves an owner until the call returns, even
  when the consuming parameter comes first. An untyped payload alias gets its
  own identity for field offsets and scalar layouts, even if its source had
  a concrete type before the branch. Other reads preserve static relocations.
  Record fields use canonical label order. A Prelude `Option`
  qualifies only when its payload qualifies; the transport word has the
  standard slot representation. Forwarding a uniform field into another
  return convention uses the destination's representation, including
  unboxing a full-width `Int` and releasing its transport box.
  Ordinary record updates and unrelated local
  niche conversions retain their existing ownership boundaries. Uniform and
  first-class boundaries reconstruct ordinary Result and aggregate cells.
  The adapter combines the raw tag with the one-field header and passes
  the owned payload directly to the compact constructor. A split payload
  uses tag zero and the same constructor selection as ordinary uniform
  data. Four fields fit on System V x86-64 and AArch64, three on Windows
  x64; wider payloads still use a field array. Each branch consumes only
  its own words, with no change to reference counts or cell layout.
  A concrete union stays intact as one owned word in this transport. The
  proof checks all constructors of every reachable nonparameterized union,
  charging both types and variants to a finite budget. An active recursive
  edge reuses the enclosing obligation; the remaining fields and alternatives
  still have to pass. Generic and incomplete declarations provide no evidence.
  Opaque application unions use their real Fai fields in the return proof;
  the external native ABI cannot provide a nominal union. Embedded opaque
  placeholders are excluded unless explicitly identified as values: URLs,
  calendar data and immutable text pairs. A text-pair table retains only an
  immutable pair list or text and integer offsets. Its native range builder
  validates those offsets and can return the tag and owned table or error
  through the same native Result convention as checked UTF-8 slices.
  Local constructor reduction and borrowing use the same traversal, with
  opaque data and Prelude option support confined to return conventions.
  Resource-bearing
  results stay boxed: splitting a tag from its payload could otherwise release a
  resource before a later tag-only use. Generic and direct-Float payloads retain
  their established representation. Native foreign entries keep their original
  return transport, avoiding a redundant unpack/repack around host results.

- Private workspace/example projects declare `[package] publish = false`.
  They retain ordinary checking and execution but cannot be release candidates.
  Example-specific tests belong to those projects; public libraries do not depend
  on private helpers. The release workflow selects only publishable libraries.

- Diff alignment separates original equality from key/review equivalence.
  Myers reports minimal edit scripts, patience reports anchored scripts, and
  explicit work fallback reports coarse scripts. Unified export retains every
  original change regardless of review suppression. Patch application is pure
  and exact, with bounded opt-in relocation, ambiguity failures and explicit
  caller-owned path mapping; it never promises filesystem transactions. CLI/TUI
  example dependencies remain in their own nested package.

- The optional Unicode source package owns its Unicode version and generated
  tables rather than changing compiler string, regex or terminal behavior.
  Default grapheme/word segmentation, full case folding and normalization remain
  pure and bounded. Source-mapped transforms report exact original byte ranges
  per output scalar, including overlapping and nonmonotonic provenance; ordinary
  transforms omit that metadata. Official data and conformance inputs are
  checksum-pinned and shipped with their license.

- Decimal arithmetic normalizes coefficients and zero signs so numerical identity
  agrees with equality/hashing. NaN has one reflexive identity; numerical ordering
  explicitly places it after positive infinity. Exact-first arithmetic never
  rounds to satisfy resource limits, and exceptional arithmetic returns typed
  errors. Scale/significant-digit rounding reports mathematical inexactness.

- Decimal Float construction distinguishes preserving the binary value from
  preserving its shortest round-trip spelling. Native conversion compares exact
  binary64 midpoint values, and explicit budgets bound scratch arithmetic. JSON,
  YAML and SQL adapters live in a separate package; source spelling and SQL scale
  remain with their existing transport values rather than arithmetic identity.

- YAML documents use an ID-addressed node arena so aliases, cycles, tags and
  arbitrary mapping keys remain finite syntax data. Core-schema projection is a
  separate checked operation: it enforces string keys and unique explicit names,
  rejects cycles and budgets expanded visits. Custom tags use explicit pure
  handlers, never native object construction; merge keys are an opt-in extension.

- YAML decoding preserves original UTF-8/16/32 byte locations while normalizing
  source line breaks for parsing. Numeric values remain exact until native
  conversion. Normalized application output preserves map insertion order and
  quotes strings; graph output preserves tag/alias semantics without promising
  comment or presentation round trips. Conformance pins a published upstream
  data release and accounts for every case through JIT and AOT.

- ARM64 Windows AOT objects use absolute symbol slots with COFF address
  relocations. Imported and local data/function addresses take the far-address
  path because the object backend does not encode ARM64 GOT/page relocations for
  COFF. PE linking and loader relocation retain normal executable relocation;
  ELF and Mach-O keep position-independent symbol addressing.

- Semantic versions retain canonical unbounded decimal components and exact
  prerelease/build identifiers. Parsing is strict, with lowercase-v tags handled
  explicitly. Complete identity includes build metadata; semantic precedence does
  not. Core bumps always increment the selected component and reset lower ones;
  both bumps and release remove prerelease and build metadata.

- Semantic requirements use Fai's explicit full-version dialect over the general
  library's numeric domain. Comparator and alternative deduplication preserve
  per-alternative prerelease eligibility. Selection keeps original values and
  resolves equal precedence by input order. Compiler-package compatibility is a
  separate validation layer enforcing unsigned-64 cores and no build metadata.

- Glob matching uses immutable byte automata with forward epsilon edges and
  explicit state budgets. Ordinary wildcards stay within components; recursive
  stars and non-nested brace alternatives compile without text expansion.
  Candidates preserve Unix filename bytes and Windows UTF-16 via WTF-8.

- Ignore parsing and evaluation follow Git's rule semantics independently of
  ordinary glob syntax, preserving original source locations, precedence and
  excluded ancestors. Traversal discovers rules only inside its explicit root,
  skips rule-file symlinks, and keeps caller overrides above discovered rules.
  Sorted depth-first discovery preserves committed state and separate cleanup
  errors through the standard directory walker's scoped lifetime.

- Source-package workspace manifests and locks are package CI inputs. Their
  changes select affected roots and consumers, falling back to the whole workspace
  for unscoped changes. Locked resolution validates all declared platform graphs
  before package operations, rejecting malformed or stale metadata without repair,
  including when no package remains selected.

- Binary-to-ASCII encoding is a pure optional source package covering the RFC
  4648 alphabets. Standard Base64 and Base32 default to complete padding;
  Base64Url defaults to unpadded input/output. Padding policies are explicit and
  unused bits must be zero. Hex defaults to lowercase output and mixed-case input;
  Base32 case folding is opt-in and never substitutes visually similar digits.

- Encoding feeds use immutable snapshots retaining one bounded group and scalar
  offsets. Decode feeds return complete validated prefixes alongside sticky errors;
  finalization observes the snapshot, validates its tail and does not mutate aliases.
  Error locations and collected prefixes are independent of chunk boundaries.
  Whole-buffer wrappers collect through the same core and return all-or-error.
  Existing source-package consumers share this codec through manifest dependencies
  and explicit module imports;
  the embedded HTTP helper is checked for matching standard Base64 output.

- Compiler releases are manually dispatched and identify one immutable annotated
  tag, source commit, Cargo version, and changelog section. All six native
  Linux/glibc, macOS, and Windows/MSVC x86-64/ARM64 targets qualify before release
  publication. Compiler and installer archives retain final-byte checksums and
  build identities. `changelog.md` covers every compiler/runtime/tooling/std
  change; source packages under `packages/` retain independent histories.
- The public `fai` executable is a native selector over side-by-side compilers.
  `update` manages dependencies, `upgrade` selects the stable compiler globally,
  and `installer upgrade` upgrades the selector. Exact project pins remain hard
  constraints, downloads are explicit, and the existing inventory format remains
  readable by older compilers. Managed ownership receipts and in-use leases govern
  atomic installation and removal. Windows uses native fibers for its migratable
  scheduler stacks, including ARM64, with explicit unwind-on-drop behavior.

- SQL UUIDs use the standalone Uuid.Uuid value through a transparent SqlUuid.Uuid
  compatibility alias. Legacy canonical parsing and String errors are preserved.
  SQLite UUID storage remains canonical text; PostgreSQL binary UUID results
  decode directly from network-order bytes without a text intermediate.

- UUIDv4/v7 generation uses explicit Crypto.Entropy and Clock capabilities with
  exact response-length checks. UUIDv7 is stateless: same-millisecond suffixes
  are random, and clock rollback is preserved rather than clamped. Timestamp
  validation precedes entropy access; provider failures retain their cause.

- UUIDs are opaque network-order 16-byte source-library values. Equality, ordering
  and hashing cover all bits, and ordering agrees with canonical lowercase text.
  Parsing preserves every syntactically valid value independently of variant or
  version; v4/v7 construction validates its own layout and timestamp inputs.

- Ordinary package integration programs are declared in package-local `ci.json`
  metadata and executed by a generic JIT/AOT runner using the pinned release.
  Arguments, environment, output checks and commit-pinned data fixtures remain
  with the package. These edits select affected package checks; changes to the
  package runner, classifier and workflow select the entire workspace.

- CSV field and record accumulation use reversed lists plus one materialization.
  This keeps append work linear across immutable parser states, including when
  earlier states retain shared prefixes.

- CSV streaming uses typed pull readers and explicit step functions, preserving
  source/callback errors and committed progress. Scoped file operations retain
  native and close failures without losing completed work. Native Fai fixtures
  exercise the same source package through JIT and AOT on each platform.

- CSV output uses an immutable record-at-a-time writer. It validates complete
  encoded lengths before allocation/output, preserves byte values and text BOM
  content, and distinguishes per-record, streaming-total and buffered-output
  budgets. Typed encoders preserve a validated column order.

- CSV decoding uses explicit text or byte field readers composed into row
  decoders. Missing, empty and invalid fields remain distinct; null conventions
  and trimming are opt-in. Row composition accumulates bounded errors and allows
  extra columns unless exact consumption is requested.

- CSV text and byte APIs have distinct opaque record/parser types. Header policy
  is explicit; normalization retains original fields and checks resulting name
  collisions. Whole-input budgets include input headers, while incremental
  parsing retains only the current record and its bounded field buffers.

- CSV uses one pure byte-oriented parser with separate text validation. Parser
  snapshots are immutable, feed stops at one record, and source spans retain
  original syntax. Width is strict by default; whitespace and embedded line
  endings are preserved. EOF and resource limits are explicit.

- Configuration integration remains in Fai: a scoped temporary-directory fixture
  verifies files, environment and CLI precedence under JIT/AOT. CI supplies only
  the inputs and commands. The TOML corpus is pinned and checked for full coverage;
  dotenv location tracking advances incrementally across entries.

- Typed configuration decoding distinguishes native scalar kinds from unparsed
  textual overrides. Defaults apply only to absence. Applicative decoders collect
  bounded independent errors and check unknown fields at each object boundary;
  source-relative path decoding uses the winning file's directory explicitly.

- Configuration layers are explicit, immutable and later-wins. Tables merge;
  arrays/scalars replace. Named environment bindings preserve missing versus empty
  input and reject overlapping target paths. Optional file loading skips only
  NotFound, uses an explicit base, and preserves native/parser failure details.

- Dotenv has an explicit literal dialect: optional export, ASCII environment
  names, unquoted comments, literal single quotes and a small double-quote escape
  set. Duplicate names fail with both locations; interpolation is not implicit.

- TOML documents preserve source spans and table-definition state independently
  from their values. Explicit traversal frames bound native stack use; normalized
  output sorts keys and uses TOML 1.1 inline containers. The conformance runner is
  itself Fai and verifies both parsed values and normalized-output round trips.

- TOML is a pure source library. Temporal tokens retain precision and spelling
  separately from checked conversions into standard date/time values. Integer
  overflow fails; decimal Float conversion uses the checked JSON number machinery.

- Regex split counts intentionally preserve the untouched final tail, separately
  from result/output budgets. Native text boundary checks use the runtime String
  invariant rather than revalidating the full input at every cursor step. Tests
  cover native cache lifetime, cross-module cutoff, effects and JIT/AOT behavior.

- Native Boolean control flow may forward an immediately tested, single-use
  binding into shared true/false branch targets. A bounded analysis rejects shared
  or captured values and intervening operations; the decision tree evaluates
  effects, traps and ownership operations in their original conditional order.
  Materialized results retain the normal tagged Bool ABI.
  When both arms of a Boolean value already have native predicates, a join
  preserves that predicate for local reuse and rebuilds the uniform tag once.
  Unknown call results retain their value merge, avoiding unnecessary conversion;
  first-class calls, stored values and loop-carried values retain their normal ABI.

- Checked UTF-8 range extraction borrows its source String and copies the selected
  bytes into an independent result. Its native borrowed entry still consumes both
  scalar indices; the owned entry releases its source for uniform callers. This
  avoids retain/release pairs in repeated extraction without changing range
  validation, error values or the result's lifetime.
  Primitive borrow inference and ownership insertion share per-argument contracts:
  a borrowed first operand no longer implicitly lends consumed scalar indices.

- Byte-pattern search borrows the input and pattern while consuming both scalar
  bounds. `Bytes.find` searches the whole buffer; `Bytes.findIn` clamps a half-open
  range and returns an absolute byte offset. Empty patterns match the clamped
  start, except that reversed clamped ranges have no match. A standard-library-private
  String-pattern entry shares the same engine, avoiding conversion allocations
  for literal protocol delimiters. HTTP retains checked fallback scans for
  unproven internal ranges and filters validated ASCII header initials before
  lowercasing names for protocol metadata.
  Typed native calls pass raw bounds and return a raw signed offset. Converting
  a uniform bound releases a full-width box once. Single bytes use `memchr`;
  patterns up to eight bytes test at most two candidate starts before passing
  the remaining suffix to `memmem`. If the first byte already matches, scanning
  for the final byte helps with repeated prefixes. A failed candidate rules out
  only its own starting position. Both entry ABIs use the same range rules.

- Native Result decomposition is opt-in through the primitive ABI catalog. A
  portable C entry returns the raw tag and writes one owned payload to an aligned
  caller slot; only primitives whose payloads have no observable finalization may
  opt in. Scalar replacement tracks the components through inspection and
  reconstructs ordinary values at storage and first-class boundaries. Checked
  UTF-8 slicing is the first consumer; its validation and payloads are shared with
  the boxed native entry points.

- Regex replacement text is literal unless compiled as a capture template.
  Template references are validated before matching and bind to one regex schema.
  Callback replacement processes original-input matches once in order, forwards
  effects, and reports typed failures with prior replacement count and byte span.

- Regex iteration uses immutable cursor state, never an observable mutable native
  iterator. Advancing scalar checkpoints avoid prefix rescans. Empty matches obey
  native iteration policy; collection limits distinguish exact exhaustion from an
  additional result, and folds retain committed state on callback/search failure.

- Text regex matches expose both Unicode-scalar and UTF-8 byte coordinates, while
  binary matches expose byte coordinates. Search offsets retain full-input anchor
  context. Match values retain their inputs; extraction and detached results make
  independent copies. Unknown captures are errors, distinct from nonparticipation.

- Compiled regular expressions are pure native values identified by their pattern
  and fully specified options, never by a native address or search-cache state.
  The typed RegexEngine bridge separates text and binary calls; whole-input mode
  anchors the parsed expression. Private scratch leases have bounded retention.

- Compression is an optional source package over a minimal embedded native
  bridge, not a new effectful foreign boundary. Snapshots compare/hash by content
  and update only under exclusive ownership. Canonical independent-history 64 KiB
  encoder blocks keep comparable state bounded without replaying prior input;
  caller chunking does not alter encoded output. The decoder retains its fixed
  DEFLATE history and validates each gzip member. Limits are cumulative across
  members; streaming bytes are provisional until successful EOF validation.
  Typed source/callback failures and committed fold state remain separate.

- Logging capture is a bounded effectful collector, while preparation and
  formatting stay pure. Failure kinds and per-sink receipts distinguish filtering,
  completed calls, acknowledged queue admission and uncertain output. Queue
  snapshots expose bounded accounting so backpressure and lifecycle tests use
  state handshakes rather than scheduling guesses.

- Queued logging uses acknowledged admission with a shared lifetime/credit gate,
  not the success-less Channel.send return. Accepted bytes include in-flight
  records; flush barriers share bounded slots. Shutdown retains counts and the
  first output failure, abandons pending work on cancellation/deadline, and joins
  in-flight output without automatic replay.

- Logging outputs own line framing. File outputs borrow a writer or scope one
  explicitly and preserve callback/cleanup failures. One native write carries a
  complete record. Console completion reflects its existing unacknowledged write
  contract; application logging does not invent an OS delivery guarantee.

- Loggers are explicit effect-carrying values. Filtering precedes lazy entry
  construction and timestamp reads; a record and its timestamp are shared across
  destinations. Checked delivery remains available beneath a Unit-returning
  best-effort facade with an explicitly supplied error handler.

- Structured logging is an optional source package with pure records, filtering,
  field merging and formatting. Context layers use later-value precedence; the
  versioned JSON envelope keeps user fields separate from metadata. Validation
  bounds encoded UTF-8 size and tree work before rendering.

- Atomic writes use an exclusive temporary sibling and explicit rename policy.
  Visibility-only, file-sync and file-plus-directory-sync modes are distinct.
  Results retain commit phase separately from callback, native and cleanup
  failures; a failure after replacement never implies rollback. Portable
  permission preservation copies mode/read-only attributes, not ACLs or ownership.

- Temporary resources are exclusive native creations, with private Unix modes,
  explicit parent directories and owned cleanup. Persisting closes initial writer
  aliases and transfers the directory entry only after a successful rename.
  Failed transfers remain owned. Native recursive deletion does not traverse
  symlink targets; its individual OS traversal is not cancellation-interruptible.

- Directory traversal uses an explicit frame stack, scoped native cursors and
  ancestor-only cycle detection. Entry, depth and open-directory limits are
  explicit. Native order streams; sorted order buffers each bounded directory.
  Early stop and callback/IO failure retain the last committed accumulator.

- Directory entry names retain their native encoding through enumeration and
  reopening. Metadata carries native identity and nanosecond timestamp values.
  Renaming without replacement uses native atomic no-clobber operations; copy
  checks the opened handles' identities before truncating an existing destination.

- Filesystem APIs consistently use native Path values and structured errors.
  File handles have shared closed state: explicit close expires all aliases,
  and a failed final writer flush does not leave an open handle. Scoped helpers
  preserve callback and cleanup errors under cancellation-masked cleanup.

- Native paths are immutable opaque byte-backed values preserving every Unix
  filename byte and Windows UTF-16 code unit. Text conversion rejects unrepresentable
  names; diagnostic display escapes them. Lexical operations are pure and
  platform-native, equality is spelling-based, and resolution takes an explicit
  absolute base without reading a process or per-drive working directory.

- Kind inference does not inspect declarations for argument-free type references:
  there are no parameter slots to classify. This avoids recursively rescanning
  imported monomorphic alias graphs while preserving effect-kind propagation for
  actual type applications and incremental cache cutoff for unrelated edits.

- The coding-assistant example owns its model/tool loop and capability grants.
  File and process tools are explicit typed handlers, conversations persist as
  versioned provider-native data, and interrupted tool work is not automatically
  replayed. CI exercises deterministic local providers and real application
  resources through JIT and AOT rather than depending on live model responses.

- LLM retry policy is explicit and conservative: selected rejected HTTP statuses
  can retry before event delivery; ambiguous transport failures and exposed
  streams are not replayed. The overall deadline encloses all attempts and delays,
  with cancellation-masked publication preserving the final partial response.

- Model tool definitions are pure wire data; executable handlers live in a
  separate effect-carrying registry and run only on explicit application calls.
  Arguments decode before invocation. Structured output parses complete answers
  and retains non-answer outcomes and the original provider response.

- Anthropic streaming retains indexed content blocks and thinking signatures.
  Usage updates replace cumulative counters. Tool JSON is validated after the
  terminal outcome is known, so truncated arguments never become executable calls.
  Provider-native continuation data is replayed without cross-provider coercion.

- Native model adapters separate pure request/event codecs from scoped transport.
  OpenAI Responses retains opaque output items for client-owned continuation,
  explicitly disables storage by default, and reconciles final snapshots without
  duplicating streamed text. Premature EOF is distinct from normal completion.

- LLM conversations preserve provider-native continuation items alongside typed
  text, image and tool data. Requests remain pure and model IDs stay open strings.
  Typed schemas pair their wire shape with local decoding; refinements remain
  explicit local checks, and nullable fields do not silently become optional.

- Stateful SSE folding retains application state and typed consumer failures
  independently of transport failures. A scoped worker publishes its final state
  under cancellation-masked cleanup; callers recover it after deadline or
  cancellation. Non-success response bodies have an explicit preview bound.

- Process stdio policies are explicit per descriptor: piped, inherited or
  discarded. Only pipeline boundary descriptors and stage stderr can change mode.
  Inherited streams retain OS byte behavior and do not populate captured output.
  Partial startup errors retain already-started stage exit statuses.

- Process pipelines connect adjacent stages with native pipes, start consumers
  first, and close unused inherited endpoints promptly. Capture observes final
  stdout and each stage's stderr, with all exit statuses retained in declaration
  order. Success policy is explicit: all stages or last stage. Partial startup
  and infrastructure failures stop the complete managed scope.

- Process streaming owns one sequential output consumer and an independent input
  producer. Their effects propagate through ordinary function arguments. Stopping
  output consumption initiates scoped shutdown. Streaming previews have a separate
  bound from captured execution. Manual child aliases expire at callback return;
  UTF-8 line decoding is pure, incremental, and bounded per line.

- The source process runner separates pure command descriptions from execution.
  Captured output retains binary data and ordered per-stage statuses. Nonzero
  exits are data until explicitly checked. A bounded capture limit returns a
  typed failure and partial output; cleanup failures remain separate. A small
  effect-carrying record supplies test doubles without invoking native effects.

- Native process execution is an explicit `ProcessHost.Process` capability.
  Command construction is pure; execution owns scoped process groups/Jobs and
  bounded byte pipes. Native supervisors multiplex cancellable I/O independently
  of the general blocking pool. Exit codes remain data, distinct from launch/I/O
  failures, and exit observation is distinct from output EOF. Monotonic operation
  and post-exit drain deadlines are configurable. A process effect accounts for
  external execution; child programs do not inherit Fai's static effect rules.

Initial design decisions (summarized in the locked table in `AGENTS.md` §3):

- **D1 Backend:** Cranelift native codegen (over interpreter / bytecode VM / LLVM
  / transpile). Rationale: native speed with fast compiles; avoids LLVM build cost.
- **D2 Memory:** Perceus-style reference counting. Rationale: strict + pure ⇒
  acyclic heaps ⇒ no cycle collector; enables in-place reuse.
- **D3 Generics:** uniform boxed representation + dictionary passing (no
  monomorphization by default). Rationale: protects compile throughput; no code
  bloat. Monomorphization is an opt-in optimization (tracked as a proposal, #16).
- **D4 Effects (effect rows since added — see D115):** capabilities as explicit
  values (interface instances from `main`). Type-level effect rows were
  initially left out (simple, auditable, implementable then; rows layered on
  later) and are **now built** — every arrow carries an effect row of the
  capabilities it uses, required on public signatures (D115).
- **D5 Signatures:** Haskell-style explicit signature on its own line above each
  `public` binding; signatures are checked, not trusted.
- **D6 Layout:** indentation-significant (offside); one canonical layout pinned
  by `fai fmt` (2-space indent).
- **D7 Type variables / equality:** F#-style `'a`; `=`/`<>` (parser
  disambiguates `=` binding vs. equality by position).
- **D8 Tuples:** structural; value `(a, b)`, type `'a * 'b`.
- **D9 Records:** **structural with row polymorphism**; lacks constraints (no
  duplicate labels); `type X = { ... }` is a transparent alias; extension/
  restriction is future work (tracked as a proposal, #36). Rationale: better
  inference + row-polymorphic capability least-authority; reuses evidence-passing
  machinery.
  **Openness:** record type annotations are **closed by default** (`{ x : T }`);
  `{ x : T | _ }` is anonymous-open (common case), `{ x : T | 'r }` names the
  tail only to thread it to the result. Chosen over open-by-default (which would
  invert the default for data records/literals and still need named rows for
  updates) and over width subtyping (incompatible with principal HM inference).
  Governs written signatures only; inference is unchanged; no subtyping.
  **Patterns mirror this (P-A):** `{ ... }` closed (names all fields),
  `{ ... | _ }` open (ignore rest; required for row-poly scrutinees); binding a
  pattern tail (restriction) is future work (#36). Chosen over always-open
  patterns so `{ ... }` means the same thing in types and patterns.
- **D12 Contracts:** **first-class `example`/`forall` declarations** (peers of
  `let`), placed immediately after the binding they describe, *not* a doc-comment
  extension. Rationale: symbols inside contracts resolve via normal name
  resolution (real diagnostics, types, LSP), laws can span multiple functions,
  and it is simpler to build than embedding checked code in `///` comments.
  `///` stays human prose. Considered and rejected: contracts inside `///`
  (doctest-style) — murky scoping + lexer/formatter complexity.
  Separator is `:` (`example: e` / `forall xs: e`); `=` was rejected because
  contract bodies are usually equalities, which would put two `=` on one line.
  Contracts are **pure**: capability-valued expressions are rejected, and the
  inferred execution-effect row must be closed and empty. Invoking a closed
  helper or an effect-carrying suspension is checked even when its endpoint
  types contain no capability value. Residual pure application rows close at
  finalization, but effects forwarded from binders stay unknown and cannot prove
  purity. `FAI6004` identifies the effectful application; latent function/method
  bodies do not contribute execution sites until invoked. Merely holding an
  unused effectful function remains pure.
- **D13 Interface instances:** construct with **`{ Name with <methods> }`** (ML
  method sugar `m args = …`); the OO `new` and the "object expression" term are
  dropped, but the braces are kept so it mirrors record update `{ r with … }`.
  Instance names follow lexical scope and may be qualified across nested modules
  and files; their visibility is checked just as for interface type references.
  Interfaces stay **nominal**. Rationale: reads as FP (a named dictionary of
  functions) while keeping clear identity and diagnostics; no implicit instance
  resolution exists (interfaces are explicit values), so nominal identity isn't
  needed for dispatch. Rejected: bare `Name with …` (no braces), tagged record
  `Name { … }`, and full structural collapse to record-of-function types (would
  remove the interface concept). Notes: `{ … with … }` is disambiguated by its
  head (interface name → instance; record expr → update), and from `match … with`;
  instance methods don't see sibling methods as bare names.
- **D14 Incremental engine:** **salsa** as the compiler spine from the front-end
  milestones (not deferred). Every phase is a memoized query in `fai-db`;
  parse produces a **position-independent item tree** with spans in a side-table
  so trivial edits cut off early; granularity is per-def/SCC. salsa is pinned and
  wrapped behind `fai-db` so the engine is swappable. Rejected: hand-rolled
  engine (subtle, risky) and deferring incrementality to a late milestone
  (painful retrofit — query boundaries touch every crate).
- **D15 Runtime topology:** a per-workspace **daemon** (`fai-server`) holds the
  hot DB; the CLI is a **thin client** over **MessagePack-encoded JSON-RPC 2.0**
  (length-prefixed; unix socket / named pipe; `0600`; version-stamped path). LSP
  stays standard JSON. Stateless requests; cancellation on input change;
  **file-state sync** by incremental disk scan + optional client dirty-set;
  hypothetical overlays deferred. Full spec in `docs/CLI.md` §7. Rejected: text
  JSON-RPC on this link (binary is more compact for large dumps; a JSON tap keeps
  debuggability), stateless-CLI-only (no warm DB), and FS-watch (race-prone with
  agents).
- **D16 Execution:** **JIT** (Cranelift) for `run`/`test`/contracts — no link on
  the inner loop — and **AOT** for `build`. JIT'd user code runs in an isolated
  **worker process** (crash/timeout safety; capability sandboxing); stdio is
  streamed over the protocol.
- **D17 Caching:** local **content-addressed artifact cache** — `object_code`
  keyed by `hash(rc(Def)) + target + compiler-version` — designed so a
  shared/remote cache layers on later (#15). Determinism makes this sound; an
  incremental-vs-clean **verifier** runs in CI.
- **D18 Code intelligence:** a **read-only** `fai query` surface (namespaced),
  sharing the `fai-ide` engine with the LSP; addressing by name path or
  `file:line:col`; JSON by default; best-effort under errors. **No write/refactor
  commands** (no `rename`/`fix`) — agents perform edits themselves. Full command
  reference in `docs/CLI.md`.

Cross-cutting conventions (workspace, spans, diagnostics, the database seam):

- **D19 Edition & toolchain:** Rust **edition 2024**, toolchain pinned to
  `1.96.0` (`rust-toolchain.toml`); `resolver = "3"`; `Cargo.lock` committed.
  Canonical formatting pinned via `rustfmt.toml` (`use_small_heuristics = "Max"`).
- **D20 Lints:** denied workspace-wide in `[workspace.lints]` — `warnings`,
  `unsafe_code`, `clippy::all`. `unsafe_code` is `deny` (not `forbid`) so `fai-db`
  can carry salsa's macro-generated `unsafe impl`s via a scoped crate allow; the
  query-defining phase crates (e.g. `fai-syntax`) scope the same allow for salsa's
  `tracked`/`Update` macros (still no hand-written unsafe). `missing_docs` is
  **not** denied (it fights
  macro-generated public items); docs on public items stay a convention.
- **D21 Tooling error codes:** the **`FAI0xxx`** range is owned by the
  tooling/driver layer (`fai-driver`): `FAI0001` not-implemented, `FAI0002`
  workspace/I/O. Codes live as per-crate `CODES` slices; `fai-tests` aggregates
  them for the format/uniqueness catalog test.
- **D22 Span model & source authority:** `fai-span` is engine-agnostic
  (`SourceId`, `ByteOffset`, file-relative `TextRange`, file-qualified `Span`,
  `LineIndex` with 1-based **character** columns). The salsa `SourceFile` input is
  the **authoritative** source text; rendering resolves spans through the
  `SpanResolver` trait (impls: `SourceMap` for tests/one-shot, `DbSpanResolver`
  backed by the database). Machine output uses **workspace-relative** paths.
  CLI position targets use the inverse of the same Unicode-scalar mapping,
  backed by the cached line-start table. Zero and out-of-range coordinates are
  rejected; end-of-line and EOF coordinates are valid boundaries. This keeps
  reported diagnostic locations reusable as query targets without changing byte
  offsets or the LSP's separately negotiated position encoding.
- **D23 Diagnostics flow:** deeper phases emit into the salsa **accumulator**
  `Diag`; callers collect at the boundary. One model, two renderers (human +
  JSON wire schema, `schemaVersion = 1`); output is ordered deterministically by
  `(file, byteStart, code)`.
- **D24 Database shape:** a single `#[salsa::db]` trait `Db` plus the concrete
  `FaiDatabase`, both in `fai-db`; downstream phases add tracked *functions* over
  `&dyn fai_db::Db` rather than new DB traits. `fai-db` and the query-defining
  phase crates depend on `salsa` directly (its macros resolve `salsa::` from the
  crate root); other crates use `fai-db`'s re-exports. Identifier interning
  will use a separate non-salsa `Symbol`; salsa interning is reserved for derived
  keys.
- **D25 Client seam:** driver command entry points take `&dyn Db` and return a
  `CommandResult` the CLI (and, later, the daemon) renders; envelope schema types
  live in `fai-driver`. The CLI is in-process-testable via
  `fai_cli::run(args, out, err) -> exit_code`. Tests/e2e + the incremental
  verifier live in the `fai-tests` crate (the literal top-level `tests/` from the
  original layout became `crates/fai-tests`).

Syntax front end (lexer, layout, parser, AST, formatter, incremental queries):

- **D26 Identifier interning:** a non-salsa `Symbol` wrapping `lasso::Spur`,
  resolved through a process-global `LazyLock<ThreadedRodeo>`, homed in
  `fai-syntax` (`lasso` added to `[workspace.dependencies]`). Keeps `Symbol` a
  `Copy` value with no `'db` lifetime, so the item tree is a plain `Eq` value and
  early cutoff stays sound within a process. Rejected: a db-scoped interner
  (forces `'db` through the lexer/parser) and hand-rolling (lasso is mature).
- **D27 Syntax tree & firewall:** per-category **arena AST** (`Expr`/`Pat`/
  `Type`/`Item` with newtyped ids) carrying **inline file-relative spans**. The
  incremental firewall is the **span-free item tree** (the value semantic queries
  depend on) plus `ItemId` = arena index as the stable id; the "AstId map" is
  `parse` output indexed by `ItemId`. Inline spans cost nothing incrementally
  because the firewall is the item tree, not the syntax tree. Per-body
  local-arena lowering (for body-level cutoff) is deferred (future work).
- **D28 Lexer:** emits **significant tokens** (`{ kind, range }`) plus a side
  `Vec<Comment>` (`Line`/`Block`/`Doc`); no whitespace/newline tokens (layout
  derives line/column from `LineIndex`). Character-literal vs type-variable is
  decided by **try-char-then-backtrack** (the documented "char when it closes,
  else type var" rule). Numeric grammar is full: decimal/`0x`/`0o`/`0b` integers
  with `_` separators and floats with optional fraction/exponent (a trailing
  identifier char is an invalid-suffix error). Escapes (string & char):
  `\n \t \r \0 \\ \" \' \u{…}`. Unicode escapes are validated as scalar values
  (U+0000–U+10FFFF excluding U+D800–U+DFFF), with invalid values reported as
  `FAI1006` before lowering. Block comments **nest**; `///` is a distinct
  doc-comment kind.
  Integer magnitudes are bounded by `u64::MAX` in every radix and rejected as
  `FAI1005` during lexing when larger. Syntax and Core share an allocation-free
  decoder: accepted values retain their signed 64-bit bit pattern, and a leading
  minus wraps like subtraction, including in non-decimal patterns. Failed
  decoding in error recovery lowers to an error placeholder, never a valid zero.
- **D29 Layout:** a restricted **offside pre-pass** turns indentation into
  virtual `LayoutOpen`/`LayoutSep`/`LayoutClose` tokens so the parser stays
  layout-agnostic. A new line at the block's reference column starts a new item
  unless its first token is a **continuation token** (an infix operator, `else`,
  `then`, or `|`); greater indent continues, lesser closes. Blocks open after the
  module header, `=`, `->`, `then`, and `else` (when the next token begins a new
  line); a block body must indent strictly past its enclosing block (`FAI1021`).
  Tabs count as one column (quiet) and are normalized by `fai fmt`. Not the full
  Haskell layout algorithm — the canonical formatter normalizes input.
  Token positions use a forward-only cursor rather than rescanning each token's
  line prefix. Line tracking visits each byte once and Unicode-scalar columns
  are computed lazily only at relevant offside boundaries; bracketed/inline
  tokens need no column calculation. Long lines take linear work and constant
  position-tracking memory, guarded by deterministic scan counts and reference-
  index properties covering Unicode and CRLF.
- **D30 Parser & AST shapes:** Pratt expression parsing, precedence tight→loose
  `.` > application > unary `-` > `* / %` > `+ -` > `:: ++` (right) >
  comparison/equality (left) > `&&` > `||` > `>>` > `|>`. Curried `App`; flat
  `Block { stmts, tail }` (sequential, non-recursive local `let`s); explicit
  `Paren` nodes; literals stored as their raw lexeme; `else` required; patterns
  limited to var/`_`/tuple/paren; types are var/con/app/arrow/tuple (record types
  added later). The binding `=` is consumed by the declaration parser, so `=`
  in expressions is always equality. **Error nodes in every category** with
  multi-level recovery (synchronize on layout `Sep`/`Close` and item keywords).
  A successful declaration must end at a layout boundary; trailing significant
  tokens are reported as `FAI1020` before recovery discards them. This applies to
  nested modules, local bindings, and interface methods as well as file-level
  declarations. The formatter refuses such malformed files without overwriting
  them, and recovery still parses later declarations.
  Native-stack use is bounded by 128 recursive grammar layers and 256
  expression/type-tree layers, including trees built by iterative operator,
  application, and field loops. Excess depth reports `FAI1023`, skips the rest
  of the top-level declaration in linear time, and unwinds through a virtual
  EOF before resuming. Layout-only wrappers do not consume an extra layer, so
  canonical formatting preserves boundary acceptance.
  `public` is accepted on signature and binding items; sig↔binding association and
  the "public needs a signature" rule belong to name resolution and the type
  system. A reserved-but-unimplemented construct (`type`, records, `match`,
  `interface`, nested `module … =`) emits **`FAI1030` "not yet supported"** and
  recovers, going dormant as those constructs landed.
  The module header is required, first, and the single top-level module
  (`FAI1022`).
- **D31 Comments:** attached **fine-grained to all nodes** via a per-category
  side-table keyed by node id (no node-struct bloat), placed Prettier-style
  (enclosing node → preceding/following sibling → same-line ⇒ trailing, own-line
  ⇒ leading, none ⇒ dangling). In the canonical formatter an **own-line comment
  forces its surrounding group to break**, so a commented construct never
  collapses. Doc is *derived* from leading `///` entries.
 - **D32 Formatter:** `fai-fmt` is a **pure crate** (`format_module(&ParsedModule)
   -> String`) lowering the AST to a Wadler/Prettier **document IR** printed at
   **width 100**. It is **fully canonical** — input line breaks are ignored and
   the AST carries no layout hints — collapsing anything that fits and using fixed
   broken shapes otherwise (blocks always multi-line; branches via `then`/`else`
   blocks; a **collection that overflows the width wraps one item per line** with
   a dangling close delimiter and **no trailing comma** — value lists `[…]`,
   arrays `[| … |]`, records/updates/instances `{ … }`, and a record-type **alias
   body** like `Runtime`; tuples, effect rows, and a record type nested in a
    signature stay flat (commented tuples/parentheses may wrap); a binding/lambda/arm body that **is or ends in** such a
   collection keeps its opening delimiter on the `=`/`->` line ("hugged") rather
   than indenting it onto its own line; signature + binding + contracts grouped
   with exactly one blank line between groups; trailing newline). Explicit parens
   and literal spellings are preserved verbatim. (The earlier leading-comma
   sketch was dropped in favor of the trailing-comma, dangling-bracket layout,
   which needs no column-alignment primitive and keeps function application
    unbroken.) Leading expression comments survive body/block collapsing, and
    trailing line comments are deferred suffixes: a collection's comma is
    printed before the suffix, with a required newline before the next element
    or closing delimiter. Tests preserve comment contents and the parsed shape
    in addition to checking idempotence.
- **D33 Front-end queries:** pure cores (`lex`/`layout`/`parse_module`/
  `build_item_tree`) wrapped by thin `#[salsa::tracked]` functions in
  `fai-syntax`. `parse(db, file) -> Arc<ParsedModule>` (AST + attached comments +
  a `has_errors` flag) emits parse diagnostics via the `Diag` accumulator.
  `item_tree(db, file)` is span-free and `Eq`/`Update` (names/kinds/visibility/
  order; `Error` items as anonymous entries) — the early-cutoff firewall;
  signature types are added by the resolution/type layer. `fai-db` gains
  `Db::all_source_files` and re-exports `salsa::Update`.
- **D34 `check`/`fmt` wiring:** the driver computes, the CLI does I/O.
  `check(db, files)` parses the filtered files and reports `Diag` (`ok` = no
  error-severity diagnostics). `fmt(db, files)` returns per-file results; the CLI
  writes changed files unless `--check`; the JSON envelope is `FmtOutput
  { schemaVersion, changed, diagnostics }` (the additive `diagnostics` reports
  files skipped for parse errors). The optional `[path]` argument is resolved to a
  `SourceFile` set by the CLI. The front end is one-shot in-process (the daemon
  layered on later; see D56–D65).
- **D35 Samples as files:** the language tour lives as canonical `.fai` files in
  **`samples/`** (one self-contained module per file), replacing the former
  `Samples.md`. The test suite buckets each file by parse result: zero diagnostics
  ⇒ must round-trip under `fai fmt` and be idempotent; ≥1 `FAI1030` ⇒
  future-surface, skipped; any diagnostic without `FAI1030` ⇒ failure (a real
  syntax bug). A known-module guard asserts the implemented-surface modules stay
  clean; files auto-promote to the round-trip set as later milestones land.

Type system (name resolution, inference, code intelligence):

- **D36 Cross-module access:** **qualified only**, no imports and no implicit
  workspace scope. A bare name resolves local → this-module top-level → prelude,
  never to another module. Another module's public binding is reached *only* as
  `Module.name`, which already parses as `Field { base: Var(Upper), field }` and
  is reinterpreted at resolution (depth-1; the `Upper`/lower casing convention
  decides module-ref vs record-field-access). No grammar change. Rejected:
  implicit workspace scope (ambiguous), `import` declarations (deferred; not
  needed for an agent-first language where terseness matters less).
- **D37 Module identity & uniqueness:** a module **is** its file (`SourceId` is
  the identity, stable under reformatting); the header name is a validated-unique
  display/addressing label. Two files with the same module name is an error
  (`FAI2007`) on **each** colliding file; their bindings still resolve locally
  but the duplicated name is excluded from cross-module lookup. The `Prelude`
  module name is reserved.
- **D38 Required signatures & visibility:** visibility lives on the **signature**
  (a marker on a binding that has a signature is `FAI2009`). A `public` binding
  without a signature is `FAI3003`; a signature that disagrees with the inferred
  body is `FAI3004` (the signature is checked, not trusted). One signature pairs
  with one binding (orphan/duplicate signatures and duplicate bindings are
  `FAI2005`/`FAI2006`/`FAI2004`).
- **D39 The firewall:** `module_exports`/inference of a binding depends on its
  callees' **declared signatures**, never their bodies. Cross-module signature
  lookup goes through a tracked `signature_scheme` query whose body-edit-stable
  value gives early cutoff, so editing a private body never re-checks another
  module. Proven by the incremental verifier + event-log tests.
- **D40 SCC granularity:** within a module, a signature **cuts** a dependency
  edge, so only signature-less bindings can form a cycle; such cycles are always
  intra-module, so SCCs are computed **per file** (`module_sccs`). An SCC is the
  inference cache unit; recursion inside a signature-less SCC is monomorphic,
  then generalized.
  Cross-file references use only declared signatures. If an export is missing
  its signature, callers receive an error scheme rather than recursively
  inferring its body across files; checking the declaration still emits the
  located `FAI3003`. The same boundary applies to expression-type, local-type,
  effect, and contract inference, preserving recovery for malformed import cycles
  and early cutoff even while signatures are missing.
- **D41 Type representation:** an immutable, structural, span-free `Ty` (`Arc`
  tree) reified after solving; the mutable union-find solver is local to one
  inference call. Constrained type-variable flavors **Numeric** (Int/Float),
  **Eq** (non-function), and **Ord** (Int/Float/String/Char) are realized as the
  std `Num`/`Eq`/`Ord` interface constraints (D75). Numeric defaults to `Int`;
  `=`/`<>` on a function type is `FAI3006`; no implicit Int/Float coercion
  (`FAI3001`).
- **D42 Operators:** `++` is **String-only** (lists use the prelude `append`);
  `::` is cons; `|>`/`>>` are pipe/compose; comparison is `Ord`, equality is
  `Eq`, arithmetic is `Num`. The overloaded operators are std interface methods
  (D75) — a monomorphic use lowers to the direct primitive, so concrete-type
  operators pay no dictionary cost.
- **D43 Prelude visibility:** the standard library is embedded and loaded as
  synthetic high-durability inputs; the auto-imported `Prelude` is reachable
  unqualified everywhere (the one exception), excluded from default
  `symbols`/`check`, and shadowing a `Prelude` name warns (`FAI2010`). The
  curated multi-file `std/` layout and the prelude-private `Prim.*` intrinsics
  are D73/D74; primitive `Scheme`s live in a Rust table consumed by codegen.
- **D44 Code intelligence:** `fai-ide` returns typed serde envelopes (one per
  command) with `schemaVersion`; targets address by `Module.name`, bare-unique
  name, or `file:line:col`. `refs`/`dependents` assemble reverse indices on
  demand from each file's cached resolution, keyed by `ExprId` with spans
  resolved late (firewall-safe). Results are deterministically sorted and
  best-effort under errors.

Native backend (Core IR, reference counting, codegen, runtime, object cache):

- **D45 Capability shape (historical, superseded):** the initial native slice
  predated records and interfaces, so `Runtime` was an **opaque built-in type
  constructor** threaded through `main` (`main : Runtime -> Unit`), and
  `Console.writeLine : Runtime -> String -> Unit` was a **qualified builtin**
  resolved through the prelude/qualified-name path. This honored "capabilities
  flow from `main`" without the record/interface machinery; the real capability
  records/interfaces (`runtime.console.writeLine`) later replaced it.
- **D46 `fai run` worker:** `fai run` JIT-compiles and executes in an **isolated
  worker subprocess** (a hidden `__run-worker` subcommand that opens its own
  session); stdio is inherited and the worker's exit code is returned. Timeouts,
  resource limits, and daemon-survival are handled by the daemon supervision
  (D63–D65, R15).
- **D47 Object cache = salsa query:** `object_code(Def)` is a tracked query
  producing one relocatable object per definition; salsa's dependency graph *is*
  the content-addressed cache, and the per-function cache hit is asserted via the
  query event log. Symbols and arities feeding it are derived from
  **body-edit-stable** information, so the codegen layer keeps the cross-module
  firewall. On-disk persistence layered on later (D56).
- **D48 Value representation:** a uniform 64-bit **LSB-tagged** word — immediate
  `payload<<1|1` (Int/Bool/Unit/Runtime), boxed = 8-aligned pointer (tag 0).
  `dup`/`drop` are tag-checked, so polymorphic code reference-counts correctly
  with no type information and immediates are RC no-ops.
- **D49 Int range under tagging:** the full **64-bit `Int` is preserved** via
  boxed overflow — immediate when it fits 63 bits, a heap `i64` object otherwise.
- **D50 Heap layout:** a descriptor-pointer header `{ rc, descriptor, size }`;
  static per-type descriptors carry a children-scan used at drop. Extensible to
  ADTs/records (later realized).
 - **D51 Function model:** closures `{ code, arity, env… }` with a uniform
   `apply_n` eval/apply handling exact, partial (a PAP object), and
   over-application. Top-level functions are static **immortal** closures (a
   zero-arity binding — a value, not a function — is forced on reference). A
   **non-capturing lambda** shares the same treatment: with no per-activation
   environment it references one immortal static closure (emitted per lifted
   function, defined in the definition's primary object and imported by its reuse
   entry) instead of calling `fai_make_closure` at every evaluation, so a
   `fun`-literal that closes over nothing allocates no cell even in a hot loop.
   The immortal reference count makes the shared cell's `dup`/`drop` balance
   harmlessly (it is never freed); a capturing lambda heap-allocates unless escape
   analysis proves it stack-safe (D127). Primitives lower to runtime
   calls. Every operation **consumes** its operands, so RC insertion reduces to
   dup-at-use + one drop per owned binding (no reuse; precise reuse layered on
   later, D76–D79).
- **D52 Typed Core IR:** `fai-core` carries a `Ty` on every node, from a new
  `body_types` query, so the later record-field-offset work need not retrofit
  types — even though the thin-slice codegen leans on tagging and uses the types
  lightly.
- **D53 Entry & scope:** the entry file must define `public main : R -> Unit`,
  where `R` is whatever the **runtime root** produces — by default the standard
  `defaultRuntime` (`R = Runtime`), or, when the entry file defines a `runtime`
  builder, that builder's record (an *extended* bundle; see D137). The backend
  compiles only the transitive closure reachable from `main` (over the lowered
  `Global` references, so prelude helpers are included), plus the runtime root as a
  second root (the trampoline injects it; it is not referenced from `main`'s body).
  *(Amended by D137: the root was the fixed `defaultRuntime` before.)*
- **D54 Runtime embedding (amended by D139):** the driver's build script compiles
  `fai-runtime` to a static archive and embeds it (`include_bytes!`); produced
  executables are self-contained. Host target only (cross-compilation is future).
  The runtime is also linked as an `rlib` so the JIT can resolve its symbols by
  address. *Originally* `fai-runtime` was **std-only** so the archive came from a
  single `$RUSTC` invocation; the concurrency runtime (D139) needs native crates
  (stackful coroutines, work-stealing deques, an IO reactor), so the build script
  now produces the archive with a **nested `cargo`** build into a private target
  directory (a `staticlib` bundles those dependencies into the one archive). See
  D139.
- **D55 Backend error range & runtime ABI:** the **`FAI7xxx`** range is owned by
  the backend (`fai-core`/`fai-codegen`/`fai-runtime`): `FAI7001` "construct not
  supported by the native backend yet" (e.g. `Float`, tuples, lists), reported
  only for *reachable* definitions. The runtime ABI (tagged values, the
  `fn(env, args) -> i64` calling convention, the `fai_*` symbols) is the contract
  shared by codegen and the runtime.

Daemon, persistence & protocol:

- **D56 Persistent object cache:** the on-disk cache lives in a **non-salsa
  wrapper** (`fai-driver`'s `load_or_build_object`) around the pure `object_code`
  query, so the query stays side-effect-free: a disk hit skips code generation; a
  miss generates then writes atomically (temp file + rename). The content key is
  **blake3** over a portable `fingerprint_def` (`fai-core`) — which renders every
  `Global` through the backend namer (module-qualified symbol + arity, never a
  process-local `DefId`/`SourceId`) and includes canonical node types — stamped
  with the target triple, compiler version, and a codegen-config tag. Derived
  `Hash` is unusable (interner ids and file indices are process-local). The cache
  is global per-user (`$FAI_CACHE_DIR` → platform cache dir; a process-global
  override for embedding/tests), unbounded for now (GC is future work), and
  benefits **AOT `build`** only (the JIT can't consume objects). Determinism of
  `object_code` (already verified) makes it sound.
  The fingerprint consumes the **emit-ready primary lowering** (`rc_emit`),
  including forwarded reuse tokens, spread-parameter local mappings, and whether
  lifted functions must be exported for a specialized reuse entry. The separate
  reuse entry's body is not part of the primary key. Call metadata uses the same
  synthetic-loop arity/ABI overrides as emission, and keys each callee's register
  transport, scalar/aggregate representation, borrow flags, and result bounds,
  plus the definition's entry bounds. Stable metadata preserves cache reuse
  across unrelated callee-body edits.
  Compiler builds also carry a deterministic fingerprint of relevant Rust and
  embedded-standard-library sources, manifests/lockfile, rustc version, and build
  settings. Relative source names and sorted inputs make it independent of
  checkout location and traversal order. Both codegen's allocation-instrumentation
  flag and the embedded runtime's matching debug-counter mode are explicit key
  inputs, so debug/release or same-version rebuilt compilers cannot exchange
  incompatible objects.
- **D57 Daemon concurrency (serialized — superseded by D112):** the daemon
  initially served per-connection threads but serialized **all** database access
  through one `Mutex<Session>` (true serialization, sidestepping salsa's
  concurrent-read/cancellation machinery), with control messages and `run`
  supervision off-lock. **D112 lifts the serialization:** read commands now run
  off-lock on cloned snapshots (concurrent reads), and an input change cancels and
  retries in-flight reads. The mutex remains (the brief sync/snapshot section is
  exclusive, and `Session` is not `Sync`), but it no longer guards command
  execution.
- **D58 Transport:** the client↔daemon link uses the **`interprocess`** crate
  (sync) for one safe cross-platform code path — Unix-domain sockets on POSIX,
  named pipes on Windows — with our `u32`-LE + MessagePack framing layered on top
  and the Unix socket created `0600`. The endpoint name embeds a blake3 of the
  canonicalized root and the compiler version; binding is the spawn-race lock, and
  a stale socket from a crash is reclaimed (probe-connect → unlink → rebind).
  Both platforms run in CI; the Windows named-pipe path is exercised by the daemon
  end-to-end suite on the `windows-latest` job.
- **D59 Result exchange (rendered bytes):** because the thin client has **no
  database** (so it cannot resolve spans), the daemon runs the command and returns
  the already-rendered `{stdout, stderr, exit}`; the client passes its resolved
  `message_format`/`color` and writes the bytes verbatim. A single
  `fai_driver::run_command` powers both the daemon and the `--no-daemon` path, so
  warm output equals one-shot output by construction. This deviates from CLI.md
  §7.6's structured per-method results (a documented simplification); `$/output`
  for `run` is the streaming exception, and `$/diagnostic`/`$/progress` are
  deferred.
- **D60 Daemon detachment & lifecycle:** the client spawns a detached
  `__daemon-serve` (null stdio; on Windows the `DETACHED_PROCESS`/
  `CREATE_NEW_PROCESS_GROUP` flags) and the daemon calls **`nix::setsid()`** at
  startup on Unix so a terminal hangup can't kill it. On Windows the stable
  `Command` always spawns with `bInheritHandles = TRUE` and no handle-list
  restriction, so before spawning, the client clears the inheritable flag on its
  own standard handles (`SetHandleInformation`); otherwise the detached daemon
  inherits and holds the client's stdout/stderr pipes, and a client whose output
  is captured blocks until the daemon's idle timeout instead of returning
  promptly. There is no safe std API to control per-handle inheritance, so this is
  a small scoped `unsafe` block — the Windows peer of the safe `nix` Unix calls
  (see AGENTS.md §8). The launcher and exact-version compiler forwarding use the
  same protection before spawning: an extra inherited copy from either hop would
  otherwise survive the daemon's standard-handle cleanup. The daemon shuts down
  on an explicit `Shutdown` or after an idle period (`FAI_DAEMON_IDLE_TIMEOUT`,
  default 600s), unlinking its socket on
  the way out.
  A full-request guard covers preparation, worker execution, streaming, and the
  final response. The idle clock starts when the last guard is released, including
  error/disconnect/unwind exits. Request admission and the idle-shutdown decision
  share a lock so expiry cannot race already-admitted work. Tap subscriptions
  release their guard after acknowledgement and remain passive observers.
- **D61 File-state sync:** before each request the daemon re-scans the workspace,
  **stat-gated** (mtime/size) and **hash-confirmed** (blake3), updating a salsa
  input only when content truly changed (so a `touch` doesn't break early cutoff).
  New files are added; deleted files leave both selection and semantic lookup.
  Active membership is a tracked high-durability input, so additions and removals
  invalidate cached module lookup and cancel older snapshots. Tombstoned paths
  retain their stable source id and input for reactivation. A per-id lookup query
  cuts off unrelated membership edits before dependent analysis, and text edits
  do not change membership. A client dirty-set (`{path, hash|content}`) is honored as a
  scan-skip fast path; the CLI does not populate it (it is for an editor/LSP
  client), and unwritten overlays remain deferred.
  Command selections normalize path components relative to the workspace. An
  explicit missing/outside target is `FAI0002` with exit 3, rather than an empty
  successful check/format/test. Existing empty directories and deliberately empty
  library selections remain valid; daemon and in-process paths share validation.
- **D62 Routing & graceful fallback:** the routing layer sits **above**
  `fai_cli::run` (which stays the pure in-process executor, so the existing suite
  is unchanged); the daemon server calls `fai_driver` directly. `fmt`/`build` I/O
  is performed by whoever runs the command — the daemon writes the formatted files
  and links the artifact (client sends absolute paths), the `--no-daemon` path
  does it locally (a documented relaxation of "the CLI does I/O" for the daemon
  path). When the daemon is unreachable before submission, the client warns
  (`FAI0005`) and runs in-process. A possibly submitted run/build/writing-fmt
  request is never replayed after a lost result: it reports `FAI0008`, preserving
  at-most-once submission. A bounded connection reader detects client EOF while
  execution is in progress; the supervisor reaps a disconnected client's worker
  even when it produces no output. New tooling codes:
  `FAI0005` daemon-unavailable (warning), `FAI0006` run-timeout.
- **D63 `run` via a warm IR bundle:** rather than re-deriving in a cold worker or
  shipping a JIT image (impossible across processes), the warm daemon front end
  lowers the closure reachable from `main`, serializes it as a portable
  **`WireBundle`** (`fai-core`'s `wire`), and hands it to the worker, which
  reconstructs `LoweredDef`s and JITs them with **no database** — so the warm DB
  accelerates `run`, not just `check`/`query`. The wire form drops node **types**
  (codegen ignores them) and renders every `Global` as a module-qualified
  `{module, name}` (the worker re-mangles via the same pure `mangle` the backend
  uses, assigning a synthetic `SourceId` per module label). The bundle travels via
  a temp file; the worker is unified — both the daemon and the `--no-daemon` path
  build a bundle and spawn the same `__run-worker`. (Transferring the warm bundle
  is the realistic best-latency option; the alternatives — cold re-derive, or AOT
  re-link per edit — are slower or contradict JIT-for-run.)
  Application arguments travel separately after `__run-worker <bundle> --` and
  initialize a scoped, process-wide runtime argument source before execution.
  `Env.args` therefore exposes only user arguments to the main task and its
  children, including an explicitly empty list; native executables retain their
  host argv source. The compiled bundle and its cache identity do not depend on
  command-line arguments.
  Native symbols use `fai2_<module>__<member>` with lowercase-alphanumeric
  components and every other UTF-8 byte escaped as `_xNN`, including underscores
  and uppercase letters. The doubled separator cannot occur inside a component;
  generated suffixes (`__closure`, `__fnN`, `__owned`, `__reuse`, …) therefore
  cannot collide with source names. Canonical lowercase also prevents object-file
  collisions on case-insensitive filesystems. The driver, run/test bundle workers,
  and object-cache fingerprints all use the same encoder; changing this format
  invalidates earlier native objects.
- **D64 Run supervision:** the daemon spawns the worker with piped stdio, streams
  it back as `$/output`, and enforces a wall-clock timeout (`FAI_RUN_TIMEOUT_MS`,
  default 300s) via a `wait-timeout` waiter that kills the worker on expiry
  (exit `124`); a crashing/runaway worker is a separate process, so the daemon
  always survives. The `--no-daemon` path runs the same worker with inherited
  stdio and no limits.
- **D65 Worker resource limits:** the worker self-imposes a CPU-time limit
  (seconds, from `FAI_RUN_CPU_SECS` set by the daemon) at startup — robust
  runaway-CPU protection that doesn't interfere with JIT; a memory cap
  (`FAI_RUN_AS_BYTES`) is opt-in because a low cap can break compilation. On Unix
  these are `RLIMIT_CPU`/`RLIMIT_AS` via the safe `nix` wrappers. On Windows the
  worker assigns its own process to a **Job Object** carrying a
  `PerProcessUserTimeLimit` and a `ProcessMemoryLimit` (the committed-memory peer of
  `RLIMIT_AS`), which the OS enforces by terminating the process; the job handle is
  left open so the limits hold for the process's whole life. `win32job`'s safe API
  exposes only a working-set (not committed-memory) limit and no CPU-time limit, so
  the job is configured through `windows-sys` in a small scoped `unsafe` block (see
  AGENTS.md §8). Limits apply only under daemon supervision; either way the daemon's
  wall-clock reaper (kill on `FAI_RUN_TIMEOUT_MS`) is the cross-platform backstop.

Data layer (ADTs, pattern matching, structural records with rows):

- **D66 ADT type & value representation:** a declared union is a nullary type
  head `Ty::Adt(AdtRef)` applied to its arguments through the existing `App`
  machinery (so `Option 'a` reuses ordinary type application); `List` keeps its
  dedicated `Con::List`. At runtime a **nullary constructor is an immediate**
  `(tag << 1) | 1` (no allocation); a constructor with fields is a boxed
  composite `{ rc, descriptor, size, tag, fields… }` sharing the tuple/record
  runtime. Constructors are ordinary functions (curried) typed by a
  `constructor_scheme` query.
- **D67 Resolution identity:** constructors, ADTs, and value defs get distinct
  newtyped ids (`CtorRef`, `AdtRef`, `DefId`); name resolution adds `Res::Ctor`
  so a capitalized head in an expression or pattern resolves to a constructor,
  with `FAI2012` for an unbound one and `FAI3011` for constructor arity misuse.
- **D68 Rows via a parallel union-find:** `InferCtx` carries a second union-find
  for **row variables** alongside the type one. A record type is
  `Ty::Record(RecordRow { fields, tail })` where `fields` are **sorted by label
  text** and `tail` is `Closed` or `Open(RowVarId)`; `Scheme` gained `row_vars`
  (and `row_names` for rendering). Sorting fields by label text **everywhere**
  (inference, layout, fingerprint) is what makes the monomorphic memory layout
  and the content-addressed cache key sound. Duplicate labels are `FAI3010`.
- **D69 Match & records lower to four Core primitives:** desugaring introduces
  `MakeData`/`DataTag`/`DataField` (plus a `Lit::Float`); `match` becomes a
  decision tree emitted as `DataTag` tests in `if`-chains with `DataField`
  projections, and records reuse the same nodes with **tag 0**. `DataTag` and
  `DataField` **consume** their base operand, which keeps them reference-count
  correct under the existing dup-at-use discipline.
  A compound arm with several possible failures uses a short-circuit Boolean
  guard before a nontrivial fallback. Nested tests can reject with a scalar
  `false`; the following arms occur once outside the guard. Successful arms
  project just the fields needed for their bindings, preserving the original
  scrutinee, projection layout, first-match order and tail positions. Alternatives
  without bindings share their success body as well. A sequence of singleton
  literal-list patterns thus needs linear Core space.
  Or-patterns bind one lexical local per name across every alternative.
  Different sets or repeated names within an alternative produce `FAI2025`;
  incompatible types produce `FAI3001`. The first matching alternative
  supplies its bindings, in lexical slot order, to a shared continuation.
  One binding flows directly and several use an ordinary typed tuple.
  Coverage checks specialize choices only at the current column, avoiding
  the eager Cartesian product of independent choices.
- **D70 Structural ordering is lenient, like equality (amends D42):** `<`, `<=`,
  `>`, `>=` are admitted on **any non-function type** and lowered to a single
  runtime `fai_compare` (constructor tags order by declaration order, records by
  sorted label, recursively). Because ordering needs no dictionary, the generic
  `compare`/`sort`/`sortBy` and the `Dict`/`Set` BSTs are plain prelude code.
  `< <= > >=`/`= <>` are `Ord`/`Eq` interface methods (D75) that specialize to
  this single runtime compare/equal on concrete types.
- **D71 The standard library is real compiled code, not magic:** `Option`/
  `Result`, the `List` combinators, `compare`/`sort`, `Dict`/`Set`, and the
  string helpers are ordinary compiled `.fai` modules; only genuinely primitive
  operations stay in Rust (the `Prim.*` intrinsics, D74). `Float` is always
  boxed; the arithmetic/comparison primitive is selected from the operand type
  during Core lowering. The curated multi-file `std/` layout and auto-import are
  D73.
- **D72 Field-access codegen:** a **monomorphic closed** record compiles field
  access/update to a **constant offset**; a **row-polymorphic** access or
  `{ r with … }` update compiles via **offset-evidence passing** — per-row
  lacks-constraint integer offsets threaded in as leading arguments, like
  dictionaries (D75) — and the type system infers the fully general signatures
  (e.g. `getX : { x : 'a | _ } -> 'a`). A residual row-polymorphic case with no
  available offset evidence still reports `FAI7002` (help: give the value a
  closed record type). Diagnostics: `FAI3012` (type-constructor arity),
  `FAI3013` (recursive alias), `FAI4001`/`FAI4002` (non-exhaustive / unreachable
  `match`); the unused `FAI3009` is retired (the catalog test allows the
  `FAI4xxx` range in `fai-types`).
  Pattern usefulness compares decoded literals rather than their spellings:
  integer radices/separators and equivalent string/character escapes share a
  key. Float keys retain exact bits, including distinct signed zeros. Native
  lowering and pattern analysis use the same decoders; diagnostics keep the
  original arm's source span.

Standard library & operators:

- **D73 The standard library is a curated, multi-file `std/`:**
  the embedded library is real `.fai` modules under a top-level **`std/`**,
  embedded at build time by
  `crates/fai-types/build.rs` (a generated `include_str!` table) and loaded as
  synthetic high-durability inputs with explicit `SourceOrigin::StandardLibrary`
  metadata. The `<std>/` prefix is display-only: embedded and user inputs have
  separate identity registries, so even identical paths cannot overwrite each
  other, and disk files never acquire intrinsic/internal/raw-FFI access by name.
  IDE spans retain in-process source identity separately from their stable JSON
  fields, so locations with identical display paths still navigate to the right
  user file or embedded document.
  Auto-import is **curated, Elm-style**: a single
  module **`Prelude`** is visible unqualified everywhere; a public type's
  constructors travel with it (except an **opaque** type, which exports its name
  only — see D113), so the core types are auto-imported. `Prelude` owns
  `Option`/`Result` (+ constructors), re-exports the opaque `Dict`/`Set` type
  names, and provides the free functions
  `identity`/`const`/`not`/`compare`; **every other operation is reached
  qualified** through a per-type module (`List.map`, `Option.withDefault`,
  `Dict.insert`, `String.split`, `Int.toString`, `Float.sqrt`, …). So
  `Prelude`/`List`/`Option`/`Result`/`Dict`/`Set`/`String`/`Int`/`Float` are
  reserved module names; `Dict`/`Set` are **opaque** types declared in their own
  modules, with their node constructors hidden (D113). Auto-import is a pure tracked
  `prelude_exports` (the merged interface of the auto-imported set, keyed on the
  public **name set** for early cutoff: a Prelude *body* edit recomputes nothing
  downstream) shared by resolution and the type-name fallback; the `Prelude`
  module is located **among `std/` files only**, so a stray user `module Prelude`
  cannot hijack or collapse auto-import. The whole sample/fixture/test corpus is
  rewritten to the qualified form (a hard cutover; no compatibility aliases).
- **D74 Intrinsics are prelude-private (`Prim.*`):** the Rust
  intrinsics are no longer bare names anywhere. They are reached only as
  `Prim.<name>`, and only from inside `std/` modules (`FAI2014` otherwise); the
  standard library re-exports the user-facing ones under clean qualified names
  (`Int.toString` wraps `Prim.intToString`, `String.split` wraps `Prim.split`,
  `Prelude.not` wraps `Prim.not`, …). A saturated call to such a wrapper is
  collapsed back to the primitive by the intrinsic inliner (D121), so the
  re-export adds no call of indirection at a use site. New resolution
  diagnostics: **`FAI2013`** (a
  name exported by more than one auto-imported module — contributor-facing,
  detected by the auto-import merge so it stays unit-testable even while the
  auto-imported set is a single module) and **`FAI2014`** (`Prim` referenced
  outside `std/`). The `INTRINSICS` name list moves to `fai_resolve::intrinsics`;
  the loader and built-in `Scheme` table move to `fai_types::std_lib`
  (`load_std`/`builtin_scheme`).
- **D75 Operators are symbolic identifiers with F#-style precedence; the
  overloaded ones are std interface methods; user-defined operators are allowed
  (supersedes the earlier solver constraint-flavor handling; see D41, D42, D70):**
  - An operator is a **symbolic identifier** (a maximal run of operator
    characters), written infix and named in value position as `(op)` — e.g.
    `let (+++) a b = …`, `List.foldl (+++) z xs`. The lexer becomes a generic
    operator-character lexer (maximal munch); the symbols that are *syntax* rather
    than operators stay reserved (`=` binder, `|`, `->`, `.`, and the list-cons
    `::`).
  - **Precedence/associativity are F#-style — a pure function of the operator's
    leading symbol(s)** (a fixed symbol-class → precedence/associativity table
    seeded by today's `binding_power`). **No fixity declarations**, so `parse`
    stays self-contained (precedence needs no name resolution or imports) and the
    incremental firewall is preserved.
  - **Resolution:** an operator resolves like any value name — local →
    this-module top-level → auto-imported `Prelude`. Built-in operators live in
    `Prelude`. A user operator is usable infix **within its defining module**;
    there is no qualified-infix form, so cross-module sharing means defining it in
    `Prelude` or accepting module scope (consistent with D36).
  - **Overloading via interfaces:** `+ - * / %` are methods of a std **`Num`**,
    `= <>` of **`Eq`**, `< <= > >=` of **`Ord`**, with `Int`/`Float`/structural
    instances in `std/`. The earlier solver constraint flavors
    (`Numeric`/`Eq`/`Ord`) are realized as these interface constraints; `Num`
    keeps the `Int`-defaulting rule. **Monomorphic uses still lower to the direct
    primitive** (e.g. `IntAdd`), so concrete-type operators pay no dictionary
    cost.
  - **Stays built-in regardless:** `&&`/`||` remain short-circuit sugar over `if`
    (a strict function cannot short-circuit); `::` stays the built-in `List`
    constructor. `|>`/`>>` may be redefined as ordinary `Prelude` operators (they
    are plain higher-order functions), inlined when monomorphic.
  - **Mechanism:** the lexer/precedence/user-operator half is unified with the
    interfaces work, so built-in and user operators share one mechanism (no
    throwaway hybrid).

Reuse & in-place update:

- **D76 Precise reference counting is the foundation; reuse layers on it.** The
  scope-end dup-at-every-use scheme cannot reuse a matched cell: `Drop{x; body}`
  releases `x` *after* `body` runs, so the cell is freed after any reconstruction
  inside `body`. `fai-rc` is rewritten to precise, ownership-based counting so a
  dead cell is released exactly where reuse will recycle it. The pieces:
  - **A-normal form (in `fai-rc`).** Each function is normalized so every
    operation operand is an atom; compound operands bind to fresh `let`s. This
    makes sequence points explicit (so the dup/drop rules are exact) and makes
    every projection base a local — including a projection off a forced
    zero-arity global, which **must** be bound so the value it allocates is
    released. Every read of a zero-arity global in operand position is bound
    in source order, since an initializer can have effects or trap. This
    includes an initializer returning a function. Only a function definition
    with actual parameters can be copied through a local alias as an inert
    closure reference. The distinction follows the binding's calling
    convention and survives a change of arity with the same arrow type.
  - **Borrowing projections.** `fai_data_field`/`fai_data_tag` no longer drop
    their base; they read through it (the field is duplicated out). The base is an
    ordinary owned local that reference counting drops once at its last use — the
    drop that reuse will turn into a reset.
  - **Drop-early, dup-only-when-live.** A consuming use is preceded by `Dup` only
    when the value is still needed afterward; the last consuming use transfers
    ownership. An owned binding whose last use is a borrow (or which is unused) is
    dropped right after that use. Per-branch drops handle `if`.
  - **`MakeClosure` consumes its captures.** The capture duplication moves from
    code generation into the IR (explicit `Dup` nodes), so "operations consume
    their operands" holds uniformly; `make_closure` stores the values directly.
  - **Borrow-signature seam.** The consume-vs-borrow classification of call
    arguments and primitive operands flows from a provider that currently reports
    every argument owned (matching prior behavior); inferred argument borrowing
    fills it in a later stage.
  - **Soundness guard.** An abstract reference-count interpreter walks the
    reference-counted IR on every path (owned consumed-or-dropped once; no
    use-after-release or double drop; captures never dropped; consistent branches)
    over a corpus and a whole reachable program.

- **D77 Reuse recycles a dead cell into a same-size construction.** On the precise
  reference-counted IR, `fai-rc` rewrites the release of a dead, data-typed cell
  into reuse:
  - **IR.** A new `Reset { value, token, body }` releases the cell and binds a
    reuse `token`; `MakeData` gains an optional `reuse` slot. The token is a raw
    value — never duplicated or dropped by ordinary reference counting — consumed
    by exactly one construction per path. Both flow through the daemon-run wire
    form.
  - **Runtime.** `fai_drop_reuse(v)` decrements `v`; if it was unique it runs the
    cell's child scan and returns the cell's raw memory as the token (without
    freeing or untracking it), otherwise the null token. `fai_reuse(token, …)`
    builds into the token's memory in place when it is non-null and exactly the
    right size, else allocates fresh (freeing a wrong-sized token). A cumulative
    `ALLOCATIONS` counter (incremented only on real allocation, and compiled in
    only under `debug_assertions` — see D110) makes reuse observable.
  - **Reset at the death point, not the construction.** The reset is placed where
    the cell dies — at its last projection, *before* any recursive call — so the
    cell's now-released fields (e.g. a list tail) are unique for that call and can
    themselves be reused; the token is threaded forward to the construction. (A
    reset placed just before the construction would only recycle the outermost
    cell, since the parent's tail projection keeps the tail shared.)
  - **Branches.** Where an `if` precedes the construction, the release is pushed
    into the branches: a branch that reconstructs resets-and-reuses; one that does
    not drops — so no path leaks an unconsumed token and no separate
    free-token operation is needed.
  - **Same size, checked at runtime.** Pairing is greedy (the first construction
    on a path); the runtime size check makes any pairing correct, recycling in
    place only when the sizes match and otherwise falling back to allocation. Only
    data-typed cells (records, tuples, ADTs, lists, interface dictionaries) are
    reset, recognized from typed bindings and local/parameter uses. Candidate
    selection follows simple aliases and rejects a projected child while its
    parent or an ancestor is still referenced by the continuation. The bounded
    intra-function scan leaves unknown cases to the runtime uniqueness check.
    This prevents a guaranteed-shared tail from taking the reuse slot needed by
    the consumed head cell when merging lists.
    Fixed-state space guards compare short and long iteration counts using peak
    live object and byte counters, including native inline allocation paths.
    Separate debug allocator counters include whole retained slabs, requested
    large mappings (including their alignment prefix), and unpooled system
    allocations. The guards require bounded storage for fixed-size live state
    and fixed concurrency, including after values die, and prompt final-drop
    release of large buffers. They also check allocation reuse, buffer copies
    and release of the final state. OS rounding and the host allocator's arenas
    remain outside these counters and need separate process RSS measurements.
    Native list tag tests need only the immediate bit (`[]` is immediate, a cons
    is boxed). Cons slots are always uniform, so even generic/Float list heads
    skip scalar-descriptor checks while retaining their ordinary owned result.
    Bounded allocation-free scalar-result loops over primitive-element lists can
    retain one original owner through the scan and borrow descendant cursors.
    Only numeric operations and proven descendant back-edges qualify; the final
    path releases an owned root once. This removes per-node cursor count traffic
    while keeping zero extra heap storage and preserving early-return results.
    Primitive list-element classes survive wire erasure for the same worker path.
    Final native linking enables platform dead-section elimination (ELF/MinGW
    section GC, Apple dead stripping and MSVC reference elimination), reducing
    unused runtime text/data and startup memory. Referenced foreign functions and
    native initialization sections retain their ordinary linker reachability.
    A bounded native entry specialization can replace constant field projections
    from the default Runtime with the actual field initializers, bound once in
    field order. All default initializers must be finite data/closure constructions
    so removing unused ones skips no effects, traps or divergence. Whole-runtime
    uses, captured entry environments, custom builders and uncertain shapes keep
    the normal typed launch path. The synthetic entry and unit runtime are emitted
    at final native assembly, leaving per-definition objects and their ABI intact.
    It uses the final transformed main body, preserving synthesized loops. Those
    generated definitions are supplied by the normal loop gather rather than
    treated as source-backed dependencies.
    Iterative destruction handles compact data with one inlined scan-and-recycle
    path: decode the shape, enqueue boxed children in their existing order, and
    return the cell to its exact pool class. Extended cells and native resources
    keep their established finalization paths; live-byte counters stay balanced.
    A dead array is drained in bounded suffix batches. Its inaccessible remaining
    prefix becomes an internal worklist continuation until the final batch, so
    auxiliary destruction storage scales with nesting depth rather than array
    width. Reverse element-release order is preserved; raw Float arrays remain
    leaves and live shared arrays are never shortened. Variable-size release
    dispatch stays outside the inlined compact-data drain path.
    The standard `Array.repeat` implementation fills its pre-sized buffer with a
    private bulk primitive, publishing the length once after initialization.
    This retains strict single evaluation, immutable sharing, nonpositive-count
    behavior and checked allocation, including raw Float slots. The primitive is
    recognized as a repeat producer for fusion; standard-library and first-class
    calls benefit too.
    Bounded loops with one scalar-element array, scalar companion parameters and
    only same-buffer updates can select a unique-owner version at entry. The
    in-place version omits repeated count loads; shared inputs keep the ordinary
    copy-on-share loop. Array aliases may not escape or gain references, and
    callbacks, other arrays, construction and growth are conservative barriers.
    Index checks and old-element releases remain intact. The proof and code
    duplication are bounded to small bodies.
    A small private same-file function with only Int parameters/results can
    specialize a literal leading control value in 0..8 when all self-calls keep
    or decrease it. At most eight variants share the ordinary synthesized-function
    emission path. Exact wrapping constant folding removes known decisions;
    resulting scalar recursion uses normal ownership and loop lowering. Dynamic
    argument evaluation remains strict, including unused arguments. Other calls,
    allocation, effects, exported definitions and unsupported control changes are
    conservative barriers; generic functions are not specialized by type.
    Compact tag-zero pairs with two immediate fields have guarded runtime hash
    and equality paths. They preserve the existing hash formula exactly and
    bypass general kind/field traversal only after validating both the header
    shape and immediate tags. Boxed fields, scalar slots and other shapes retain
    general traversal, including mixed compact/extended representations.
    Native hosts with a constant tag and field count can use the compact
    constructor directly for owned uniform fields. The layout is checked
    at compile time; dynamic shapes and scalar bitmaps retain the general ABI.
    Destruction follows compact cells in a direct loop. Fields are released
    in reverse order. A surviving child is finished immediately; when a child
    dies, the worklist takes only remaining siblings, excluding the consumed
    suffix. The dead child is processed once, before earlier siblings. A
    worklist already in use queues earlier fields and follows the last boxed
    field directly, preserving the same order. Inline strings, Bytes, boxed
    numbers, raw Float arrays and immediate-only arrays and closure environments
    complete without a worklist. Only dead arrays can trim immediate suffixes.
    String views still release their base, and cached TCP buffers and native
    handles retain their specialized cleanup. A compact reset keeps the parent
    storage and drops its uniform children in reverse order, each through the
    iterative release path. Extended data retains its descriptor-based traversal.
    Bounded scalar-only tail traversals of one primitive list can borrow the
    root from their caller rather than acquire a transient scan owner. The
    borrow signature exposes that choice; explicit borrowed tail projections
    and ordinary loop lowering keep every cursor inside the root's lifetime.
    Escaping/rebuilt lists, callbacks and unknown or resource-bearing elements
    retain normal ownership. Scalar head conversions stay owned.
    Ownership lowering removes a field acquire immediately paired with a discard
    while the already-evaluated parent stays live. This runs after array-slot
    borrowing, preserving any intervening parent release or operation, so unused
    fields need no duplicate/drop or scalar reboxing and resource lifetimes remain
    unchanged.
    Data-shape evidence also records a unique boxed or immediate constructor tag
    when one exists. Native matches can select the known boxed tag without a
    header read, or derive the complete tag from the immediate bit when each side
    has one alternative. Multiple immediate variants still decode their own tags;
    multiple boxed variants retain header reads. Missing wire evidence defaults
    to unknown and the facts participate in native fingerprints.
    Matches needing constructor-header decoding bind one typed root tag before
    their decision chain; inexpensive word-bit tests keep short live ranges. The
    scalar
    tag does not extend the scrutinee's ownership lifetime, and known-constructor
    reduction propagates it before visiting unreachable field projections.
    Cached shape metadata separately records a wholly boxed constructor domain;
    missing older metadata remains conservative. Branch-local tag equalities
    eliminate repeated constructor decisions. A
    rejected alternative implies its opposite only for a type proven to have
    exactly one immediate and one boxed constructor. Boxed tag bounds alone do
    not constrain additional immediate alternatives. Facts are restored at
    control-flow joins and cleared when entering a new loop.
    Equality against a known alternative can test the original value's immediate
    bit directly instead of materializing its logical tag. SSA provenance keeps
    this tied to the value that produced the tag, even after its owner is released
    or a loop local changes. Numeric tag users retain the ordinary computation.
    A projected uniform field used only by borrowing readers can itself be
    borrowed. The bounded proof follows borrowed array slots and fields to their
    ultimate owner and requires that owner to survive the field's last use and
    release point. An explicit internal projection carries that ownership through
    verification, native emission and worker serialization. Unknown/raw scalar
    slots, niche-Option or spread conversions, captures, escaping values and
    owner-changing operations keep ordinary owned field reads; resource release
    order is preserved.
    The same retained-root proof covers data searches with scalar or niche-scalar
    results when the reachable type contains no resources or functions. A bounded
    type walk records this conservative fact alongside data-shape metadata, keeping
    it in native cache keys and worker bundles; opaque/native handles and unknown
    generic fields cannot establish it. Only proven descendant field reads borrow,
    and calls, construction or escaping cursors retain ordinary ownership.
    Structural equality, ordering and hashing read a data cell's tag, field count,
    scalar bitmap and field offset together, sharing one immutable shape snapshot
    through the field walk. Compact metadata uses one atomic header read; extended
    cells retain their descriptor-backed layout. Hash values are unchanged.
    Generic local drops share array-slot releases' immediate-tag guard, skipping
    the runtime call for immediate values. Concurrent duplicate and release
    sites guard uniform locals and slots according to their representation.
    The tag test precedes any atomic header read. The immortal bit is disjoint
    from shared counts and compact metadata; a counted value still uses the
    runtime's full sharing, overflow and final-release protocol. Niche options
    can carry immediates, the permanent sentinel or a boxed payload; projecting
    a payload gives it a separate standard SSA identity even when no call runs.
    Known boxed data skips both guards. To limit code growth, concurrent
    emission omits adjacent release-only sequences immediately before the
    unreachable match fallthrough trap. Reachable releases keep their order.
    After borrow inference, representation-preserving local data aliases are
    coalesced before ownership insertion. Equal observed types are required and
    niche/scalar conversion bindings stay explicit. Removed bindings transfer
    their type metadata to the surviving local's marker-typed uses, so native
    projection, reset and drop specialization retain the original shape.
  - **Acceptance.** `map`/`filter`/`inc` over a unique list allocate zero fresh
    cells; a shared list copies (the rc==1 guard). A differential allocation-count
    test pins both, and the soundness interpreter is extended to reset/reuse
    (a token created once, consumed once per path).

- **D78 In-place `{ r with … }` and immediate drop specialization.**
  - **Row-polymorphic update** (`fai_record_update`): when the record is the
    unique owner it overwrites the field in place (releasing the old one) and
    returns the same object; only a shared record is copied.
  - **Monomorphic update** rides the reuse mechanism (it lowers to a record
    construction). For that to recognize the record as unique, lowering reads the
    *unchanged* fields from a single base local rather than binding an alias
    (`let s = base`): an alias split the base's reference count, because the
    new-value expressions read the original. So a unique monomorphic `{ r with … }`
    is rebuilt in place; a shared one copies. A differential allocation count pins
    both the row-polymorphic and monomorphic cases.
  - **Two-stage normalization detail that this needs:** A-normal form **flattens**
    sub-operand bindings into one straight-line sequence (rather than nesting them
    in a `let` value), so a value's last use — and thus its drop/reset — sits at
    the outer level where the following construction can recycle it. Without
    flattening, a record's last field read (and its drop) nests inside a `let`
    value while the construction sits outside, out of the reuse pass's reach.
  - **Drop specialization (scoped):** code generation carries a `local → type` map
    (from `let` value types) and **omits** dup/drop of statically-immediate values
    (`Bool`/`Unit`/`Char`), whose reference-count operations are no-ops. Deeper
    specialization — inlining a known data cell's child drops and free instead of
    the runtime release path — was originally deferred (after reuse, data cells are
    rarely dropped on hot paths, and the inlined release carries memory-safety risk
    disproportionate to the gain), but is **now implemented for monomorphic records
    and tuples — see D101**.

- **D79 Argument borrowing — sound by construction, self-contained inference,
  two-entry-point ABI.** Borrowing lends a parameter (the caller keeps ownership)
  instead of transferring it, cutting dup/drop churn for inspectors.
  - **Always sound.** A borrowed parameter is treated exactly like a capture
    (duplicated on a consuming use, never dropped), and the caller releases it at
    its own last use. So the inference can never cause a leak or double free — it
    is purely a performance choice.
  - **Direct calls (prerequisite).** Code generation gained a direct-call path: a
    saturated application of a top-level function calls its code symbol directly
    (null environment — top-level functions capture nothing), skipping the generic
    `apply_n` and the static closure. Borrowing is exploited only at such direct
    calls; partial/over/indirect applications stay all-owned.
  - **Self-contained inference.** `borrow_signature(def)` inspects one function's
    body: it lends a parameter that only flows to inspecting positions (projection
    bases, primitive operands, borrowed self-call arguments), and owns one that
    *escapes* (returned, stored in a constructor/closure, or passed to a function)
    or is *matched-and-reconstructed* (so the matched cell is reused in place — a
    field-transformed rebuild like `(x + 1) :: …` still owns). Self-recursion is a
    local monotone fixpoint; every other call's arguments are treated as consumed.
    Originally the query never read another function's signature, so it was
    **acyclic** (a caller depended on a callee's small signature, computed at the
    call site). Row-polymorphic functions (curried through evidence) stay
    all-owned. Cross-module borrowing — the inter-procedural fixpoint that lets a
    forwarded parameter be borrowed — is **now implemented (see D100)**, which
    supersedes that self-contained/acyclic property.
  - **Two-entry-point ABI (escape without whole-program analysis).** A function
    that borrows a parameter is compiled with a borrowed entry (used by direct
    callers) and an owned-ABI wrapper that calls the entry and then releases the
    borrowed arguments; the static closure (the first-class value form reached via
    `apply_n`) points at the wrapper. So passing a borrowing function as a value
    is sound with no escape analysis. Chosen over the planned "escaping functions
    forced all-owned," which on implementation needs a whole-program escape
    analysis that does not fit the per-definition incremental model. The borrow
    signature travels with the lowered definition (`entry_borrowed`), through the
    cache fingerprint and the daemon-run wire form.
  - **Primitive borrowing** (inspect-only `=`/`compare`/string reads) is left as a
    refinement: on the hot path (a `match` tag test) it would add a no-op drop, so
    it is not worth it without a per-operand-type guard.

Contracts (examples & properties):

- **D80 The property-testing framework is a dogfooded standard-library module.**
  Because Fai has **no implicit instance resolution** (interfaces are explicit
  values, D4/D13), a QuickCheck-style library cannot pick a generator by type on
  its own — so the type→generator mapping must live in the compiler regardless of
  where the generator *code* runs. Given that, the generators/shrinkers/renderers
  are written **in Fai** (`std/testing/Test.fai`) for dogfooding and user extensibility,
  and the compiler composes them. `std/testing/Test.fai` defines `type Gen 'a = Size ->
  Seed -> ('a * Seed)` (a pure splitmix64 over the seed — deterministic, no
  `Random` capability), `type Arbitrary 'a = { gen, shrink, show }` (a closed
  record — constant-offset access, no row evidence), `type TestResult = Passed |
  Failed String`, the combinators, and the `checkExample`/`checkForall` driver
  (the trial loop + greedy shrink run in Fai). Rejected: a Rust-side generator
  (not dogfooded; loses user-extensibility) and a generic `TypeRep`+`Dyn` Fai
  interpreter (a `Dyn` universal value cannot be coerced to a binder's real static
  type without dependent types).
- **D81 `forall` binders are patterns; residual type variables default to `Int`.**
  `Forall { binders }` carries `PatId` (`PatKind::Var`) rather than bare `Symbol`s,
  so binders flow through resolution (`pat_locals`), inference (`bind_param` →
  `pat_type`, which closes the prior "binders type as `Error`" gap), and lowering
  (`param_local`) exactly like function parameters. A new `contract_body_types`
  query infers a contract body with the binders bound and then **monomorphizes**:
  every residual unconstrained type variable becomes `Int`, so the harness lowers
  to monomorphic code and the generators know each binder's shape. `Int` is the
  standard QuickCheck witness; for parametric functions parametricity makes the
  choice irrelevant, and structural `=`/`compare` work at `Int`.
- **D82 Synthesis: dedicated, plain (non-tracked), in `fai-contracts`.** Contracts
  are lowered by parallel pieces that leave the normal-def queries untouched (so
  the cross-module firewall and perf guards are unaffected): `contract_body_types`
  (`fai-types`), the exposed `lower_params_body` (`fai-core`), and `rc_lowered`
  (`fai-rc`). `fai-contracts::synthesize` (a plain function — JIT execution needs
  no `object_code`, so no salsa key is required) builds, per contract, a *property*
  def (`contract#k$prop`: `fun binders -> body`, or a single tuple projected back
  out for ≥2 binders) and an *entry* def (`contract#k : Seed -> Int -> Size ->
  TestResult`) that calls the `Test` driver with an `Arbitrary` composed from the
  combinators for the binder types. Synthesis (and the `Test`/`Arb` name
  knowledge) lives in `fai-contracts`, not `fai-core`, which stays
  testing-agnostic.
- **D83 In-process JIT execution; one module per run; leak-guarded.** `fai test`
  runs in-process (matching the existing CLI wiring). The driver builds **one**
  `JitProgram` (`fai-codegen`) from all runnable contracts' synthesized defs plus
  the deduped reachable callees, fetches each contract's static-closure pointer,
  and applies it via the runtime's safe `apply` wrapper, decoding the returned
  `TestResult` (`Passed`/`Failed counterexample`). After the run it asserts the
  runtime's global live-object count returned to its baseline (an RC soundness
  guard). A contract whose reachable closure fails to compile, or whose lowering
  reports an unsupported/invalid construct, is reported rather than run. Lowering
  carries that status explicitly: the unreachable final fallthrough of an
  exhaustive match is valid even though it shares the backend's trap node. Direct
  matches and matches inside contract lambdas therefore execute normally. (This
  in-process path is retained as the `fai_driver::test` library entry point and
  for the corpus tests; the CLI/daemon now check in an isolated worker — see
  D103.)
- **D84 Diagnostics & output.** `FAI6001` (`CONTRACT_FAILED`, error) for a failing
  `example`/`forall`, located at the contract span, with the shrunk counterexample
  in its help (binder names + the Fai-rendered value); `FAI6002`
  (`CONTRACT_NOT_RUNNABLE`, **error** — an untestable contract fails the run) for a
  binder with no generator. Each contract associates with the nearest preceding
  top-level binding (its "subject"), which powers the `Contract` lists in
  `fai query docs`/`api` and the nullable `symbol` in the `TestOutput` JSON
  envelope. Its additive `config` and `summary` fields expose generator settings,
  disjoint outcome counts, filtered-out contracts and elapsed preparation/run
  time; existing envelope fields retain their meanings. Human output streams
  kind/location-labelled results, groups detailed failures, and ends with the
  same counts. A contract blocked before execution is not an assertion failure;
  an unavailable generator is not an ignored success. Daemon and direct reports
  agree apart from elapsed time. Optional JUnit export uses the same outcomes,
  with false assertions as failures and execution/setup problems as errors.
  Synthetic run-error cases keep failures outside a contract visible to CI.
  The client publishes the artifact atomically; the daemon returns XML without
  receiving a filesystem destination. See `docs/CLI.md` for the current wire schema.

  Named scenarios use ordinary `Test.Suite context effects` values and returned
  `Test.Check` results, with `Expect` providing assertion combinators. Package
  discovery only recognizes `tests` roots in declared test sources; roots are
  explicitly typed, pure and argument-free. Construction runs in isolation
  without initializing runtime capabilities. Cases have stable source/name-path
  identities, with source-site keys resolved against the compiled revision rather
  than embedding line offsets into Core. `Test.Suite` lists join their covariant
  effect bound by declaration identity; other list typing stays strict.
  `Test.focus` and `Test.skip` are metadata wrappers; skip prevents execution,
  not typechecking, and CI rejects any focus marker with `--deny-focused`.
  Fresh workers and parent-owned temporary roots isolate cases. Scoped fixtures
  preserve body/release errors and mask cancellation during cleanup, but hard
  process termination cannot execute user cleanup for arbitrary external state.
  Test JSON schema 2 adds named identities, errors, skips and listing outcomes;
  contracts retain their existing identities and generator behavior.
  Dedicated package test sources use named cases and properties; inline
  `example`/`forall` declarations remain executable documentation beside library
  implementations. `Test.property` takes an explicit `Arbitrary` and a pure
  Check-returning predicate, runs with the runner's seed/count/size settings,
  and shrinks failures while retaining their assertion details. Generation is
  deferred, and each property uses one worker for all its trials.
- **D85 Bitwise `Int` intrinsics + float bit-reinterpretation.** splitmix64 needs
  bitwise ops, which Fai lacked. They are **functions** in the `Int` module
  (`and`/`or`/`xor`/`complement`/`shiftLeft`/`shiftRight`/`shiftRightLogical`),
  not operators (symbolic forms collide with `>>` compose, `|` union/pattern, and
  `&&`/`||`); shift amounts are masked to `0..63`, and there are two right shifts
  (arithmetic `shiftRight`, logical `shiftRightLogical`). Float bit
  reinterpretation, added as `Float.fromBits`/`Float.toBits`, backs the splitmix
  fraction and the full-domain `Test.floatAll` generator (the default `Test.float`
  is finite — see D110). Both are ordinary `Prim.*` intrinsics re-exported under
  clean names, mirroring the existing intrinsic wiring.
- **D86 Generation policy (Stage 1).** Deterministic by default (a fixed seed; a
  `--seed` flag overrides), 100 trials, size ramping `0..maxSize` with `Int` drawn
  from `[-size, size]` and `List` length ≤ size — bounded so `abs`/`clamp`-style
  laws hold (no `i64::MIN`/overflow surprises). Generators cover the primitives
  and built-in constructors via the std combinators (which the compiler composes).
  (`Char` was initially omitted while the native backend lacked it; it is now a
  native type with a generator, so a `Char` binder is runnable — see D107.)
- **D87 Per-type `Arbitrary` synthesis for records and ADTs (Stage 2).** A user
  record or ADT has no generic combinator, so the compiler synthesizes a
  top-level `Arbitrary` *definition* per type, referenced as a `Global`.
  The `Option`/`Result` combinators are selected only for the exact Prelude
  declarations, not same-spelled user ADTs. Generation, recursive reachability,
  groundability, and custom-override eligibility share those resolved identities.
  User types with either name synthesize their own constructors and renderers.
  Two properties make this tractable without a by-hand closure-conversion pass:
  (1) because each type's arbitrary is a top-level def, composing them is just
  `Global` references, and a **recursive type is a self-reference** (the def's
  generator refers to its own `Global`) guarded by the size budget — at size 0
  only non-recursive constructors are chosen, and recursive fields are generated
  at `size - 1` (so no `Arb.fix` combinator is needed); (2) every synthesized
  function is **capture-free** — a value it would otherwise close over (the record
  being shrunk, the constructor being rebuilt) becomes a **leading parameter
  supplied by partial application**, so the runtime forms the closure (e.g.
  `List.map (setField r) …`). A record's generator builds the record literal and
  threads the seed through field generators; its shrinker shrinks each field via a
  partially-applied setter; its renderer prints `{ l = … }`. An ADT's generator
  picks a constructor with a (private) `Test.choose` and builds it; its
  shrinker dispatches on the tag, shrinking fields (rebuilt via per-constructor
  setters) and yielding recursive subterms; its renderer dispatches on the tag and
  parenthesizes a constructor argument only when it actually renders with a space
  (`Test.parenIfSpaced`). Field types come from `constructor_scheme` instantiated
  against the binder's concrete type arguments. The recursion budget and
  user-overridable generators are refined in D109.

Nested modules, qualified-type syntax, advanced code intelligence & the language
server:

- **D88 Nested modules group declarations under a qualified path; qualified-type
  syntax is introduced (amends D73's "no qualified-type syntax").**
  - **Representation & identity.** A nested `module Name = <indented items>` is an
    `ItemKind::Module { name, body }` whose children are entries in the file's one
    shared item arena (so every item, nested or not, keeps a single-index
    `ItemId`); `Module.roots` lists the top-level items. A nested member is keyed
    by a **qualified `Symbol`** (`Internal.pi`, `Outer.Inner.Shape`), so
    `DefId`/`AdtRef`/`CtorRef`/`InterfaceRef` stay `(SourceId, Symbol)` and `Copy`,
    the content-addressed cache and the daemon wire form need no change (the
    backend namer already escapes `.`), and a top-level name keeps its bare
    spelling (qualified == bare). Chosen over a structured path id (which collapses
    to this once the path is interned).
  - **Scoping.** Transparent lexical nesting: a bare name resolves locals → this
    scope → enclosing scopes → the auto-imported `Prelude`, inner shadowing outer;
    the enclosing file sees *every* nested member (no privacy edge inside a file),
    while another file sees only `public` members. A qualified field/con chain
    resolves by a greedy path walk — leading segments that name a visible module
    (same-file nested first, then a workspace file module, then nested modules
    within it) form the module path, the next segment is the member, and any
    further segments are record-field accesses; same-file access is ungated,
    cross-file requires the member `public`. Mutual recursion and SCCs stay
    per-file over qualified `DefId`s. A nested module takes no visibility marker
    (`public module` is rejected). New diagnostics: `FAI2016` (a nested module's
    name collides with a module/type/interface/constructor in the same scope) and
    `FAI2017` (a module name used where a value/type is expected).
  - **Qualified-type syntax.** A dotted upper-case path in type position is one
    `TypeKind::Con` with an interned dotted name, resolved the same way as values
    (lexically when bare, by path walk when dotted); this also enables cross-file
    `File.Type` for top-level types, which D73 had ruled out. A constructor
    application is identified by the type's **resolved canonical** qualified name,
    so `T` (inside its module), `Inner.T` (enclosing), and `File.Inner.T` (another
    file) all unify. Constructors in patterns parse a dotted head (`Inner.MyCtor`).

- **D89 As-patterns `p as name`.** A new reserved keyword `as` introduces the
  alias pattern `PatKind::As { pat, name }`, which matches `pat` and also binds
  the whole matched value to `name`. It binds **looser than every other pattern
  form** (parsed at the top of the pattern grammar), so `(A | B) as w` and
  `(x :: xs) as w` alias the whole alternative/cons. The alias name is keyed by
  the as-pattern node for binding and typing (it has the scrutinee's type); the
  inner pattern is checked/compiled against the same value; exhaustiveness treats
  `p as name` exactly as `p`. As-patterns are allowed wherever a pattern is
  (match arms, `let`, parameters); `forall` binders stay plain variables.
  (Reserving `as` is safe — it appeared only in comments across the corpus.)

- **D90 Advanced code-intelligence queries (`callers`/`callees`/`caps`/`search`,
  `dependents --transitive`).** All build on the resolution reference graph
  (`deps_by_def`) and the type queries; no new compiler phase.
  - **Call hierarchy & transitive dependents.** `dependents --transitive` is a
    breadth-first walk of the reverse reference graph. `callers`/`callees` return
    edges with per-edge *sites*: `callees` walks the target's body collecting
    referencing expressions; `callers` finds referencing definitions (reverse
    graph) and walks each for its sites. The graph is the raw reference graph
    (every reference), not the signature-firewalled SCC graph, so the hierarchy is
    complete.
  - **`caps`** reads a function's directly-requested capabilities from its
    signature — a bare interface parameter, or a record parameter's
    interface-typed fields (so `{ console : Console | _ }` and a `Runtime` both
    surface their capabilities) — then adds those of its (transitive) callees over
    the forward call graph, tagged with the callees they come through. Because
    capabilities are explicit values, a well-typed function's signature already
    captures its footprint; the transitive pass covers capabilities a callee
    requests that the caller only constructs locally.
  - **`search`** matches a type pattern structurally against each definition's
    type, **without lowering the pattern through the type checker** (which would
    emit diagnostics outside a tracked query): the pattern is parsed as a
    signature and both sides are normalized to a shape tree. A pattern type
    variable is a hole binding consistently to a candidate subtree; an open
    pattern record admits extra candidate fields (row polymorphism); names match
    by qualified or local segment. An alpha-equivalent match scores highest; a
    hole-to-concrete or loose-name match scores lower. Search spans the whole
    workspace, the standard library included.
- **D91 Language server (`fai-lsp`).** A standard LSP server, speaking JSON-RPC
  over stdio, reusing the warm workspace `Session` and the `fai-ide` engine so its
  answers match the `fai query`/`fai check` ones; `fai lsp` runs it (the server
  owns its own stdio loop, bypassing the CLI's command envelopes). Editors use it;
  agents use `fai query`.
  - **Transport.** The `lsp-server` (synchronous framing/connection) and
    `lsp-types` crates. `lsp-types` is pinned at `0.95` because `0.97` replaced
    `Url` (with `to_file_path`/`from_file_path`) with a `Uri` type lacking
    filesystem-path helpers.
    Request dispatch preserves the original id and returns one terminal
    JSON-RPC response: invalid parameters are `-32602`, unsupported methods
    `-32601`, and result-serialization failures `-32603`. Unknown notifications
    are ignored; a bad request does not terminate the session.
    Embedded standard-library locations are backed by actual read-only files in
    a hidden, content-addressed source cache. The cache key covers the full set
    of embedded paths and text, so different compiler source versions coexist
    and different workspace roots share identical documents. URI conversion maps
    those files back to their embedded identities for navigation, while edit/save
    notifications cannot overwrite embedded inputs.
  - **Surface.** `textDocument` sync (incremental; see below),
    `publishDiagnostics`, `hover`, `definition`, and `formatting`, since grown
    with the features in the following notes. Open buffers are overlaid into the
    database as in-memory edits, so analysis tracks unsaved changes; diagnostics
    reuse `fai check` and formatting reuses `fai fmt`.
    The server registers source-file watchers with capable clients and consumes
    `workspace/didChangeWatchedFiles` events. Session overlays explicitly own
    open inputs, so disk scans skip both their text and deletion while refreshing
    closed dependencies. Closing releases that ownership and forces a disk read
    (or deactivation); actual disk changes clear cached example results and
    refresh all open diagnostics, while unchanged events keep query memoization.
  - **Position-addressed queries.** Hover and go-to-definition are offset-keyed
    (an editor addresses a byte position, not a name), so `fai-ide` gains
    `hover_at`/`definition_at`. Both answer on a *declaration* as well as a use:
    they consider the narrowest of the expression, the local binding, and the
    definition whose name is under the cursor. `hover_at` reports that thing's
    type — a subexpression's inferred type, a local `let`/parameter binder's type,
    or a top-level definition's declared-or-inferred scheme (so hovering the name
    in `let t = 1` shows `Int`, private and signature-less bindings included);
    `definition_at` jumps to what a reference resolves to — a definition, a
    constructor variant, or a local's binding pattern. The narrowest-first choice
    makes a binder win over the block that also spans it, while use sites and
    subexpressions are unchanged.
  - **Positions.** LSP positions are `(0-based line, 0-based column)` while Fai
    spans are UTF-8 byte offsets; a per-document line map converts both ways,
    clamping an out-of-range column to the line's content rather than spilling
    onto the next line. The column unit is the **negotiated encoding**: the split
    initialize handshake reads the client's `general.positionEncodings` and picks
    UTF-8 when offered (Fai's native byte offsets — no re-encoding) else the LSP
    default UTF-16, and advertises the choice; the line map measures columns
    accordingly (exact across non-BMP characters either way).
  - **Editing fidelity & dependent diagnostics.** Sync is **incremental**: each
    change's range is applied to the open buffer in order (a range-less change is
    a full replacement), and `didSave` re-checks. On any change the server
    re-publishes diagnostics for **every open file**, not just the edited one, so
    a cross-module edit refreshes its open dependents (salsa's early cutoff keeps
    the unaffected files cheap). Range formatting reuses the whole-file formatter
    and line-diffs its output against the original, keeping only the changed hunks
    whose lines overlap the requested range, so "format selection" rewrites just
    the selection. On-type formatting shares that machinery: a newline trigger
    scopes the same line-diffed edits to the line just completed and the cursor's
    line, so typing reformats the current construct and nothing else. Because the
    whole-file formatter skips a file with parse errors, a mid-edit buffer that
    does not yet parse simply yields no edits rather than disturbing the typing.
  - **Navigation & structure.** `documentSymbol` and `workspace/symbol` reuse the
    outline/symbol queries (nested-module aware; `documentSymbol` is keyed by file
    and `outline` delegates to it, so the two never drift). `references` first
    resolves what the cursor names — a definition, a constructor, or a local —
    then collects every occurrence across the workspace (uses in expressions and
    patterns), adding the declaration when the client asks for it. Each reported
    range is the bare name: a qualified use `A.inc` reports only the trailing
    `inc`, and a constructor pattern reports only its head. A definition's own
    name is itself a reference site, so find-references and rename work when
    invoked on the declaration, not just a use.
  - **Rename.** `prepareRename` returns the bare-name range under the cursor (the
    editor's placeholder) and rejects what cannot be renamed: builtins, and
    standard-library symbols (the embedded std is read-only). `rename` is
    find-references with the declaration always included, replacing each
    occurrence with the new name — so the same bare-name precision applies (a
    qualified `A.inc` edits only `inc`, a constructor pattern only its head). The
    new name must be a plain identifier in the symbol's casing namespace (a
    constructor stays upper-case, a value or local lower-case), so a rename can
    never move a symbol between namespaces. The lexer rejects keywords, `_`, and
    boolean literals. Before returning edits, an independent copy of the active
    workspace is re-resolved: every expression and constructor pattern must keep
    its original identity, apart from the selected global's renamed symbol and
    remapped file ids. Declaration counts and error sets must agree as well.
    This detects capture of both edited and unedited references and duplicate
    declarations without modifying live/unsaved inputs. Operators, punned record
    binders, and as-pattern binders require syntax-aware edits and are excluded.
    An invalid rename returns an explanatory JSON-RPC `InvalidParams` error.
  - **Completion.** The candidate set is chosen by the context immediately before
    the cursor, determined lexically so a half-typed buffer with a trailing `.`
    still works (the parser recovers a `Field` with an empty member): after
    `Module.` the module's members (cross-file public exports, or a same-file
    nested module's members), after `value.` the fields of the value's record
    type, and otherwise the names in scope — locals visible at the cursor
    (reconstructed by a scope walk down to the offset, innermost binding winning),
    this module's scope-visible definitions, the visible constructors, and the
    auto-imported prelude values. Each item carries a kind and a rendered type;
    the editor filters by the typed prefix. Lazy doc resolution
    (`completionItem/resolve`) waits on `///` doc extraction, so detail is the
    type only for now.
  - **Docs, richer hover & signature help.** `///` doc prose is extracted by
    attaching the leading doc trivia to a definition (its signature when present,
    else its binding) and stripping the markers — filling the previously-empty
    `doc` of the `docs`/`api` queries and enriching hover, which now reports the
    referenced definition's type, doc prose, and attached `example`/`forall`
    contracts. Signature help finds the enclosing application (or a function name
    followed by whitespace), takes the head's inferred function type, and splits
    its arrow chain into parameters (a function-typed parameter is parenthesized);
    the active parameter is the number of arguments lying strictly before the
    cursor, so a separating space — not mere adjacency — advances it.
  - **Code actions / quick fixes.** Two sources feed `codeAction`: the
    machine-applicable `Suggestion`s a diagnostic already carries become a
    one-edit quick fix, and an unbound/ambiguous bare name (`FAI2001`/`FAI2002`)
    becomes a "qualify as `Module.name`" fix per module that publicly exports that
    name (the standard library included, the prelude-private `Prim` excluded) —
    the qualified form Fai requires for cross-module access. The missing
    public-signature diagnostic (`FAI3003`) now carries such a suggestion: it
    moves `public` onto a freshly inserted signature line (the inferred type),
    matching the binding's indentation and the member's bare name. The engine
    re-derives the file's diagnostics from the salsa accumulators, so the
    suggestions exactly match `fai check`'s.
  - **Inlay hints & semantic tokens.** Inlay hints annotate every variable binder
    (parameters, lambda binders, local `let`s, match binders — Fai binders carry
    no inline annotation) with its inferred type, read from the per-body pattern
    types. Semantic tokens classify the lexer's token stream: keywords, literals,
    operators, and comments syntactically; identifiers by resolution (a function
    vs. value definition, a constructor, a local, a builtin) where a name
    reference resolves, the qualifier of a `Module.member` as a namespace, and
    otherwise by casing (a lower name is a variable, an upper one a type). The
    engine yields byte-range tokens; the server splits any multi-line token and
    delta-encodes them in UTF-16 against the advertised legend.

Inference tuning, primitive borrowing & intra-build parallelism
(measurement-driven; correctness-neutral — inferred types, diagnostics, and
program output are unchanged, guarded by the full type/golden suite):

- **D92 Solver representation & read walks: `Rc`-shared types, borrowing, and
  memoization.** The mutable solver's `SolveTy` represented application/arrow
  children with `Box`, so `resolve_shallow` deep-cloned the whole structure on
  every call — quadratic when unifying large types, cubic for the occurs check
  over a growing curried type (the dominant cost the benches surfaced). The fix:
  application/arrow children are now `Rc`, so resolving/cloning a representative
  is O(1); the read-only walks (occurs, free-variable collection) **borrow**
  (no clone) and **memoize** bound representatives, so a variable shared across a
  type (a DAG, e.g. `(p, p)` repeated) is expanded once. Unification also
  **path-compresses** the variable→variable chain it walks (only variable links
  are rewritten, never structures), keeping the repeated resolution of long
  result-variable chains (left-nested arithmetic / if-else) linear. Always-on
  thread-local **work counters** (`fai-types/src/perf.rs`) make this observable
  and let `perf_guards.rs` gate the complexity deterministically. Rejected as
  measured-not-worthwhile: a structural "variable-free" cache to skip ground
  subtrees in the occurs walk (a residual O(n²) over long *ground* application
  chains) — once `Rc` removed the clone cost the residual walk is microseconds,
  dominated by fixed overhead, and the cache only added a per-node lookup to every
  unification (it regressed the common path), so it was dropped.

- **D93 Local-`let` generalization by binding level (rank-based).** Generalizing a
  local `let` recomputed the environment's free type variables by walking every
  in-scope local — O(n²) in block size. Replaced with the standard rank/level
  scheme: each free variable records the binding depth at which it was created, a
  generalizable `let`'s right-hand side is inferred one level deeper, unifying a
  variable with an outer one lowers its level (fused into the occurs walk, which
  now also lowers as it goes), and the `let` quantifies exactly the variables
  whose level is deeper than the enclosing scope — equivalent to "free in the
  value but not the environment", computed in time proportional to the value's
  type, not the environment's size. Top-level/SCC generalization is unchanged (it
  has no enclosing environment, so it still quantifies every remaining free
  variable). The value restriction, the constrained-variable exclusion (so a
  `Numeric` local still defaults to `Int`), and the "locals do not generalize row
  variables" behavior are all preserved exactly.

- **D94 Primitive borrowing for inspect-only operations (two-variant ABI).** `=`,
  structural `compare`, and the `String` operations that only read their inputs —
  the readers (`length`, `contains`) and the read-and-rebuild builders
  (`toUpper`/`toLower`/`trim`/`split`/`++`/`join`) — were consumed (dropped) by
  the runtime, forcing a caller to duplicate a value it still needed (and, by
  sharing it, defeating in-place reuse). They now have **non-consuming runtime
  variants** (`fai_equal_borrowed`, `fai_to_upper_borrowed`, …), and the operands
  are **borrowed when boxed**. (`++` was later removed from this borrowing set: it
  **owns** both operands so it can append into a uniquely-owned left buffer in
  place — see D124.) One predicate — `Prim::borrows_operand`, on the
  operand type, in `fai-core` — drives reference counting, the RC soundness
  interpreter, and code generation's choice of runtime symbol, so the caller's
  drop and the runtime's (non-)consumption always agree by construction.
  **Immediate operands keep the consuming variant** (the hot `match` tag-test path
  is unchanged), so borrowing only applies where it removes real dup/drop churn.
  Chosen over a single uniformly-non-consuming variant, which would have pushed
  drops and let-bindings onto the immediate operand path.

- **D95 Intra-build parallelism via per-worker database clones.** salsa databases
  are `Send` but not `Sync`, so a `&dyn Db` cannot be shared across threads;
  parallelism instead gives each worker its own database handle (a cheap clone
  sharing the underlying storage and memoization, with salsa coordinating
  concurrent query execution). To keep the `&dyn Db` seam, the `Db` trait gains a
  `clone_box(&self) -> Box<dyn Db>` and `Box<dyn Db>` implements `Clone` (via
  `clone_box`; sound by the orphan rule because `Box` is `#[fundamental]` and
  `dyn Db` is local), so it is `Clone + Send` and works as a rayon `map_with`
  seed (cloned per worker). The per-definition AOT object emission and the
  lower/reference-count gathers for the run paths (`jit_run_program`,
  `build_run_bundle`) run across the rayon pool; **order is preserved** (indexed
  `collect`), so the linker input and the run bundle stay deterministic. This is
  **intra-command** parallelism only — it does not change the daemon's
  per-command serialization (D57); concurrent *requests* remain future work. (The
  JIT compile's per-function code generation is parallelized too — see D96.)
  Chosen over a generic `build_native<DB: Db + Clone>` (which would push the
  concrete database type through the driver seam) and over sharing a `&dyn Db`
  (impossible: not `Sync`).

- **D96 Parallel per-function JIT code generation (compile/define split).** The
  JIT compiles all definitions into one shared `JITModule`, which a worker cannot
  mutate concurrently, so the naive loop is serial. Split the work the way
  `Module::define_function` does internally: build each function's Cranelift IR
  serially (it must mutate the module — declaring callees, runtime imports, and
  string data), then run `Context::compile` (the expensive
  legalize/register-allocate/encode step) **in parallel** across a rayon pool —
  it needs only the module's read-only, `Sync` ISA — and finally register the
  compiled machine code serially via `define_function_bytes`. Code generation is
  factored into `build_def`/`build_fn` (build only, returning an uncompiled
  `Context`) shared by both back ends: the AOT path defines each context
  serially (it is already parallel across whole per-definition modules, D95), the
  JIT path compiles the collected contexts in parallel. The remaining serial
  parts — IR building and `finalize_definitions` (linking/relocating the shared
  image) — bound the speedup (~1.4× on a 200-tiny-function program; more as
  per-function code grows). Parallelizing IR building too would require
  pre-declaring every symbol so building never mutates the module — a larger
  refactor, deferred.

- **D97 Daemon hardening: a bounded native-object cache and per-command latency.**
  The warm daemon keeps one salsa database for its lifetime. Salsa stores one
  memo per query *key* (replaced, not accumulated, across edits), so the warm
  front-end memos track workspace size — that is the daemon's intended working
  set and is left unbounded. The one explicitly growable, large payload is
  `object_code` (a relocatable object per definition, also backed by the on-disk
  cache), so it is made LRU-capable (`#[salsa::tracked(lru = 0)]` — `0` is
  unbounded, so the one-shot CLI and tests are unaffected) and the daemon caps it
  at startup via `Session::set_object_cache_capacity` (`FAI_DAEMON_OBJECT_CACHE`,
  default 1024); over-capacity blobs are evicted at the next revision (salsa's
  per-revision hook, driven by the daemon's disk-sync) and re-read from the
  on-disk cache on demand, so eviction only trades memory for a lookup. For
  latency profiling, the daemon times each served `Command` (the check/query/fmt/
  build path; `run` is excluded — it is dominated by the worker's own execution)
  and reports the count, total, and slowest in `fai daemon status`. Chosen over
  bounding the front-end queries (which would defeat the daemon's whole purpose)
  and over a coarse RSS-watchdog Session rebuild (unnecessary given memory tracks
  workspace size; deferred as a safety valve if a pathological case appears).
  Cross-request concurrency remains future work (D57).

- **D98 Iterative drop: release a dead structure with an explicit worklist.**
  Releasing a dead heap object recursed through a per-kind child scan that called
  `fai_drop` on each child, so freeing a deep structure (e.g. a long list)
  recursed once per element and could overflow the native stack. `fai_drop` now
  decrements and, on reaching zero, drains the object's reference-counted children
  with an explicit worklist (a fixed inline buffer with a heap spill), enqueuing
  grandchildren as cells die; `fai_drop_reuse` releases a reset cell's children
  through the same path. The descriptor no longer carries a child-scan function
  pointer — an object's child layout is recovered from its kind (its descriptor
  address). So no structure overflows the stack when it is freed, regardless of
  depth, while the common case (decrementing a still-shared value) touches no
  worklist. The worklist's working set is constant for an immediate-headed list
  and bounded by the structure's branching otherwise (always heap, never native
  stack).

- **D99 Flatten self-tail-recursion into a loop (tail-call/TRMC).** A transform in
  `fai-rc`, run after dup/drop and reuse, rewrites a self-tail-recursive entry
  function into a loop.
  - **Full constructor-modulo eligibility.** Every reference to the function itself is a
    **saturated self-call in tail position** — either plain (a tail-call loop) or
    threaded through a **chain of one or more tail constructors** (the "modulo cons"
    case, e.g. `x :: f r` or `x :: x :: f r`). The recursive call may sit at any
    field index; a constructor argument after it (in evaluation order) is hoisted
    ahead of the back-edge only when it is **pure and total**, preserving observable
    effect/abort order. Purity/totality is decided by the `is_pure_total` analysis:
    no capability effect, no integer division/remainder that could abort (a non-zero
    *literal* divisor cannot), and no call except a saturated/partial application of
    a statically known top-level function that is itself pure and total. Since Fai
    has no loops, an acyclic call graph implies termination, so **recursion is
    conservatively excluded** (a function reachable from itself is treated as
    not-total — proving its termination is undecidable); this falls out of a salsa
    cycle whose members resolve to "not pure-total". The recursion must flow
    *linearly* — used exactly once at each step, carried whole through each cell — so
    two self-calls in one constructor (`Node (f l) (f r)`), a non-tail self-call, or
    another self-reference prevents this constructor-modulo rewrite. A separate
    fallback still flattens ordinary saturated tail calls: non-tail calls in
    conditions, arguments and constructors keep their normal entries and order.
    Thus Ackermann's outer recursive call is a back-edge while its inner argument
    call still uses the stack. A function with no ordinary tail call remains
    unchanged when the full constructor-modulo rule does not apply.
    Remaining evidence-fused row-polymorphic calls use their actual uniform entry:
    arguments are spilled, scalar Floats are raw slot bits, and borrowed operands
    remain caller-owned. They do not take the register ABI or the owned wrapper.
    Small scalar-only ABI definitions with no ordinary self-tail call can peel
    bounded levels of non-tail self-calls. Parameter count, source size and
    copied-body work are bounded. Small branching bodies can use a second layer,
    and the smallest a third, within the same shared copy budget. Inserted bodies
    are not revisited within a traversal. Argument
    bindings retain types and evaluation order. Mixed tail/non-tail recursion is
    left to loop lowering, avoiding duplicated loop branches and register pressure.
    Tail recursion modulo wrapping Int addition can carry pending additions in
    an internal join parameter without changing the public ABI. The recursive
    result must be used once by an immediate addition with an already-evaluated
    Int; unsupported cleanup or result uses remain ordinary calls. Other recursive
    calls retain their order, and Float arithmetic is never reassociated. Linear
    integer recursion stays unpeeled so this accumulator lowering can see it.
    Generated function entries use a 64-byte minimum alignment in both AOT and
    JIT images, reducing instruction-fetch sensitivity to unrelated object sizes.
  - **Row-polymorphic functions flatten too.** A function carrying leading
    offset-evidence parameters calls itself *curried* — lowering partially applies
    it to its evidence and then to the real arguments
    (`App { App { self, [ev…] }, [args] }`). A fusion pre-pass **before** reference
    counting normalizes that nested application back to a single saturated
    `self ev… args`; the flattened loop then carries the evidence as ordinary
    loop-carried parameters, passed unchanged on every back-edge (Fai has no
    polymorphic recursion, so a self-call always threads its own evidence). Fusing
    before reference counting is essential: done afterward, a plain tail call's
    evidence — consumed early by the partial application and so `dup`/`drop`-balanced
    around it — would strand that `drop` once the call became a back-edge. As a side
    effect every saturated row-polymorphic self-call (even in a non-flattened
    function) becomes a direct call rather than building a partial-application
    closure.
  - **Mutual recursion flattens too (intra-module, plain-tail first cut).** A group
    of functions that tail-call one another in a cycle (e.g. `isEven`/`isOdd`) is
    reduced to *self*-recursion: a per-file analysis (`mutual_groups`) finds the
    plain-saturated-tail-call SCCs of size ≥ 2 whose every member is monomorphic,
    lambda-free, and references group members only through plain tail calls, then a
    synthetic **combined** function is built whose body dispatches on a leading tag
    parameter (`if tag == 0 then <member 0> else …`) with every group-internal tail
    call rewritten to a saturated *self*-call of the combined function carrying the
    target's tag. Ordinary reference counting and this very transform then turn it
    into one `Join`/`Recur` loop — so no new IR or code generation. Each member
    becomes a thin wrapper (`f args = combined(tag, args, padding)`). The combined
    function is not source-backed, so (like a contract harness) it is
    reference-counted in memory and assembled at build time — emitted as an extra
    object/def per group alongside the `fai_main` trampoline — leaving the cached
    per-definition `object_code` path untouched; reachability still finds members
    (and their callees) through their original bodies. Cross-module groups and
    constructor-wrapped ("modulo cons") mutual calls are left as ordinary recursion.
  - **Borrowing and loop lowering.** A changing parameter of a saturated tail
    self-call stays owned: releasing a fresh lent argument after the call would
    defeat loop lowering. Unchanged inspect-only parameters may remain borrowed.
    Consumed list cursors still release their cells as they advance, and arrays
    that are read and rebuilt stay owned to preserve in-place update opportunities.
    Structural comparisons and hashes borrow type-variable operands too; borrow
    inference follows the primitive's actual consuming-or-borrowing convention.
    Concrete Float array loads and owned-map transfers use typed `f64` loads,
    avoiding integer-register detours while preserving every stored bit pattern.
    Generic reads retain their layout check and uniform boxing boundary.
    Existing borrowed array parameters provide read-only evidence for length
    loads: the caller already retains their owner throughout the call, and an
    owned alias must copy before growing. This does not extend a lifetime.
    Consumed or changing array parameters retain ordinary memory dependencies.
    Concrete Bool, Char, Unit and raw-Float arrays are reference-free leaves at
    a typed release site. Their final buffer is freed without a slot scan; the
    wire projection preserves this element class. Int arrays still scan because
    full-width elements can own boxes. Unknown and nested arrays retain ordinary
    child release, and all paths retain the same final-owner and mapping policy.
    Counted Array builders carry an internal reserved-append operation. Their
    output starts empty in a fresh pre-sized buffer, is never supplied to a
    callback, and contains at most one output per input. Completed stores advance
    the initialized prefix in order. Debug/shadow builds check the capacity and
    uniqueness proof; concurrent execution uses the ordinary runtime push.
    List capacity hints alone do not establish this proof.
    The bulk repeat primitive also contributes its clamped length to bounds
    inference. A successful result has length at least its requested count;
    equality requires nonnegativity. Negative counts stay empty, and wrapping
    index arithmetic retains its own proof obligation.
    Typed Int field and array loads place the boxed full-width fallback out of the ordinary
    immediate scan, keeping the hot loop contiguous without changing stored values.
  - **IR.** A generic loop (`Join`/`Recur`) plus, for a constructor-wrapped
    recursion, **destination passing**: a non-reference-counted "hole" token (the
    same shape as a reuse token) threads through the loop; each iteration builds its
    cell with a placeholder recursive field, links it into the spine (`HoleFill`),
    and advances, and the base case fills the final hole (`HoleClose`). A recursion
    nested several constructors deep links a **chain** of `HoleFill`s (one per cell)
    — no new node: the cells are built in their original (reference-count) order and
    then linked outermost-first, so the outer cell goes at the loop hole and each
    inner cell into its parent's recursive field. The per-iteration reuse token is
    consumed by one cell build **before** the back-edge, so a unique list still
    rebuilds with zero fresh allocations for that cell. The nodes flow through the
    pretty-printer, the content fingerprint, and the daemon wire form.
  - **Code generation.** A Cranelift loop: the header carries the loop locals as
    variables (sealed after its `Recur` back-edges), the holes lower to inline
    pointer stores into a per-frame result slot, and a tail-position translator
    routes `Recur` to the header and the base/`HoleClose` to the loop exit.
  - **Soundness.** The abstract reference-count interpreter models the new nodes
    (the hole as a linear token; loop balance via the existing per-path consistency
    check), so the corpus and whole-program oracles cover the transformed output;
    the differential allocation tests confirm a unique list still recycles its
    spine (for monomorphic, row-polymorphic, *and* nested-constructor rebuilds), and
    deep end-to-end runs (JIT and AOT) confirm constant stack and a leak-free exit
    (including a deep mutual `isEven`/`isOdd`). The reorder-safety of hoisting a
    later argument is **not** covered by the reference-count oracle (it does not
    model effect ordering), so the `is_pure_total` analysis is the guarantee and
    carries its own conservative test matrix; likewise the combined function for a
    mutual group is reference-counted and checked like any other definition. The
    remaining noted future generalizations are **cross-module** mutual groups and
    **constructor-wrapped ("modulo cons") mutual** calls (the test harness also does
    not flatten mutual recursion, which is harmless on its small generated inputs).

- **D100 Inter-procedural argument borrowing (amends D79).** Borrow inference now
  consults callees' signatures, so a parameter only *forwarded* to another
  function's borrowing parameter is itself borrowed. This implements the
  "future refinement" D79 named, superseding its self-contained/acyclic property.
  - **The exploit.** In `call_arg_borrows`, a saturated direct call to another
    function reads that function's `borrow_signature` (gated by `exploitable_at`,
    the same saturation test code generation uses for a direct call), so the args
    it lends mirror the callee's borrowed parameters. A self-call still uses the
    in-progress signature from the function's own local fixpoint (so self-recursion
    — the common case — never enters a salsa cycle).
  - **Sound regardless of precision.** Borrowing is sound by construction (a
    borrowed parameter is a capture: duplicated on a consuming use, never dropped;
    the caller releases it), so over- or under-borrowing only adds or removes a
    dup — never a leak or double free. The same `borrow_signature` feeds the RC
    pass (`arg_borrows`), code generation (the two-entry-point ABI), and the
    soundness interpreter, so the caller-side drops always match the assumed sig.
  - **Cycles: the first deliberate salsa cycle.** An acyclic call graph resolves
    as ordinary query dependencies. Cross-module mutual recursion (which the call
    graph permits — unlike the type-SCC graph, signatures do **not** cut a real
    call, so a borrow SCC can span files) forms a salsa cycle resolved by a
    **monotone fixpoint** (`cycle_fn`/`cycle_initial`, `CycleRecoveryStrategy::
    Fixpoint`). It starts **optimistic** — every parameter borrowed (the top of the
    lattice) — so it converges to the *greatest*, most precise, sound signature; an
    all-owned start would be a trivial fixpoint that never borrows across a cycle.
    The step is monotone (a more-borrowed callee can only make a forwarding caller
    more-borrowed) over a finite lattice, so it converges in a few rounds; a
    high-iteration **fallback to all-owned** keeps the query total for a
    pathologically large recursion cluster, well below salsa's own iteration cap.
    This is the project's first use of salsa cycle recovery — chosen over a manual
    cross-module call-SCC + joint fixpoint because it is far smaller and keeps the
    per-definition incremental model (no whole-call-graph SCC query).
  - **Firewall.** `borrow_signature(A)` now depends on its saturated callees'
    `borrow_signature`. Early cutoff on the small `BorrowSig` value bounds the
    ripple: editing a callee body re-runs a forwarding caller's
    `borrow_signature`/`rc`/`object_code` only when the callee's borrow signature
    actually changes — analogous to a public-signature change, and confirmed
    workspace-size-independent by the perf guards.

- **D101 Inline drops of monomorphic data cells (extends D78).** Code generation
  now releases a dropped local whose static type is a fixed-shape data cell — a
  non-empty **closed record** or a **tuple** — with inlined IR instead of a
  `fai_drop` call.
  - **What it emits.** Decrement the cell's reference count in place; branch on
    zero; on the dead path load each **boxed** field at its constant offset and
    release it with `fai_drop` (immediate fields — `Bool`/`Unit`/`Char` — are
    skipped at compile time), then reclaim the cell's memory with a new `fai_free`
    runtime export. The common still-shared case is the bare decrement-and-branch.
  - **What it actually saves (premise corrected).** There is no indirect "scan"
    call to remove: `fai_drop` recovers a dead object's children by **comparing its
    descriptor address** against the known kinds (data is compared first), not by an
    indirect call through a function pointer. The inlining saves the `fai_drop`
    call, that descriptor load and comparison, the field-count-from-size
    arithmetic, and the per-immediate-field `is_boxed` checks of the runtime's
    field loop. The win is small (after reuse, hot-path cells are recycled, not
    dropped); it is taken because it is correctness-neutral and immediate fields
    then drop for free.
  - **Scope (sound by construction).** Only **closed** records (exact field count)
    and tuples qualify: a value of such a type is always a boxed cell with exactly
    those fields at the canonical layout offsets (records sorted by label, tuples
    positional), with no constructor-tag variation. Excluded — discriminated unions
    and `List` (field count varies by tag), open/row-polymorphic records (unknown
    count), the empty record (a tagged immediate), and anything reached only as a
    **parameter** (parameter types are absent from code generation's `let`-value
    type map, so they take the runtime path). Children are released through
    `fai_drop` rather than recursing the inlining, so deep structures stay
    iterative and the emitted code stays small; the cell is freed **last** — the
    heap is acyclic, so a child drop can never reach the parent, and the field
    pointers are read before the free.
  - **Width cap.** A cell with more than eight **boxed** fields takes the runtime
    path, bounding generated-code growth (immediate fields are free to skip and do
    not count toward the cap, so a wide mostly-immediate record still inlines).
  - **The IR is unchanged.** This is purely a code-generation lowering of the
    existing `Drop` node, so the reference-count soundness interpreter is
    unaffected. `fai_free(v)` reclaims a dead, child-released cell's memory and
    decrements the live-object counter (debug-only; see D110) — an
    `unsafe extern "C"` carrying the precondition the inlined drop establishes.
  - **Acceptance.** A classifier unit-test matrix pins which static types
    specialize; an IR-inspection test pins that a specialized drop emits a
    reference-count branch (`brif`) while a `List` drop does not; and a behavioral
    matrix (record with a boxed child, tuple, all-immediate record, nested record,
    tail-position loop drop, shared `rc > 1` drop) exits leak-free with the expected
    output.

- **D102 A leading `|` on a union is optional (refines D-era union syntax).** A
  discriminated union may be written without the leading pipe — `type T = A | B`,
  the same union as the canonical `| A | B`. The parser reads the type body as a
  type expression and, if a `|` follows, reinterprets it as the first variant
  (its application spine `Con atom…` is the constructor name and its field types)
  and parses the remaining `| …` variants.
  - **Why it is unambiguous.** A union is signalled by the presence of a `|`; no
    transparent alias has a top-level `|` (record-row `|` lives inside `{ … }`,
    and there is no structural-union type). The previous behavior silently parsed
    `type T = A | B` as an alias to `A` and dropped `| B`, which was a latent
    bug, not a competing meaning.
  - **Spellings.** Because `|` is a layout *continuation* token, the single-line,
    inline-first-variant (`type T = A` then `  | B`), and
    indented-without-leading-pipe forms all parse to one union. `fai fmt`
    normalizes every spelling back to the canonical leading-pipe form, so the
    canonical layout is unchanged.
  - **Limit.** A lone nullary variant still needs the pipe: `type T = A` (no `|`)
    stays a transparent alias, since nothing distinguishes it from one. A
    qualified or non-constructor head before the `|` is a recoverable syntax
    error.
  - **Exhaustiveness robustness (fixes #27).** Independently, the usefulness
    checker no longer panics on an arity-inconsistent pattern matrix. An
    unresolved constructor (whose tag/arity are unknown) is lowered to a unique,
    unmatchable value rather than to tag 0 — so it cannot collide with a real
    first constructor and leave a matrix row shorter than its column — and the
    matrix split/first-column reads guard against short rows. The unbound-name
    error is reported as before; the bogus arm is no longer also flagged
    unreachable.
- **D103 Isolated-worker contract execution + daemon `test`, resume-on-crash
  (supersedes the in-process part of D83; reuses D63–D65).** `fai test` no longer
  checks contracts in-process. The warm front end builds a portable
  **`TestWireBundle`** — the synthesized harness/property/`Arbitrary` defs plus
  the reachable callees, and the list of contract entries with their generator
  configuration — and a supervisor ships it to the same isolated worker `fai run`
  uses (a hidden `__test-worker` subcommand) under a wall-clock timeout
  (`FAI_TEST_TIMEOUT_MS`) and the self-imposed `RLIMIT_CPU`. The worker JIT-compiles
  the bundle once and applies each contract from a start index, streaming one
  newline-delimited result frame per contract (position, pass/fail, raw
  counterexample, live-object delta) **after** fully dropping each result.
  - **Resume on crash.** A generated input that drives a body into a runtime trap
    (e.g. integer division by zero, which the runtime turns into a process abort)
    kills *the worker*, not the run: the supervisor takes the first un-acked
    contract as the culprit, records it as **`FAI6003`** (aborted; a timeout is the
    same code), and re-spawns a worker to resume after it. Each spawn advances past
    at least one contract, so the loop terminates in at most *n* spawns. The
    happy path is a single worker, a single JIT. The resume state machine is pure
    over a spawn closure (unit-tested with a mock spawner).
  - **One execution path.** The worker, the in-process `fai_driver::test` library
    entry point (retained for the corpus tests; no isolation, for known-safe
    inputs), and the daemon all share one `run_contracts` over the reconstructed
    bundle, so behavior is identical; only the spawn/resume wrapper is worker-only.
  - **Daemon + streaming.** The daemon serves `test` as a dedicated streaming
    request (like `run`): it builds the plan under the session lock, supervises the
    worker(s) **off-lock** streaming each contract as a `$/testEvent`, then renders
    the report under the lock as the terminal result. The CLI prints live
    per-contract lines (human mode) from the same shared formatter in both paths
    and the same final report, so warm output is byte-identical to `--no-daemon`.
  - **Per-contract config + richer output.** Each contract carries its own
    `seed`/`trials`/`max_size` in the bundle (uniform — the global flags — for now;
    the structure admits a future per-property source override) and the JSON
    `TestOutput` gains a top-level `seed` and an `events` array (one `TestEvent`
    per contract: source key, ordinal, subject symbol, kind, status, counterexample, and the
    config it ran with). The per-contract live-object soundness check moves into
    the worker (a nonzero delta is a located internal error).
    Contract identity is the logical source path plus loader-controlled origin
    and file-local ordinal; optional subjects are only labels. These keys survive
    filtering and worker restarts, including failed and not-runnable contracts.
    JSON adds the source key compatibly; daemon protocol 3 requires it.
  - **Wire types fix (corrects D63).** Codegen does *not* fully ignore node types:
    it reads the first operand's type to pick the borrowed vs owned runtime variant
    of an inspect-only primitive (`=`, `compare`, the `String` ops), the same
    decision reference counting made when it inserted the matching drops. The wire
    form drops types, so that decision was being re-derived from a placeholder type
    and silently flipped — a latent double-free for any boxed structural `=`/
    `compare`/`String` op shipped to a worker (it never bit `run` because such
    programs were rare, but property bodies hit it constantly). The bundle now
    carries the borrow decision per primitive and restores it as a boxed-type
    marker on the first operand; the other type uses in codegen
    (immediate/fixed-shape drop) are optimizations that safely fall back when the
    type is a placeholder.

Editor integration:

- **D103 VS Code extension (`editors/vscode/`).** An official editor integration:
  a thin `vscode-languageclient` for the `fai lsp` server, a `fai` language
  contribution + `language-configuration.json`, and a TextMate grammar
  (`source.fai`) for highlighting. It lives outside the Cargo workspace, with its
  own TypeScript/esbuild tooling and a separate CI workflow.
  - **Multi-root is client-side.** `fai lsp` is single-root by construction (it
    opens one warm `Session` for the root it is handed and does **not** read the
    LSP `rootUri`/`workspaceFolders`), matching the per-workspace-root
    session/daemon/cache model. So the client launches **one server per workspace
    folder**, passing the root as `fai lsp --project <folder>` (plus `cwd`), and
    confines each client to its folder with a document-selector glob; servers
    start/stop as folders are added/removed. A `.fai` file outside every folder
    gets highlighting but no language features. This needs no compiler change; a
    single server multiplexing roots was rejected as a large `fai-lsp` refactor at
    the wrong layer.
  - **Shipped as CommonJS, authored as ESM.** VS Code cannot load an ESM
    extension entry point (microsoft/vscode#130367 is open/backlog; the 1.94 ESM
    migration was core-only and explicitly excluded extensions), so esbuild emits
    a CommonJS `dist/extension.cjs` even though the source and the test are
    authored as ES modules. Only `vscode` is external; everything else
    (including `vscode-languageclient`) is bundled, so the package ships no
    `node_modules`.
  - **The grammar is a highlighting aid, pinned against drift.** `fai-syntax`
    stays the single source of truth (R18). The grammar mirrors the lexer's
    dispatch order (the `'a'` char-literal vs `'a` type-variable rule, the three
    comment forms, `_`-separated/hex/oct/bin/float numerics, maximal-munch
    operators with the reserved `-> :: = | :` carved out, upper-vs-lower idents).
    A Node test tokenizes every `samples/*.fai` and fails on any `invalid` scope
    or any non-whitespace span left with only the root `source.fai` scope, so a
    lexer change that the grammar does not track breaks CI. Stronger golden token
    snapshots were rejected to keep maintenance low.

- **D104 Informational CI benchmark report (optional, manual-only).** The wall-clock
  bench workflow is disabled by default. Intentional runs exist to **publish a report**, never to
  gate on timings. A separate `Benchmarks` workflow (`.github/workflows/bench.yml`)
  can run `cargo bench` on demand after explicitly re-enabling it (a single
  Linux runner, `DIVAN_MAX_TIME` bounding the heavy cases), renders a Markdown
  summary onto the run page, and uploads the raw output plus a parsed
  `bench-results.json` as artifacts. The deterministic guard tests remain the
  **sole** performance gate (shared runners are too noisy to gate on timings);
  every other CI run still merely compiles the benches to prevent bitrot.
  Trend-over-time tracking is deliberately left to the artifacts (no
  gh-pages/threshold automation) to keep the anti-flakiness stance intact.
  - **Required-check-only automation.** Automatic CI reserves runner capacity for
    the four branch-protection checks: lint, Linux unit/e2e, macOS platform tests,
    and Windows platform tests. Miri and the property job are disabled; the
    Benchmarks, Editors, Fuzz, and deep-property workflows have manual-only triggers
    and are disabled in repository settings. The test code and local commands
    remain available, and the named unit/property partition is still checked.
    Intentional benchmark runs use `DIVAN_MAX_TIME=120`, fail on crashes or wrong
    results, and never gate on timings.
  - **Delivered-binary validation.** Timing and memory suites share answer validation across Fai,
    Rust, and available OCaml baselines. An untimed AOT run checks the exact
    workload's answer; every timed subprocess checks its exit status. Memory
    measurements check both answer and status before reporting, with the oracle
    computed once outside measurements. Failure output includes stdout/stderr.
  - **Parsing divan, not a new harness.** divan has no machine-readable output,
    so a small in-tree tool (`fai-tests`' `bench_summary` module + `bench-summary`
    bin, unit-tested over a captured fixture) parses its Unicode-tree text. Writing
    the parser in Rust (rather than a shell/Python script) keeps it covered by the
    normal test suite; it degrades gracefully (an unrecognized line is skipped)
    so a divan format change thins the report instead of failing the job.
  - **Generated current-state trackers.** A strict `performance-report` layer
    validates complete snapshots before generating the Perceus allocation/space,
    cross-language process-memory and cross-language runtime issue bodies. It
    reuses the benchmark parser and eligibility policy, rejects missing/corrupt
    observations, and retains explicit source, executable and instrumentation
    identities. `scripts/performance.py` pins a freshly fetched main revision,
    runs suites serially, supports same-snapshot resumption and publishes verified
    bodies. Prior snapshots live in versioned evidence archives. The configured
    superseded trackers close only after all three replacements are verified;
    concrete bug and implementation issues remain separate work items.
    Process-memory ratios retain application cases and baseline-dominated
    observations as explicitly labelled whole-process comparisons. Eligibility
    is pairwise provenance, instrumentation and sample coverage; floor share is
    descriptive. The timing report keeps its separate matched-kernel/floor gate.
    Memory schema `isolated-memory-v3` uses independently declared input curves
    and additional materialized-storage fixtures. A parent observes current and
    peak RSS while native children pause before work and after consuming their
    results; neither self-measurement allocations nor forced collection change
    those boundaries. Snapshot schema 2 requires the paired current-RSS records;
    retained peak-only checkpoints keep their own identities and interpretation.
    Matched kernels and application comparisons have independent report sections.
    Kernel runtime summaries and rankings include only qualified kernels;
    application warm and end-to-end timings have their own tables. Total-RSS
    summaries report arithmetic/geometric means and nearest-rank p90 of unrounded
    case ratios with paired coverage within each category, accompanied by its
    own peak/residency tables and input axes. There is no blended all-case average.
    Equal weighting is per workload/input/repetition case within a category;
    aggregate process footprints are not a count of compiler-memory wins.
    Reader-facing headings use **Shared algorithms** and **Standard-library
    workloads**, retaining the raw classification tags. Overview tables select
    the largest registered input consistently, with the lowest repetition count
    for RSS, while summaries retain every declared case. Full curves, overhead,
    complete-process timing, before/after residency and provenance are expandable.
    Readable names link to measured source, units are human-sized, and ratios use
    unrounded observations. Omitted ratios have short explanations rather than
    repeated status columns or a classification legend.
    Presentation is a standalone Python package outside the compiler build
    fingerprint. The Rust validator exports versioned full-precision report data,
    including qualified ratios, omission reasons and statistics. Python formats
    that data and has two representative integration fixtures. CI selects a
    Python-only lane for presentation edits; exporter and infrastructure changes
    retain full checks. Retained exporter identities and Python source hashes
    bind each published presentation to the original measurement snapshot.
    Reviewed workload contracts fix the logical algorithm, construction and
    materialization phases, and traversal order before measurement. Sorting uses
    explicit shared algorithms and general shuffled input; native library sorts
    retain separate distribution controls. Parser evaluation uses linked work
    and value stacks on all peers, keeping deep inputs off the native stack.
    String prefixes and split results remain materialized until their consumers;
    native views, copies, ASCII evidence and reclamation are observable costs.
    Hash tables start empty without insertion-count reservation, while their
    distinct probing, chaining and growth policies keep them application cases.
    UTF-8 builders use one classification policy across compute and memory.
    Catalogs retain per-pair differences, and separate-process input preflights
    record raw answers bound to the exact measured executables. Correcting a
    workload requires a new contract and fresh measurements, not reclassification
    of historical observations.
  - **`edit→test` measured at two levels.** The contract loop is benched both
    in-process (`fai-tests`' `contracts` bench — front end + synthesize + JIT +
    run, scaling to large workspaces) and end-to-end through the real binary and
    its daemon (`fai-cli`'s `test_loop` bench — adding the client/daemon round trip
    and the worker subprocess + IPC). No new deterministic guard was added: the
    incremental front end it exercises is already guarded, and synthesis + JIT are
    per-run by design and so not deterministically countable.
  - **Language-server benches over real code, linked to source.** Beyond the
    synthetic corpus, the `lsp` bench probes a hand-written multi-module
    application (`fai-corpus`'s `realworld` fixtures, living under `samples/` so the
    sample suite keeps them green). Each probe's divan argument label is its
    `<path>.fai#Lnn` source location, so the rendered report links every
    real-world row to the exact line it measured. The corpus generator itself moved
    into the standalone `fai-corpus` crate so both `fai-tests` and `fai-cli`'s
    benches can share it without a dependency cycle.

- **D105 Daemon traffic tap (realizes the D15 "JSON tap").** `fai daemon tap`
  observes a workspace daemon's live traffic for debugging. A `Tap` request turns
  its connection into a passive subscriber; the daemon then **broadcasts** a JSON
  decode of every frame read or written on every *other* connection (requests,
  responses, streamed `$/output`, `$/testEvent`) as a `TapFrame { conn, direction,
  json }`, which the client prints one per line. This is the cross-connection
  surface D15 anticipated when it kept binary framing "a JSON tap keeps
  debuggability".
  - **One read/write choke point.** Each served connection runs through a `Conn`
    wrapper whose `read`/`send` mirror the frame to subscribers, so the tap feed
    is complete without each call site remembering to broadcast. The cost is gated
    on a relaxed atomic: with no tap attached (the common case) a broadcast is one
    load and the frame is never serialized, so the warm `run`/`test` streaming
    path is unaffected.
  - **Best-effort, bounded delivery.** Subscribers have a bounded buffer; a tap
    that falls behind drops the surplus rather than throttling the connection
    producing it (a debug observer must never affect real work), and a
    disconnected tap is pruned on the next broadcast. The subscription is
    acknowledged (`Ok`) *before* streaming, so a client that waits for the ack
    observes every later frame with no startup race. `tap` auto-spawns a daemon
    like `start`. Rejected: an unbounded buffer (a forgotten tap could grow daemon
    memory without bound).
- **D106 `fai check` evaluates closed `example` contracts (extends D12/D84;
  reuses D103).** A closed `example` has no binders, so it can be evaluated
  eagerly without generation. `fai check` now does so: after the selection
  type-checks clean, each closed `example` in the selected files is run and a
  failure is reported as the located **`FAI6001`** — the same diagnostic `fai
  test` produces — so a wrong example is caught in the fast inner loop, not only
  by `fai test`.
  - **Reuse the isolated worker, not in-process evaluation.** An example can trap
    (e.g. division by zero) or loop, which would crash or hang the checker — fatal
    in the warm daemon. So check reuses the **same `__test-worker` subprocess**
    `fai test` uses (D103): it builds an example-only `TestPlan`
    (`build_example_plan`, `forall`s excluded) and runs it under a **shorter
    wall-clock limit** (`FAI_CHECK_TIMEOUT_MS`, default 10s) than the test limit,
    because the daemon serves check **under the session lock** (the generic
    command path, not a dedicated off-lock handler — a deliberate
    simplicity/responsiveness trade, since the happy path is one fast JIT and a
    runaway example is bounded by the short limit). Off-lock execution and
    memoizing results by the reachable rc-hash are noted as future work.
  - **Definite failures only.** Check reports `FAI6001` and nothing else: an
    example that aborts/times out (`FAI6003`), one that cannot be compiled
    (`FAI6002`), and a live-object leak are all dropped here, leaving `fai test`
    authoritative for them and for every `forall`. A type error skips example
    evaluation entirely (the body could not be compiled soundly), and a file with
    no example pays nothing (no plan, no worker).
  - **Opt-out.** `fai check --no-examples` restores a pure type-check (an
    `examples` flag on the `Check` command spec, flowing to the daemon). The
    front-end `check` query stays pure — example evaluation lives in the command
    path — so the LSP's per-keystroke diagnostics and the incremental firewall are
    unchanged.
  - **Editor: on save, not per keystroke.** The language server evaluates the
    saved file's examples on `didSave` (in the worker) and caches the failures per
    file, re-attaching them to that file's published diagnostics until the file is
    edited (which clears them, to be recomputed on the next save) or closed.
    Running on save — not on every change — keeps typing responsive; the
    `examples` initialization option (surfaced as the `fai.examples` VS Code
    setting) disables it.
- **D107 Native `Char` (supersedes the `Char` omission in D86).** `Char` is a
  first-class native type, not just a lexer distinction. The lexer/parser/types
  already handled it; this makes it compile, run, and generate.
  - **Representation: an immediate, like `Int`/`Bool`.** A `Char` is a tagged
    Unicode scalar value, `(codepoint << 1) | 1`. A code point fits the 63-bit
    immediate payload, so there is no heap descriptor and no boxing (unlike
    `Float`, which is boxed because it needs all 64 bits). Because it is an
    immediate that shares the `Int` encoding, structural equality and ordering
    work through the existing immediate paths with no new `fai_equal`/`fai_compare`
    branch, and reference counting treats it as a no-op. Codegen already
    classified `Con::Char` as immediate; lowering now emits `Lit::Char`.
  - **Four prelude-private intrinsics.** `charToString` (a one-character
    `String`), `charToCode`/`charFromCode` (the Char/Int conversions — typed
    bitcasts, implemented as the identity at runtime since the encodings
    coincide), and `isValidCharCode` (range/surrogate check). `std/primitives/Char.fai`
    exposes `toString`, `toCode`, and a total `fromCode : Int -> Option Char`
    written as `if isValidCharCode n then Some (charFromCode n) else None` — the
    `Option` is built in Fai, keeping the runtime ADT-agnostic (the same split as
    the `FileSystem`/`Env` hosts in D-era capability wiring). Naming follows the
    representation-conversion precedent (`Float.toBits`/`fromBits`), not a
    numeric-cast spelling.
  - **Generator.** `Test.char` draws across the whole valid range (an invalid
    surrogate/out-of-range draw falls back to `'a'`) and shrinks toward `'a'`. Its
    renderer prints a valid Fai char literal — printable ASCII verbatim, the quote
    and backslash and the common control characters as named escapes, and anything
    else as `\u{hex}` (hex built in Fai from the bitwise `Int` intrinsics) — so a
    counterexample is unambiguous and always renderable. The contract harness maps
    a `Char` binder to it, so a `forall` over a `Char` is runnable (no longer
    `FAI6002`).

- **D108 Inline integer/boolean primitives with an immediate fast path (extends
  D70/D71; companion to the `opt=speed` codegen).** The hot integer primitives —
  `+ - *`, the `< <= > >=` comparisons, the bitwise `and/or/xor`, the shifts,
  unary `complement`, boolean `not`, and structural `=`/`compare` **on
  immediate-representable operands** — compile to inline machine code instead of an
  out-of-line runtime call per operation. Division and remainder were left as calls
  here (they fault on a zero divisor) but are inlined by a later refinement (see
  D117); the `Float` operations stay calls (a boxed `Float` would add a heap box and
  operand drops, so inlining waits on unboxing them).
  - **What it emits.** The fast path mirrors the runtime (`unbox_int` / operate /
    `fai_box_int`): a both-operands-immediate guard (`(a & b) & 1`), then untag
    (`sshr` by one), the native operation, and re-tag (`value << 1 | 1`). For the
    operations whose result can exceed the 63-bit immediate (`+ - *` and the
    shifts) the re-tag is guarded by `sadd_overflow(r, r)` — `r + r` overflows i64
    signed exactly when `r`'s top two bits differ, i.e. exactly when `r` no longer
    fits the immediate, which is the precise `fai_box_int` boundary; its result is
    the `r << 1` we need. `and/or/xor/complement` of immediates always fit (the
    operands' top two bits agree), so they skip the fit check. Comparisons build a
    `Bool` immediate (`false`=1, `true`=3) from the `icmp`; `compare` builds
    `-1/0/1` as `(a > b) - (a < b)` (no overflowing subtraction). `not` is
    `x ^ 2` (no guard — its operand is always an immediate `Bool`).
  - **The fallback is today's call, and it is always correct.** Whenever an
    operand is boxed (a large `Int`) or the result overflowed the immediate,
    control branches to the same runtime symbol the operation used before, which
    unboxes, operates, boxes, and consumes both operands. Because the slow path is
    unchanged and valid for *any* operands, the fast path is a pure optimization.
  - **Reference counting is unaffected.** Operands are consumed exactly as before:
    in the fast path both are immediates, so the runtime drops the operation would
    perform are no-ops and are correctly omitted; a boxed operand always takes the
    fallback, which consumes it. The IR (the `Prim` node) is unchanged — this is
    purely a code-generation lowering — so the reference-count soundness
    interpreter is untouched. Operands are evaluated once, up front, in source
    order; the fast and fallback paths reuse those values.
  - **Equality/ordering are type-directed.** `Bool`/`Char`/`Unit` are never boxed,
    so `=`/`compare` on them inline with no guard and no fallback (a small
    immediate never equals a boxed `Int`, so the mixed case the guard excludes is
    already handled correctly by the runtime). `Int` adds the guard and the
    `fai_equal`/`fai_compare` fallback. Every other operand type (strings, floats,
    records, ADTs, type variables) keeps the structural runtime path **including its
    operand borrowing**, so only the listed primitives change.
  - **Cache invalidation.** The change alters the generated object for identical
    IR/target/compiler-version, so the object cache's codegen-config stamp gains an
    `int-prims-inlined` token; a cache warmed before the change can never serve a
    pre-inlining object.
  - **Acceptance.** IR-inspection tests pin the inline op + guard `brif` + a lone
    fallback `call` for `+`/`<`/`=`, the bare (no-guard, no-call) shape for `Char`
    `=`, and that `/` stays a plain call; a boundary matrix exercises the
    immediate maximum/minimum, overflow-to-box, `wrapping_mul`, logical-shift of a
    negative, and boxed-operand fallbacks; and the JIT-vs-Rust-reference property
    test now spans the bitwise operators over full `i64`.
- **D109 Fuel-guarded generation and custom `Arbitrary` overrides (refines
  D87).** Two gaps in the per-type `Arbitrary` synthesis are closed: recursion
  that the size budget did not guard, and the inability to supply one's own
  generator.
  - **Size is a node-fuel budget, split across recursive fields.** The earlier
    rule decremented the size only for a field of the type's *own* type, which
    left mutually-recursive types and recursion through a collection field (e.g.
    `Rose (List Rose)`) unguarded — and even a directly-recursive constructor with
    more than one recursive child could blow up super-linearly. Now a field is
    "recursive" when its type can **reach** the type being generated (a transitive
    walk of the type graph: tuple/record/`List`/`Option`/`Result` arguments and
    constructor fields, with custom-overridden types as opaque leaves), and a
    constructor or record with `k` recursive fields gives **each** recursive field
    `(size - 1) / k` — so the total number of generated nodes stays within the
    budget regardless of branching or mutual recursion. A recursive `List` field
    splits its slice again across its elements via a private `Test.recList`
    combinator (length within the slice, each element an equal share); the
    `Option`/`Result` wrappers bottom out at the floor (`None` / `Ok`), and `List`
    already does (`[]`).
  - **The base case is rank-driven.** A least-fixpoint `rank` (smallest-value
    depth; a cycle with no base ⇒ ungeneratable) is computed over the reachable
    types. At the budget floor a constructor is eligible only if it is of minimal
    rank, so floor generation strictly shrinks and always terminates — which the
    old "no self-typed field" heuristic got wrong for a type like `Rose` (its only
    constructor is "recursive" yet bottoms out through the empty list) and for
    mutually-recursive types (where a constructor's field forces another type that
    itself grounds). A binder whose type has no finite value is reported
    **`FAI6005`** (a non-groundable type) rather than diverging.
  - **`Result` grounds through its `Ok` side.** Rank/groundability of `Result X Y`
    follow `X`, and the floor grounds to `Ok`. A type whose only base case is
    reachable through the `Err` side (e.g. `type T = MkT (Result T Int)`) is
    reported `FAI6005` rather than generated — a deliberately accepted limitation
    for a rare shape.
  - **User-supplied generators override synthesis.** A top-level value in the
    contract's file whose type is `Arbitrary T` (the closed `{ gen, show, shrink }`
    record, recognized by its `show : T -> String` field) overrides the
    synthesized generator for `T`, checked at the top of `arb_for` so it applies
    wherever `T` is generated (as a binder, a tuple component, or nested in another
    type) and bypasses the groundability analysis (so a user can generate a type
    the synthesizer would reject). Overrides apply to **user records/ADTs only**,
    not the built-in generators or the `Option`/`Result` wrappers. Two matching
    definitions for one type are ambiguous, reported **`FAI6006`**. Parametric
    custom combinators (`Arbitrary 'a -> Arbitrary (T 'a)`) are out of scope (the
    discovered value must be a monomorphic `Arbitrary T`).
- **D110 Finite float generation (amends D86; supersedes the full-domain default
  of D85/D86).** The default `Float` generator emitted any 64-bit pattern via
  `Float.fromBits`, so it produced NaN, ±infinity, and astronomically large
  magnitudes. On float-arithmetic laws those are technically true counterexamples
  but rarely what a law author means (e.g. `x * 0.0` is `0.0` for every finite
  `x` but `NaN` for `x = inf`), and they overflow to infinity under further
  arithmetic. So `Test.float` now generates a **finite, size-bounded** value:
  take a word's top 53 bits as a fraction in `[0, 1)` (divide by `2^53`), scale by
  the size budget, and pick a sign from the low bit — giving a magnitude in
  `[0, size)` that grows with `size` (like `int`'s `[-size, size]`), never NaN/inf,
  and never overflowing. A zero magnitude is forced to `+0.0` (not `-0.0`). The
  shrinker drives a counterexample toward simple values: `0.0`, then the
  whole-number truncation, then half — so a genuine failure reports a clean
  counterexample (e.g. `x < 1.0` shrinks to `x = 1.0`). The full-domain generator
  is retained as **`Test.floatAll`** (the old `Float.fromBits` behavior) for
  bit-level and round-trip tests; it is a building block (reachable, like any
  generator, through a user newtype's custom `Arbitrary`), since built-in scalar
  binders are not overridable. Structural `=` on `Float` is **bitwise**
  (so `-0.0 <> 0.0`), and every ordering context uses the matching IEEE total
  order, including NaN signs and payloads. Concrete comparisons use an inline
  sign-adjusted integer key; generic/aggregate comparisons use the same order.
  Unary negation flips just the sign bit (native `fneg`, or the boxed runtime
  peer), preserving signaling/quiet NaN payloads. Numeric-equivalence laws must
  normalize signed zeros or use a tolerance rather than assume bitwise equality.

- **D110 Debug-gated leak counters (refines D77/D-era runtime).** The runtime's
  live-object and cumulative-allocation counters (`LIVE`/`ALLOCATIONS`, behind
  `live_count`/`allocations`/`reset_allocations`) exist only to detect leaks and
  to make reuse observable in tests, so they are compiled in only under
  `debug_assertions`. A release build performs no per-alloc/free atomics (three
  relaxed atomics per allocation pair were pure hot-path overhead on every
  allocating program); with the counters absent, `live_count`/`allocations`
  report zero and `run_entry`'s end-of-run leak check and the per-contract
  `live_delta` are no-ops.
  - **Why this is safe to gate.** All heap allocation already flows through
    `alloc_obj`/`free_obj` (every constructor, box, closure, and reuse-miss calls
    them), which is why the counter was accurate; routing the increments through
    `note_alloc`/`note_free` (no-ops in release) keeps that invariant while
    centralizing the gate. The accessors stay `pub` and return zero in release so
    callers in other crates compile unchanged.
  - **The toolchain has counters iff it was built with debug assertions.** The
    in-process JIT runtime inherits `debug_assertions` from the cargo profile (on
    for `cargo test`, off for release/bench). The embedded AOT runtime archive is
    built by the driver's build script with a matching `-C debug-assertions`
    (read from `CARGO_CFG_DEBUG_ASSERTIONS`), still optimized — so the native
    end-to-end tests keep their leak check under `cargo test`, while a shipped
    `fai build` and the benchmarks link a counter-free runtime. An optimized build
    can opt the counters back in with `[profile.release] debug-assertions = true`.
  - **Tests are debug-only by nature.** The counter-asserting tests (the runtime
    unit/property/reuse tests, the codegen JIT tests, and the end-to-end reuse
    allocation-count tests) are meaningful only in a debug build, which CI always
    uses; a `--release` test run would see zero and is not supported.

- **D111 Size-class recycling allocator.** `alloc_obj`/`free_obj` no longer go to
  the system allocator per object. A freed cell is kept on a free list and handed
  back to the next allocation of the same size, so the common allocate/free pair
  (cons cells, boxes, small records) becomes a few pointer moves instead of a
  `malloc`/`free`. Sizes above `MAX_POOLED_SIZE` (512 B — rare: large strings,
  wide records) bypass the pool and use the system allocator directly.
  - **Exact 8-byte classes.** Every heap object is 8-aligned and a multiple of 8
    bytes, so the class is `size.div_ceil(8)` and a class's cells have capacity
    equal to the request — no internal fragmentation, and the dominant shapes
    (compact cons 24 B, `Int`/`Float` box 32 B) recycle perfectly among themselves. A
    pool miss takes a fresh block at the class capacity, so all cells of a class
    are interchangeable and a cell's class (hence its deallocation layout) is
    stable across reuse.
  - **Thread-local free lists.** A cell joins the pool of the thread that frees
    it, so each free list is touched only by its owner. Slab ownership permits
    allocation and final release on different threads. The list is intrusive:
    a dead cell's first word (its now-unused reference-count slot) holds the
    next-free pointer, so pooling allocates nothing itself, and `alloc_obj`'s
    header rewrite repurposes a recycled cell (descriptor, size, and that next
    pointer are all overwritten).
  - **Demand-filled slabs.** A pool miss issues up to 64 exact-size cells from
    an aligned 64 KiB mapping, touching only that batch. The slab owns one
    reference per issued cell plus an unfinished cursor reference. Thread exit
    releases its free-list cells and cursors; escaped cells keep the mapping
    alive until their eventual owners release it. This removes per-cell system
    allocation metadata without adding a header to the Fai object. The existing
    generated pool-head pop/push ABI stays valid.
    A fresh slab first issues eight cells; continued demand refills in batches of
    up to 64. Cold size classes therefore touch fewer unused cells without losing
    the amortized refill behavior of hot classes.
    The runtime inlines the cached free-list pop into allocation callers and
    keeps refill out of line, avoiding the refill frame and register saves on
    cache hits.
    Objects of at least 16 KiB use independent OS page mappings so final drop
    returns their pages instead of retaining them in host-allocator arenas. A
    fixed prefix aligns the common array/string payload to 64 bytes. Smaller
    blocks retain the existing allocation policy; Miri and unsupported platforms
    use a matching standard-allocator fallback. Ownership and header sizes stay
    unchanged, including cross-thread final release.
    Pool cleanup batches adjacent free-list cells from the same slab into one
    atomic ownership release. The process-terminal native entry shim performs
    value destruction and leak checks, then lets the OS reclaim its dead pool
    mappings instead of walking the recycling cache at process exit. Reusable
    JIT entries and worker-thread cleanup keep the ownership-based release path.
  - **Orthogonal to reuse analysis and the counters.** The pool sits *below*
    `alloc_obj`/`free_obj`, so it is invisible to the cumulative `ALLOCATIONS`
    counter (which counts logical `alloc_obj` calls): the differential
    allocation-count tests that pin Perceus in-place reuse (D77/D78) produce
    identical numbers. The live counter still balances (every `alloc_obj`
    increments and every `free_obj` decrements, pooled or not), so the leak check
    is unaffected. Generated inlined pool access is unchanged; runtime changes
    remain covered by the compiler build identity in the object cache key.
  - **Fuzzed and property-tested.** A custom allocator is memory-safety-sensitive,
    so one harness (`run_ops`, behind `cfg(any(test, feature = "fuzzing"))`) drives
    a decoded alloc/free sequence over sizes spanning the pooled classes and the
    large fallback, checking no-aliasing, payload integrity, and alignment after
    every step (all independent of the debug counters). It backs three drivers: a
    proptest, deterministic fixed-seed stress tests, and an out-of-workspace
    cargo-fuzz target (its own workspace, nightly-only, run by a non-gating `fuzz`
    workflow — never on the stable merge path).

- **D112 Cross-request daemon concurrency (concurrent reads + cancel-on-edit;
  supersedes D57's serialization).** The daemon no longer serializes database
  access through one mutex. A read command now runs on a **cloned database
  snapshot off-lock**, so distinct requests are served concurrently; the mutex is
  held only briefly — to sync inputs to disk and clone the snapshot — not for the
  command itself.
  - **Cloned handles, not shared borrows.** A salsa database is `Send` but not
    `Sync`, so a `&Session` cannot be shared across threads; an `RwLock<Session>`
    therefore cannot be `Sync` either. Concurrency comes from each request taking
    its own snapshot (`Session::snapshot`: a database clone sharing salsa's storage
    and memoization, plus a copy of the live-file set), exactly as intra-build
    parallelism clones handles (D95). The lock stays a `Mutex` (the brief
    sync/snapshot critical section is exclusive); the win is off-lock execution.
  - **Cancel-and-retry on input change (the policy).** salsa's input setters
    unconditionally set a cancellation flag and then block until every other handle
    is dropped (`cancel_others` waits for the clone count to reach one). So a sync
    that actually changes an input cancels in-flight reads — they unwind at the next
    query boundary and are caught (`catch_cancellation`) and retried on the new
    revision. A no-op sync touches no setter, so concurrent reads of an unchanged
    workspace never cancel each other. This policy is therefore forced by the
    engine, not chosen; it matches what CLI.md already documented. Retries do not
    re-sync (the cancelling edit is already in shared storage), which also keeps a
    side-effecting command (`fmt`/`build` writing to disk) from observing its own
    writes on a retry.
  - **A held snapshot blocks writes, not reads.** Because `cancel_others` waits for
    all clones to drop, a snapshot held across a long, non-salsa operation would
    stall edits. So `run`/`test` build their bundle/plan on a snapshot and **drop it
    before supervising the worker** (which runs up to minutes); only the brief,
    bounded eager-example worker of `fai check` keeps its snapshot (its 10 s cap
    already exists for this reason), and even then concurrent reads are unaffected —
    only an interleaved edit waits, normally for milliseconds.
  - **Registry shareable for O(1) snapshots.** The historical file identities
    (`files`, `ids_by_path`) are wrapped in `Arc`, mutated copy-on-write
    (`Arc::make_mut`), so a snapshot shares them instead of copying every path
    string. Active membership lives in shared salsa storage and follows the same
    cancellation protocol as source text.
  - **Observability + tests.** The daemon tracks peak concurrent reads and reports
    it in `daemon status` (`max_concurrency`), which a test drives over a threshold
    deterministically via a test-only per-read hold (`FAI_DAEMON_TEST_HOLD_MS`).
    Coverage: concurrent snapshot reads agree; an edit cancels an in-flight read;
    reads survive a storm of edits without deadlock; and end-to-end, concurrent
    `check`/`query` equal `--no-daemon`, peak concurrency exceeds one, and reads
    interleaved with edits stay well-formed.
  - **Still future work.** Client-initiated `$/cancelRequest`, client-disconnect
    cancellation, and a debounced/background sync cadence (today every request
    syncs under the brief lock).
- **D113 Unboxed monomorphic `Float` (amends the "uniform representation" of
  D-era backend; companion to D108's inline primitives).** A value whose static
  type is exactly `Float` is represented as an **unboxed `f64`** in a register,
  not a heap cell — the first representation specialization away from the uniform
  64-bit word. The boundary rule is purely type-directed (so it round-trips
  through the wire form, which carries each node's projected type): a `Float`-typed
  node yields an `f64`; it is **boxed** only where it crosses a *uniform slot* — a
  data/record/tuple field, a closure environment, an `apply_n`/first-class
  argument or result, or a generic (type-variable) position — and **unboxed** when
  read back out (a field read is a borrowing load of the box's bits; an
  `apply_n`/generic-call result is read and released). Direct reads of a
  scalar `Float` initializer receive its raw bits.
  - **Calling convention.** A definition's *entry* uses an unboxed-float ABI —
    scalar `Float` parameters and a scalar `Float` result travel as raw `f64`
    bits — derived from its stable type signature (the tracked `definition_abi` query, so
    a caller's object depends on a callee's *signature*, not its body; the
    firewall holds). Saturated direct calls between monomorphic float functions
    thus allocate nothing — a tail-recursive float accumulator loops allocation
    free (gated by an iteration-independent allocation-count test). The
    first-class form keeps the uniform boxed representation (`apply_n`/PAP slots
    are `i64`): the static closure points at a wrapper that unboxes incoming boxed
    float arguments (releasing the boxes), drops borrowed arguments, and boxes a
    raw float result — generalizing the borrow-only owned wrapper. Both the entry
    ABI and each referenced callee's ABI are part of the object-cache key (the
    instantiated call-site type cannot distinguish a monomorphic-`Float` callee
    from a generic one instantiated at `Float`).
  - **Primitives & reference counting.** Float arithmetic, comparison, `sqrt`, the
    `Int`/`Float` conversions, bit reinterpretation, and float `=`/ordering are
    inline machine instructions on `f64` (float `=` compares raw bits, matching
    the boxed runtime's bit equality; ordering uses a no-alloc
    `fai_float_compare_bits`). An unboxed float carries no reference count, so its
    `dup`/`drop` are no-ops; a `Float` *field* inside a cell stays a boxed child.
    The boxed runtime float operations are retained as the **uniform fallback**
    for a boxed float operand — reached when a value's representation is forced
    uniform, e.g. the mutual-recursion combined function, whose shared, padded
    positional slots cannot carry an unboxed `f64`, so it erases `Float` from its
    body. A local is unboxed only when *every* observation of its type is `Float`
    (a contract binder projected by an untyped synthesized access stays boxed).
  - **Scope.** Only a *scalar* `Float` is unboxed; floats nested in
    records/tuples/lists/ADTs stay boxed heap fields. Scalarizing those (record
    SROA / multi-value returns) is future work.
  - **Cross-block representation follows the value, not the static type.** A value
    flowing across a block edge — a branch merge or a tail-loop (`Join`) exit —
    carries an `f64` for an unboxed scalar `Float`, else the uniform word. The edge
    type must be read from the **actual** value being passed, because a desugared
    `match` wraps its arms in `If` nodes typed `Error`, so the node's *static* type
    is unreliable. The branch merge and the loop exit therefore both fix their
    parameter type from the first value that reaches them (later values coerce to
    it). A `Float`-returning tail-recursive fold built from a `match` (e.g.
    summing a `List Float`) relies on this: taking the loop-exit type from the
    static type instead made the `f64` result a uniform word that the float-return
    path then unboxed as a pointer — a wild dereference. (`samples/algorithms/`'s
    `SpectralNorm` and the float folds in the runtime benchmarks cover it; before
    them only `if`-based float loops like `Pi` were exercised.)

- **D114 Opaque types (`public opaque type`; resolves the D73/D74 note that
  `Dict`/`Set` had to expose their node constructors).** A `public opaque type`
  exports a type's **name** but not its **definition** — a union's constructors,
  an alias's underlying type. Opacity is **file-scoped**: transparent within the
  declaring file (constructors, field access, and pattern matching all work
  there), abstract in every other file (the type may be named, held, passed, and
  compared structurally, but not constructed, deconstructed, or seen through). It
  requires `public` (a private type already hides everything); a lone `opaque`
  is reported and recovered as `public opaque`.
  - **Surface & representation.** A single `opaque: bool` on the `Type` item
    (only meaningful with `Public`); the formatter prints `public opaque type`.
    No new `Ty`: a *union* is already a nominal `Ty::Adt`, so opacity only hides
    its constructors; an *opaque alias* is lowered to a nominal `Ty::Adt` (its
    own canonical name) **from another file**, suppressing expansion, while the
    declaring file keeps expanding it transparently. Signature lowering keeps
    the **observer** separate from the lexical declaration file and preserves it
    through transparent aliases, constructor fields, and interface methods.
    External clients therefore see one nominal identity and cannot infer the
    hidden representation from a returned value. Native lowering then expands
    aliases independently for layout, ownership, and ABI analysis: hidden scalar
    and aggregate types use the same unboxed/spread/niche conventions on both
    sides of the call. A representation edit leaves the abstract signature
    stable while invalidating the affected native representation queries.
  - **Enforcement.** The hiding is one rule: `module_interface` keeps an opaque
    type's name in `types` but **omits its constructors** from `ctors`, which
    cascades through `prelude_exports`/auto-import (the constructors leave the
    unqualified set) and the cross-file path resolver (a hidden constructor is the
    new **`FAI2018`**, distinct from the plain-private `FAI2003`). Treating an
    opaque type structurally from another file — field access, record
    construction, or `{ r with … }` — is **`FAI3018`**, detected where a record
    shape fails to unify with an opaque `Ty::Adt` (and at the body-vs-signature
    check, so a construction in a binder's body reports `FAI3018`, not the bare
    `FAI3004`). An opaque type's constructor-field / alias-body types are no
    longer a public surface, so the `FAI2015` privacy-leak check skips them.
  - **Structural operations stay.** `= <> < <= > >=` / `compare` remain available
    on an opaque type cross-file (they are universal structural runtime ops keyed
    on the cell header, not the static type); opacity hides construction and
    projection, not identity — consistent with the language's structural model
    and needed so `Dict`/`Set` (and sets of them) stay comparable.
  - **Contracts.** A property-test generator may **peek past opacity** to build
    values (the synthesized `Arbitrary` is compiler-generated, not user code), so
    a cross-file `forall` over an opaque type still runs. `arb` expands an opaque
    alias to its representation (`expand_alias_ty`) wherever a type enters its
    analysis (binders, constructor fields, generation), honoring a user-supplied
    `Arbitrary` override as a leaf. Opaque *unions* already generated, since `arb`
    reads `type_decls` directly.
  - **Standard library (amends D73/D74).** `Dict`/`Set` move from `Prelude` into
    their own `Dict`/`Set` modules as `public opaque type`s (so their operations,
    same-file, still build and match the nodes), and `Prelude` keeps the names
    auto-imported by **re-exporting** them as transparent aliases
    (`public type Dict 'k 'v = Dict.Dict 'k 'v`), which uses the qualified-type
    syntax of D88. No re-export mechanism or auto-import special-casing was
    needed; the alias re-export was validated against the embedded-std typecheck.

- **D115 Register calling convention for direct calls (amends the D-era uniform
  `fn(env, args)` ABI; companion to D113's unboxed `Float`).** A saturated direct
  call to a known top-level function previously spilled its arguments to a stack
  array and round-tripped them through the uniform entry `fn(env, args) -> i64`.
  Now a **direct-callable** definition uses a register-passing entry
  `fn(env, a0, …, aN) -> ret` — the value arguments flow in registers — and direct
  callers pass them directly, the dominant remaining cost for the call-bound
  algorithms (`fib`, `collatz`).
  - **Who.** Direct-callable = **non-row-polymorphic** (no offset evidence) with at
    least one parameter — exactly the definitions a saturated application reaches as
    a bare `Global` head. Row-polymorphic functions bake their evidence into a
    partial application. Both they and nullary bindings keep the uniform array
    entry, with raw-bits `Float` slots. A read of a known zero-argument binding
    can call its code symbol directly with null environment and argument
    pointers. It still runs on every read, including each use of a returned
    function. A scalar Float result avoids the first-class wrapper's temporary
    box. The `FnAbi::register_abi` flag
    (from the stable signature) records this; it is part of the object fingerprint,
    and a `reg-direct-call` code-generation cache token retires old-convention
    objects. The synthetic mutual-recursion combined loop is direct-called by its
    member wrappers, so it carries the flag too.
  - **Incremental call metadata.** The signature, arity and ABI queries share
    an interned key that includes the declaring file, name and observing scope.
    Native calls use the declaration's own scope. Retaining the preceding
    revision's keys lets a changed caller first read a new initializer without
    displacing signatures still needed to validate other objects. Older unused
    keys can be collected. Initializers have no arguments to borrow, so object
    emission and cache lookup skip borrow analysis for those references.
  - **`Float` in registers.** A scalar `Float` argument/result of a register entry
    is an **`f64` register** (not raw bits in an `i64` slot), matching the native FP
    ABI; the first-class wrapper unboxes a boxed float argument to `f64` and boxes an
    `f64` result. The raw-bits representation remains for the uniform (row-poly /
    nullary) entries.
  - **First-class form unchanged.** `fai_apply_n` calls a closure through the fixed
    uniform `fn(env, args)` pointer, so a register entry's static closure points at a
    **bridging wrapper** that loads the boxed argument array into registers (unboxing
    a float, releasing borrowed arguments) — generalizing the borrow-only / float-only
    owned wrapper. Scheduled callers with a single dynamic argument can
    pass the word directly to `fai_apply_one`. The runtime supplies its
    address to a saturated closure and keeps the environment alive through
    return. A wider closure stores a one-word prefix. Previously supplied
    prefixes and nullary targets use the ordinary application machinery.
  - **Two widenings of the direct path.** (1) A `let g = f` binding a non-row-poly
    top-level function is **copy-propagated** in lowering (every `g` becomes
    `Global f`, the binding dropped), so `g x` is a direct call and `g`-as-a-value is
    `f`'s closure — transitive, and capture-eliminating; a nullary value (non-arrow
    type) or row-polymorphic function (an `App`, not a bare `Global`) is excluded.
    (2) An **over-application** direct-calls the saturated prefix and `apply_n`s the
    surplus, which widens the borrow saturation test from `==` to `>=` in lockstep
    across the borrow inference, the reference-count pass, and code generation (the
    leading parameters follow the callee's borrow signature, the surplus are owned),
    so a borrowed prefix argument is lent and dropped by the caller, not leaked.
  - **Deferred.** Proper tail calls (`return_call`) are future work: Cranelift's
    `return_call` requires the not-ABI-stable `tail` convention on every
    participating entry, and a tail call past a pending drop (a borrowing tail call
    on an owned value) would be a use-after-free, so it needs its own design and
    test scrutiny — and the hot tail recursion is already compiled to loops.

- **D116 `Dict`/`Set` are weight-balanced search trees with a fuller API.** The
  ordered map and set were plain (unbalanced) binary search trees, so inserting
  keys in sorted order — what most map/set code does — built a linear chain and
  made every operation O(n) (the benchmark `Dict`/`Set` workloads ran O(n²)). They
  are now **weight-balanced** (bounded-balance) trees: each node caches its
  subtree `size`, balance is restored by rotations under the verified parameters
  `delta = 3`, `ratio = 2` (correct under deletion), so all operations are O(log n)
  regardless of insertion order and `size` is O(1). The change is internal — the
  types stay `opaque`, so the public surface (and every caller) is unaffected — and
  it removes a latent stack overflow (a sorted build no longer recurses O(n) deep).
  The API grew to a full ordered-collection surface: `singleton`/`isEmpty`/
  `remove`/`update`/`keys`/`values`/`map`/`filter`/`foldl`/`foldr`/`union`/
  `intersection`/`difference` for `Dict` (plus `isSubset` for `Set`), the bulk
  set operations built on `join`/`split`.
  Merging two surviving sides without a separator (`join2`) extracts the right
  minimum and uses the general-size `join`, since bulk filtering/intersection/
  difference can shrink either subtree arbitrarily. A single-change rebalance
  is insufficient there. Structural tests validate ordering, exact cached sizes,
  and delta balance after mixed operations, in addition to the content oracle.
  - **Reuse status (what is and isn't in-place).** `Dict.map` preserves the tree
    shape — its recursion is *embedded in the constructor* (`DictNode s (map f l) k
    (f k v) (map f r)`), so the reuse pass (D77) resets the matched cell **before**
    the recursive call and a uniquely-owned `map` recycles every node in place
    (pinned by a differential allocation-count test). `insert`/`remove` originally
    did **not**: they bind the recursion first (`let l2 = insert … l` then `if rotate
    … else build`), so the reset landed **after** the recursive call, the
    recursed-into child was still shared, and a unique build path-copied at
    **O(n log n) allocations**. That reset-placement limitation is now resolved (see
    D120), so a uniquely-owned `insert`/`remove` build is O(n); the time win
    (O(n²)→O(n log n)) was always independent of it.
  - **Two constraints the rewrite had to respect.** (1) The contract generator
    only honors a *monomorphic* `Arbitrary T` override, not a parametric combinator,
    so a synthesized `Dict`/`Set` value carries a meaningless cached `size` (a law
    reading it would fail). The `forall` laws therefore build trees through the
    public API from generated key *lists* and observe via `toList`/`get`/`member`/
    `size`. (2) A balanced tree's structural equality is shape-sensitive (two maps
    with the same entries built differently are unequal), so laws compare via
    `toList`, never `=` on a map/set.

- **D117 Inline integer division and remainder (extends D108).** `/` and `%` on
  `Int` were the last arithmetic primitives compiled as out-of-line runtime calls
  (`fai_int_div`/`fai_int_rem`); D108 left them out because they fault on a zero
  divisor. They now compile inline, which removes the per-operation call from
  integer code — the bottleneck for `collatz` (`if n % 2 = 0 then n / 2 else
  3 * n + 1`) once register direct calls (D115) erased the call overhead. The
  runtime fallbacks are retained unchanged for the cases the fast paths exclude, so
  the fault behavior and `wrapping_div`/`wrapping_rem` overflow semantics are
  preserved exactly.
  - **Shape chosen from the divisor.** A literal divisor is always non-negative —
    a negation lowers to `0 - n`, never a negative literal — so a literal `d` is
    `0` or a positive constant, and three constant shapes plus a general path
    cover everything:
    - **`d == 0`** keeps the plain runtime call, so a literal `10 / 0` still aborts
      with the located message (a native `sdiv`/`srem` by zero is a raw hardware
      trap with no message).
    - **`d` a positive power of two `2^k`** (immediate) **strength-reduces to a
      shift**: `q = (x + bias) >> k` with `bias = (x >> 63) >>u (64 - k)` (the
      signed-truncation correction — an arithmetic shift alone floors), and the
      remainder is `x - (q << k)`. No zero or overflow guard is needed (the divisor
      is a known nonzero power of two and the result always fits the immediate).
    - **any other in-range positive constant** divides with the native
      `sdiv`/`srem` and **no zero guard and no fit check** — the divisor is
      statically nonzero and never `-1`, and with `|d| >= 1` the result always fits
      (the backend further strength-reduces a constant divide to a multiply).
    - **a variable divisor** (or a constant too large to be immediate) takes the
      **general path**: a both-operands-immediate guard, then a zero-divisor branch
      to the runtime fault, the native op, and — for division only — the immediate
      fit check.
  - **The fit check is division-only and lives only in the general path.** With two
    immediate operands the hardware `INT_MIN / -1` overflow trap is unreachable
    (an immediate untags to `[-2^62, 2^62-1]`, never `i64::MIN`), so only a zero
    divisor must be guarded before the native op. The one quotient that overflows
    the *immediate* is `(-2^62) / -1 = 2^62`; the existing `sadd_overflow(r, r)`
    fit check (shared with `inline_arith`) routes that lone case to the fallback,
    which boxes it. A remainder is always strictly smaller in magnitude than the
    divisor, so it never needs a fit check.
  - **Reference counting and the IR are unchanged.** As with D108 this is purely a
    code-generation lowering — the Core `Prim` node is untouched, so the
    reference-count soundness interpreter and the reorder-safety analysis (which
    already treats a non-literal/zero divisor as fault-capable) are unaffected. In
    every fast path the dividend is an immediate, so its drop is a no-op and is
    correctly omitted; a boxed dividend takes the fallback, which consumes the
    operands. The constant paths gate on the divisor fitting the immediate so an
    unused-in-the-fast-path divisor is never a heap box that could leak.
  - **Cache invalidation.** The generated object changes for identical
    IR/target/compiler-version, so the codegen-config stamp gains a
    `divrem-inlined` token; a cache warmed before the change cannot serve a
    pre-inlining object.
  - **Acceptance.** IR-inspection tests pin each shape — the general `sdiv`+fit
    check, the `srem` with no fit check, the power-of-two strength reduction (no
    native op, the sign-bias `ushr`), the guard-elided constant divide, and the
    bare `x / 0` call; behavior tests cover truncation and remainder sign for both
    operand signs across the paths, the overflow-to-box, and boxed-operand
    fallbacks; two JIT-vs-Rust property tests (variable and constant divisors)
    check agreement with `wrapping_div`/`wrapping_rem` over arbitrary operands; and
    end-to-end tests confirm a variable zero divisor and a remainder by zero still
    abort with the located fault.

- **D118 Type-level effect rows over the capability model (realizes #35;
  amends D4 and the no-subtyping stance of D75/D9 for the effect dimension).**
  Every arrow carries an **effect row** — the host-capability interfaces that
  applying it *uses* — so a function's reach is visible in its type. A bare arrow
  is pure; `a -> b / { Console | 'e }` uses the console plus a forwarded tail.
  - **Representation.** `Ty::Arrow` gains an `EffectRow` (sorted `InterfaceRef`
    atoms + a `Closed`/`Open` tail, mirroring `RecordRow`); `Scheme` quantifies
    effect-row variables; the solver carries a **third parallel union-find** for
    effect rows alongside the type and record-row ones. Effects are **erased**
    after the front end (Core/codegen/the daemon wire form are unchanged), so
    only inference and rendering touch them.
  - **Used, not held (D8-style precision).** An effect is incurred where a
    capability *method is applied* (directly, or transitively through a function
    or a captured closure), not where a capability value is held. So a pure
    projector (`getConsole rt = rt.console`) and a closure *builder* are pure; the
    effect rides the closure's own arrow, closing the laundering hole that the
    value-flow capability model alone leaves. An interface method's declared
    arrow effect is its incurred effect; the host capabilities self-label
    (`Console.writeLine : String -> Unit / { Console }`).
    Local function shorthand (`let log message = …`) uses the same isolated
    latent-effect inference as `fun message -> …`: creation is pure, and the
    body's effect rides the saturating arrow. A parameterless local value binding
    still evaluates eagerly and contributes its effects to the enclosing body.
    Both spellings lower to a closure with its full function type. The local
    shorthand's binder carries that type; the right-hand side gives the lifted
    body's result type. A closure environment records captured local IDs, so
    the creator needs the correct binding type even for a capture-only use.
  - **Forcing top-level values.** A private nullary definition keeps its
    initializer's execution effect separately from the value type. Every read
    incurs that effect (values are not memoized), including through nested data,
    aliases, and captured closures. Recursive groups containing values solve a
    monotone forcing-effect fixpoint before publishing diagnostics; ordinary
    function groups keep the single inference pass. Exported value initializers
    must be pure (`FAI5001` otherwise), preserving signature-only cross-file
    inference; effectful exported work is an explicit Unit-taking function.
    Private runtime builders retain initializer effects, including transitive
    scheduler requirements, so the scheduler starts before their work executes.
  - **Inferred, coupled, required on public.** A body's latent effect is the
    union of what it applies; it lands on the function's saturating arrow (so
    higher-order functions are effect-polymorphic — `List.map : ('a -> 'b / 'e)
    -> List 'a -> List 'b / 'e`). Required on every signatured binding: the
    declared effect must equal the inferred one, reported as **`FAI5001`** (a
    capability used but undeclared, or declared but unused). The whole standard
    library, samples, and test corpus carry accurate effects; the std combinators
    forward `'e`, so mapping/folding a capability-using closure reflects it.
  - **Deep subsumption at typed boundaries (sound, not complete).** At a
    function *application* each argument is related to its parameter by a directional
    `subsume_types` (`sub ⊆ sup`) rather than unified. It walks both types in
    lockstep — **unifying** the non-effect structure — and relates effect rows by
    `⊆` with **variance**: covariant under arrow results, tuple elements, record
    fields, list elements (`List` is immutable), and an interface's effect argument;
    **contravariant** under arrow parameters (the relation flips). A general
    type-constructor (ADT) argument and a leaf are invariant (unified), their
    variance not being tracked. So a less-effectful function is accepted where a
    more-effectful one is expected at *any* depth (a maker returning a pure function
    where one returning a `{ Console }` function is expected), and several arguments
    flowing into one shared effect variable *union* their effects — point-free
    composition (`consoleFn >> clockFn : … / { Console, Clock }`), including the
    tuple/list cases. User-defined operator application takes the **same path** as
    function application. A residual open tail left by subsuming a concrete effect
    into a variable that appears only *covariantly* in a definition's type is
    **closed to pure** at finalization (variables in a parameter position stay
    polymorphic), so `let f = inc >> inc` is pure while `let g = List.map` stays
    effect-polymorphic. Outside arguments and signature checking, effect unification
    stays strict: differently-effecting `if`/`match` branches do not silently unify
    (no laundering — joining them is separate, deferred work), and passing an
    effectful function where a pure one is required is still a type mismatch.
    Signature checking uses deep directional subsumption and checks that each
    quantified effect tail remains arbitrary and distinct (**`FAI3004`** for
    hidden latent effects or an erased/specialized effect variable). Only the
    specific outer effect row already reported as `FAI5001` is skipped during
    structural checking; nested arrows are still checked. Result residuals are
    defaulted after connection to the signature, preserving explicitly quantified
    result effects. Concrete call-argument residuals close after all supplied
    arguments contribute, before union with the enclosing body's effects; an
    origin marker keeps caller-owned variables and future-argument effects open.
    Interface instance methods are checked by
    subsumption against the declared method effect (see *Effect-parameterized
    interfaces* below), not leniently.
    The HTTP receive-step helpers explicitly forward their transport effect,
    and recursive stream helpers can declare their effect-polymorphic signatures
    to guide the conservative single-tail union solver.
  - **Surface & tooling.** Syntax mirrors the record row — `/ { A, B | 'e }`,
    lone-`'e` sugar, bare = pure — bound to the innermost arrow; `fai fmt` sorts
    the atoms and drops `/ {}`. Interface effect arguments and `fai query caps`
    re-derivation are wired through the same machinery.
  - **Effect-parameterized interfaces.** An interface parameter used after `/` in a
    method is an *effect* parameter (`interface Logger 'e = log : String -> Unit /
    'e`); its kind is inferred from use across the methods (type position → a type
    parameter, an effect-row tail → an effect parameter, *both* → the ill-kinded
    **FAI3019**, unused → a type parameter as before). The effect argument is
    written with effect-row braces in argument position — `Logger { Console }`,
    `Logger 'e`, `Logger {}` — told apart from a record by its upper-case leading
    atom, and carried as an erased **`EffectArg`** child of the interface
    application (the spine keeps type and effect arguments in declaration order; a
    type supplied for an effect parameter, or vice versa, is **FAI3020**). An
    instance shares its parameters across methods by kind, and each method body's
    effect is checked against the declared method effect by **subsumption**
    (`body ⊆ declared`): performing fewer is fine (the declared effect is an upper
    bound), performing more than a *concrete* declared effect is **FAI5001** (this
    closes the dictionary-laundering hole the old lenient check left open), and an
    effect *parameter* grows to admit the body's effect — so a console-backed
    instance is `Logger { Console }`, **forwarding** the effect rather than masking
    it. At dispatch the value's effect argument is unified into the method's effect
    parameter, so calling the method incurs it. Effects are erased before codegen,
    so a parameterized interface compiles to the same dictionary as any other.
    An entry without explicit parameters evaluates its initializer at dictionary
    construction. The method check relates the full stored type by deep
    subsumption, so function aliases, partial applications and returned callbacks
    preserve the same effects as explicit lambdas. In particular a scoped HTTP
    body reader can use `Concurrency` to enter its read gate as well as the
    underlying `Net` and `Tls` operations. The public response effect is unchanged.
  - **Future work.** Subsumption is applied at *argument* positions only; *joining*
    differently-effecting `if`/`match` branches to their union (a least-upper-bound
    at merge points) is a separate, deferred feature (#107), as is subsumption
    through a general ADT's argument (which would need variance inference, #108).
    Deep subsumption through arrows (with variance), tuples, records, lists, and
     interface effect arguments, and effect-parameterized interfaces, are done — see
     above.
  - **Extended to user data types (see D144).** An effect parameter may now also
    ride a user `type`/alias parameter, not just an interface's, so a plain data
    type can carry an effectful suspension in its type (the basis for the lazy
    `Stream`).

- **D119 Array-backed sequence type (`Array 'a`; closes the linked-`List`
  representation gap).** A contiguous, growable sequence alongside the linked
  `List`, so indexed/contiguous/sorted code has cache-friendly O(1) storage and the
  sequence benchmarks compare a *matched* representation against Rust's `Vec`
  rather than a linked-vs-array fundamental.
  - **Lineage.** Semantics follow Haskell's `Data.Vector` (0-based `Int` index,
    length not `Ix`/bounds, contiguous), with the name `Array` per the ML/F#/OCaml
    family (and to avoid colliding with the `Vec2`/`Vec3` math records in
    `samples/`). The distinguishing choice: where Haskell needs `ST`/`freeze`/`thaw`
    for in-place mutation and Elm uses an RRB tree (no uniqueness to exploit), Fai's
    Perceus reference counting gives **in-place update when unique** inside a pure
    interface — contiguous *and* mutable-when-unique.
  - **Representation.** A built-in `Con` (recognized globally by `con_or_unit` like
    `List`, no import; `Array` is a reserved module name). The runtime object is a
    header + `length` + inline element slots; **capacity is derived from the
    allocation size** (not stored), so a unique array grows into its spare capacity.
    **Always boxed** (even empty allocates a header — simpler/faster dup/drop than a
    `Nil`-style immediate; `is_always_boxed_ty` includes it). Only slots
    `0..length` are live; the child scan, equality, and ordering touch only those.
    Capacity is invisible to semantics (equal elements ⇒ equal regardless of
    capacity). Equality is length + elementwise; ordering is **lexicographic,
    shorter-prefix-first** (matching `List`/`String`), so arrays sort and serve as
     `Dict`/`Set` keys. A boxed element is one uniform slot word; **`Array Float`
    stores its elements as raw, inline `f64`s** (D133, the array peer of D113/#86 —
    an unboxed `Array Int` is unnecessary, a small `Int` being an inline immediate).
  - **Five intrinsics, the rest pure Fai.** `Prim.array{WithCapacity,Length,Get,
    Set,Push}` (the first *polymorphic* builtins, quantified over the element type
    and instantiated per use); `length`/`get` borrow the array, `set`/`push`
    mutate in place when unique and copy when shared (the `fai_record_update`
    model), growing by doubling. Everything else — `empty`/`init`/`map`/`filter`/
    `foldl`/`foldr`/`reverse`/`append`/`zip`/`sort`/… — is `std/collections/Array.fai` in Fai,
    collection-last like `List`. Unknown-size combinators (`filter`/`partition`/…)
    are single-pass `push`-builders (one predicate call per element, effect-correct).
    `withCapacity` consumes its capacity integer, including a boxed value, and
    clamps negative capacities to zero. Capacity and growth are checked against
    the platform's complete-allocation layout limit before multiplication or
    pool access; an impossible size aborts with a runtime error. Growth saturates
    at that limit instead of overflowing its doubling step. String/byte buffers
    likewise check their header, payload, and alignment arithmetic.
  - **Access is total via `Option`, with partial fast paths.** `get : Int -> Array
    'a -> Option 'a` and `set : Int -> 'a -> Array 'a -> Option (Array 'a)` are
    total; `unsafeGet`/`unsafeSet` return the bare value/array and **abort on
    out-of-bounds** (the division-by-zero model, surfaced by contracts as
    `FAI6003`) for in-bounds-by-construction hot loops. The intrinsics themselves
    bounds-check-and-abort for memory safety, so a std bug can never read past the
    buffer.
  - **Sort is an in-place three-way introsort, unstable.** Structural `sort`
    first recognizes ascending, descending, and equal runs in linear work and
    returns or reverses the input using copy-on-share semantics. It uses insertion
    sort for partitions of at most sixteen elements; general partitions keep the
    three-way split and depth-limited heap fallback. The scan stops at the first
    violation, keeping random-input overhead short. `sortBy` recurses
    into the smaller side and tail-calls the larger (logarithmic depth). A
    median-of-three partition groups equal values and skips their entire band;
    after twice the binary logarithm of the input length, an in-place heapsort
    bounds worst-case work by O(n log n). Self-swaps are omitted, and both paths
    preserve zero buffer copies for unique arrays. It diverges
    from `List.sortBy`'s stability, but only observably for `sortBy` with a
    *custom partial-key* comparator — `sort = sortBy compare` is unaffected (equal
    values are structurally identical). `List.sortBy` remains a stable bottom-up
    merge sort. Lists of at most 32 elements use linked runs; larger inputs use
    two private contiguous merge buffers, including both conversions in the call.
    A buffered merge carries both current run heads and reloads only the head of
    the advancing run. The source remains live throughout, preserving element
    lifetimes and the original comparator schedule, including equal elements.
    The second buffer is initialized with one bulk copy through the existing
    array ownership gate, exposed only to the standard library as `Prim.arrayUnique`.
    Retaining the source forces a separate destination without per-element Fai
    get/push calls; comparator order and stable left-on-equality merging are unchanged.
    The run pairing and left-on-equality rule preserve the exact comparator
    schedule, including for an effectful comparator. Shared input lists remain
    unchanged.
  - **Literals `[| a, b, c |]`** (empty `[||]`), expression-only (no array
    patterns). The lexer takes `[|`/`|]` by maximal munch (no conflict with
    `|>`/`||`/`|`); lowering emits a pre-sized `withCapacity` + in-place `push`
    chain (one buffer, no transient `List`).
  - **`map` builds a fresh buffer** (one allocation), not yet recycling a unique
    input the way `List.map` recycles a unique spine — generic in-place-when-unique
    `map` (which a type-changing `'a -> 'b` cannot express in well-typed Fai without
    a reuse pass or a type-reinterpreting intrinsic) is future work, pinned by a
    test.
  - **Benchmarks use a matched representation, in both directions.** A sample and
    its Rust oracle use the same data structure, so the ratio reflects the
    runtime/codegen rather than a linked-vs-array fundamental; the test is whether
    switching would make the *Fai* side faster. Where contiguous access wins for
    Fai too, the sample uses `Array` against Rust's `Vec`: `MapSum`/`MapSumShared`,
    `MergeSort` (std sort), the hand-written in-place `QuickSort`,
    `MatrixMultiply`/`Levenshtein` (array-of-array / array-row DP), `SpectralNorm`
    (`Array Float`), `NBody`/`Particles` (record simulations), and `WordCount`
    (split/join through `Array String` via the `String.splitArray`/`joinArray`
    intrinsics). Where a persistent `List` is the better Fai structure —
    prepend-and-share backtracking, or a parser consuming a token stream head/tail,
    where an `Array` would copy on every step — the *Rust oracle* is matched to an
    `Rc` persistent cons-list (`PList` in `algorithms.rs`), not
    `std::collections::LinkedList` (cache-hostile, would unfairly slow Rust):
    `NQueens`, `Fannkuch`, `ExprEval`. `ListSort` keeps a `Vec` oracle on purpose
    (the shared baseline that, against `MergeSort`'s `Array`, isolates the in-Fai
    linked-vs-array sort cost); `JsonSerialize` and `GraphBFS` keep a `List` whose
    container is immaterial (the cost is the string / `Dict` / `Set`). A bare
    `List`-vs-`Vec` mismatch is still avoided.

- **D119 Unboxed monomorphic `Int` (untagged `i64`; the `Int` peer of D113).** A
  value whose static type is exactly `Int` is carried as a **raw, untagged
  `i64`** in registers and locals — not the 63-bit low-bit-tagged immediate — so
  the hot integer primitives compile to **bare** native ops (`iadd`/`isub`/`imul`/
  shifts/bitwise/`icmp`) with no immediate guard, no 63-bit fit check, and no
  boxing, and a value beyond the immediate range flows untagged rather than
  heap-boxing every step. This removes both costs the tagged representation paid in
  integer-heavy loops: the per-op guard tax (`fib`/`collatz`/`ackermann`) and the
  64-bit per-step boxing (`prng_xorshift`). A raw `Int` is tagged (or boxed on
  >63-bit overflow) only where it crosses a *uniform slot* — a data/record/tuple
  field, a closure environment, an `apply_n`/first-class argument or result, or a
  generic (type-variable) position — and untagged/unboxed when read back out, the
    same boundary rule as D113.
    On x86-64 System V and AArch64, a tuple result with an Int first field and
    uniformly represented state second field may instead return two native words.
    The first is a raw integer; the second transfers one owned reference. Tuple
    parameters and first-class boundaries stay boxed, with wrappers reassembling
    the fields. Scalar numeric and unknown type-variable second fields stay boxed.
    Split-result locals retain individual types, unused state is released, and
    tuple-component bounds facts survive both split returns and split calls.
  - **Representation is a side-set, not the Cranelift type.** D113 distinguishes a
    boxed `Float` (an `i64` pointer) from an unboxed one by the Cranelift value
    type (`F64` vs `I64`). A raw `Int` and a tagged immediate are **both `I64`**, so
    raw-ness cannot live in the type: codegen tracks it explicitly (a set of the
    Cranelift values known to be raw, the analogue of the free `is_f64` test) and,
    per local, a `every observation is Int` classification (the analogue of the
    unboxed-float local rule). Representation **follows the value, not the node's
    static type** at branch/loop merges (a desugared `match` types its arms
    `Error`), and `define_var` is the single coercion point reconciling a value
    with its target local's representation.
    Branch and loop merges also reconcile the raw-integer marker, not just the
    machine type: a tagged result entering a raw merge is untagged/unboxed, and a
    raw integer entering a uniform merge is tagged/boxed. Runtime-returned
    integers may remain uniform until a consumer requires a raw value, avoiding
    an unnecessary unbox/rebox when they flow straight into another uniform slot.
    A bounded straight-line region can share one explicit boxed peer across
    repeated uniform uses of the same Int while keeping arithmetic raw. Duplicate
    pure Int expressions are coalesced first, and ordinary ownership insertion
    balances the peer's references. Branch-only uses, closures and row-offset
    references remain conservative; the explicit marker survives worker transport.
    Representation-preserving alias coalescing also covers generic values and
    array/string/byte buffers after borrow signatures are fixed. Distinct generic
    variable identities share the uniform representation, while concrete scalar,
    niche and conflicting type observations keep their conversion bindings.
    Structural hash results remain raw across native fast/fallback merges. Runtime
    hashing guarantees a nonnegative 62-bit immediate, so its result is untagged
    directly rather than checked for a possible heap box. Uniform result positions
    retain the ordinary tag conversion, and operand ownership is unchanged.
    After ownership insertion, an Int projection with a straight-line set of
    uniform consumers can retain its word. The boxed marker acquires its reference
    before the parent release and preserves niche-payload and row-offset reads.
    Numeric consumers keep the ordinary raw-scalar projection path.
    Integer operands with proven tagged-range bounds can cross a uniform slot
    without an overflow branch. The range proof uses existing constraints and
    the array allocation ceiling; unknown and wrapping values retain ordinary
    boxing. Shadow execution validates each omitted range check.
    A pair of self-loop back-edges can select bounded, total raw-Int arguments
    without branching. The condition still runs once and all state is rebound
    simultaneously. Other carried values must be the same evaluated local in
    both arms; conditional ownership operations, effects and traps prevent the
    rewrite. The ordinary loop evidence and release points are preserved.
    Consecutive distinct uniform-field projections ending at their owner's drop
    or reset may transfer the fields when the cell is uniquely owned. The field
    slots are cleared before the ordinary owner release, preserving each child
    reference. In concurrent execution, complete in-order extraction of a compact
    cell of up to eight uniform fields combines with the adjacent drop
    or reset. After loading all fields, one runtime operation transfers their
    ownership and frees the sole local parent or retains its empty reuse token.
    Shared and multiply owned parents acquire children before release; fields
    of permanent data need no count changes. Each loaded word becomes owned
    before a raw Int local can consume its full-width box. A group consisting
    only of raw Int reads and immediate values uses borrowing reads and one
    parent release, avoiding separate drops for the boxes. No thread-local
    pointer crosses a suspension. Borrowed owners, raw Float slots, niche
    conversions and uncertain layouts retain ordinary projections. Alternative branches may
    transfer the same field only when every read belongs to a valid death-point
    group. A repeated or earlier read outside such a group keeps that field's
    ordinary projection at all sites. Release points are unchanged.
    Uniform descendants of borrowed parameters may remain loans until a consuming
    use acquires a reference. The caller retains the original owner throughout the
    call; scalar/niche conversions and uncertain physical layouts stay owned.
    Known borrowing call arguments preserve field loans only if no argument
    consumes their owner. Wrapper-free Option construction does not require a
    reusable cell. The ownership verifier tracks extra references acquired from
    a loan separately from the lifetime supplied by its original owner.
  - **Calling convention — register ABI only.** `Int` parameters and results are
    untagged only on the **register (direct-call) ABI**, where a direct caller
    receives them raw and skips the round-trip. Uniform (row-polymorphic / nullary)
    entries are reached only through `apply_n`, which boxes everything, so they keep
    ints **tagged** — a tagged immediate is already a valid uniform word (unlike a
    `Float`, which must unbox on both ABIs), so unboxing them would be a pure
    wrapper round-trip with no direct-call beneficiary. The first-class form keeps
    the uniform representation, bridged by the same wrapper as D113 (which now also
    untags incoming int arguments and re-tags/boxes a raw int result). Because the
    Cranelift parameter type is `i64` either way, raw-ness is **conventional**, so
    it is part of the object-cache key (the fingerprint records the int ABI, just as
    a monomorphic-`Float` callee is distinguished from a generic one instantiated at
    `Float`). Offset-evidence parameters stay tagged immediates.
  - **Reference counting & safety.** A raw `Int` carries no reference count, so a
    raw-int local's `Dup`/`Drop` are **no-ops** — gated on the raw classification,
    **not** the `Int` type, because a tagged int local genuinely may be a heap box.
    This is safety-critical: a raw int with an even value (low bit clear) would pass
    a tag-check as "boxed" and dereference the integer as a cell. `fai-rc` stays
    representation-agnostic (it inserts the dup/drop; codegen discards them),
    mirroring `Float`.
  - **Wrapping/fault semantics preserved.** Native `iadd`/`imul`/shifts wrap like
    the runtime's `wrapping_*` (Cranelift masks a dynamic shift modulo 64). Raw
    division/remainder, whose operands are now full 64-bit, add a `b == -1` branch
    yielding `0 - a` / `0` to match `wrapping_div`/`wrapping_rem` and dodge
    Cranelift `sdiv`/`srem`'s `i64::MIN / -1` hardware trap (the tagged path never
    saw `i64::MIN`), and a zero divisor still routes to the located runtime fault.
  - **Mutual recursion stays tagged.** The combined loop of a mutual-recursion
    group shares padded uniform slots, so it **erases `Int`** (as it already erased
    `Float`) to keep ints tagged; its integer arithmetic takes the tagged guarded
    path with the runtime fallback retained — the surviving use of that path.
    Each branch moves its used parameters from the shared slots into fresh
    locals. Only these locals carry the member's type and shape evidence.
    Reference counts on the incoming slots always handle uniform words,
    including immediate padding supplied to a narrower member.
    A member's wrapper honors its inferred borrowing signature and acquires
    an owner for each borrowed value it forwards to the combined loop. Its
    native scalar parameters carry no counts, even with erased local types.
  - **Boundary-box release at borrowed scalar arguments (a fix spanning D113).** A
    scalar (raw `Int` or unboxed `Float`) boxed at a direct-call boundary for a
    **borrowed** parameter is a caller-owned temporary the callee inspects but does
    not consume; it is not a named local whose drop would free it (and a raw scalar
    local's drop is a no-op), so the caller now releases it after the call, using
    the callee's borrow signature. This also fixes a latent `Float` leak from D113.
  - **Scope.** Only a *scalar* `Int` is unboxed; an `Int` nested in a
    record/tuple/list/ADT stays a tagged/boxed field (the `Int` peer of the
    scalarization deferred for `Float`).

- **D120 Reset before a `let`-bound recursion, so "recurse-then-rebalance" rebuilds
  in place (resolves the D116 reuse gap).** The reuse pass (D77) recycled a matched
  cell only when a construction sat on a single straight-line path after the cell's
  death, so it reset the cell **before** the recursion only for a constructor that
  *embeds* the recursion (`Dict.map`). A balanced-tree `insert`/`remove` instead
  binds the recursion in a `let` and reconstructs in a *following branch* (`let l2 =
  insert … l` then `if … then balance l2 … else DictNode … l2 …`), so the reset was
  pushed past the recursion into the branches; the recursed-into child stayed
  shared, the recursion path-copied, and a unique build cost O(n log n)
  allocations.
  - **Fix.** The reuse pass now recognizes a construction reachable through the
    body's straight-line bindings **and** `if` branches (`reaches_construction`,
    generalizing the former straight-line predicate), resets the dead cell at its
    death point — *before* the `let`-bound recursion — and threads the reuse token
    to the construction on each path (`thread_or_free`). The matched children were
    duplicated when projected (`fai_data_field`), so resetting the cell early only
    releases the cell's own references: the recursion's copy of the child becomes
    uniquely owned and is rebuilt in place, cascading down the search path. A
    uniquely-owned `Dict`/`Set` build is now O(n) (a build-linearity allocation test
    guards it; the per-element cost is flat where it previously rose ~log n).
  - **Freeing an unconsumed token.** Resetting before a *branch* means a branch that
    builds nothing into the token (a rebalance that tail-calls `balance`) must still
    consume it exactly once. A new Core node `FreeReuse { token, body }` (lowered to
    the runtime `fai_free_reuse`, a guarded `free_obj` that no-ops the null token)
    reclaims such a token; `thread_or_free` emits it on every non-constructing leaf.
    The soundness interpreter treats it as consuming the token, so an `if` whose one
    arm reuses and whose other frees leaves a consistent reference state. It is
    **transparent to the tail-call transform** (handled like `Reset`/`Dup`/`Drop`),
    so a token-free wrapping a tail self-call does not defeat flattening.
  - **`Set.insert`'s equal branch rebuilds the node.** Returning the matched value
    unchanged (`else s`) forces it to be shared (duplicated) on every insert, so its
    reset yields a null token and the path cannot be recycled. `Set.insert` now
    rebuilds an identical node (`SetNode n l y r`, mirroring `Dict.insert`'s equal
    branch), keeping the matched node uniquely owned. The equal branch is off the
    hot build path (distinct keys never take it), so this only changes a
    duplicate-key insert on a shared set (one extra copy, already the shared case).
  - **Blast radius.** Generalizing the predicate/threader (rather than adding a
    narrow special case) also moves the reset earlier for any function with a
    top-level `if` reaching a construction (e.g. list `filter`'s
    `if p then x :: rest else rest`); the emitted IR changes but the allocation
    counts do not (the existing reuse differentials are unchanged).
- **D121 Intrinsic inliner: a saturated call to a primitive re-export wrapper
  becomes the primitive (removes the per-`Prim.*` indirection of D74).** Each
  standard-library re-export is a one-line eta-expansion of an intrinsic
  (`let toString n = Prim.intToString n`, `let push x xs = Prim.arrayPush xs x`),
  so a use site was two calls deep (caller → wrapper → runtime primitive). A new
  `fai-core` pass removes the wrapper hop:
  - **Recognizer (`prim_wrapper`, a per-definition query).** Reports a definition
    that is exactly `fun p0 … pk -> Prim.op <a permutation of p0 … pk>`: a single
    function (no lifted lambdas), no captures, a body that is one primitive whose
    operands are a *bijection* of the parameters, with `op.arity()` equal to the
    parameter count. This is shape-based, so a user one-liner that eta-expands an
    operator (which lowers to a primitive, e.g. `let add a b = a + b`) is
    recognized too; it excludes nullary constant wrappers (`Array.empty`, a
    literal operand), nested bodies (`Array.isEmpty`), and row-polymorphic
    definitions (leading offset-evidence parameters are not operands). The result
    is a tiny value, so editing a wrapper's body ripples to its callers only when
    the recognized primitive or permutation actually changes (salsa early cutoff).
  - **Inliner (`core_inlined`, a per-definition query).** Rewrites every
    *saturated* `App` of a recognized wrapper to the primitive. An identity
    permutation splices the arguments straight into the operands; a non-identity
    one (`Array.push`/`unsafeGet`/`unsafeSet`) binds the arguments to fresh locals
    in source order and references them through the permutation, so evaluation
    (hence trap) order is preserved. A wrapper used first-class (not in a saturated
    call) keeps its `Global` reference and stays compiled; one reached only through
    now-inlined calls is dead-code-eliminated.
  - **Runs before reference counting.** Reference counting balances the resulting
    primitive directly: a borrowing primitive (`stringLength`, `arrayGet`) borrows
    its operand exactly as the wrapper's borrow signature did, so an owned argument
    is still dropped at the call site (a codegen-only rewrite would have leaked it).
    Inlining is correctness-neutral and always on; the raw `core` query is
    unchanged for inspection. Purity/totality reasoning still reads `core` — a
    wrapper call and its primitive are equally pure, and the tail-call transform
    already judges a primitive's reorder safety, so the decision is unaffected.
  - **Codegen.** A primitive that yields a scalar `Float` through the uniform
    runtime ABI (`arrayGet` of an `Array Float` element) now unboxes its boxed
    result to the `f64` an unboxed-`Float` context expects, mirroring the result
    coercion a direct call already applied to a generic callee's boxed `Float`.
    (Before inlining, such a primitive only ever appeared at a generic `'a` result
    type inside the wrapper, so no coercion was needed.)

- **General helper inlining (`helper_inlined`, layered on `core_inlined`).** A
  second `fai-core` pass folds **small, non-recursive, intra-file helpers** into
  their callers before reference counting, so factored code (smart constructors,
  a shared `balance`) still gets Perceus reuse — a construction that lived inside a
  *called* helper can now recycle the caller's freed cell. `rc`, `borrow_signature`,
  the mutual-recursion combined loop, and reachability read `helper_inlined` (which
  itself reads `core_inlined`), so it is the back end's view of Core.
  - **Eligibility (`inline_summary`).** A callee is inlined when it is
    **non-recursive** (excluded via `fai_resolve::recursive_defs`, a full intra-file
    reference-graph SCC analysis — *not* the inference `module_sccs`, which cuts
    signatured edges and so would miss a signatured self-recursion), a single
    function with no captures (so no lifted lambda to renumber), non-row-polymorphic
    (no offset evidence), with ≥1 parameter, and whose prim-folded body is at most a
    node budget (currently 64 — admits `bin`/`singleton`, excludes the larger
    `balance`). Inlining is **transitive** (a caller splices the callee's own
    `helper_inlined` body, already folded) and cycle-free precisely because the
    eligible-callee graph over non-recursive nodes is a DAG; the recursion check is
    done **before** reading `helper_inlined`, so a self-call resolves to "not
    inlinable" without forming a query cycle.
  - **Substitution.** A saturated (or over-applied) direct call binds **every**
    argument to a fresh local and remaps the callee's locals to fresh slots; binding
    (not splicing) routes each argument through code generation's single
    representation-coercion point (`define_var`), so a raw scalar flowing into a
    generic position is tagged exactly as the call boundary would have, and the
    callee body's own types are kept verbatim (no instantiation needed under the
    uniform representation). An over-application applies the surplus arguments to the
    inlined result.
  - **Intra-file only.** Only same-file callees are inlined, which keeps the
    cross-module firewall intact (a body edit never crosses a module boundary, and a
    caller's object never depends on another module's body) and keeps an opaque
    type transparent at the splice site. Cross-module general inlining is future work.
  - **Incrementality.** `inline_summary` returns a tiny value (the arity, or
    "not inlinable"), so a callee body edit ripples to its callers only when its
    *eligibility* changes (early cutoff) — for the common non-helper callee it stays
    "not inlinable" and the caller is cut off. An eligible helper's body edit ripples
    only to its same-file callers, never across modules.
  - **The standard library is written with helpers.** `Dict`/`Set` `insert`/`remove`
    rebuild through the `bin` smart constructor (and `singleton` on the empty branch,
    and an all-`bin` `balance`) rather than hand-inlined `DictNode`/`SetNode`; the
    inliner folds `bin` back in, so the non-rotating spine still recycles a unique
    tree's cells in place. The rotating `balance` stays a shared call (over budget),
    so rebalancing allocates fresh — the cost model the reuse differential pins.

- **D122 A dead value's drop is emitted before its continuation (codegen
  ordering; restores in-place mutation through a recursive destructure).** Code
  generation lowered a non-tail `Drop { local, body }` (D101 governs *what* the
  drop emits; this is *when*) by emitting `body` first and the release after it.
  Reference counting only ever drops a value that is **dead in `body`** — the
  abstract soundness interpreter (D76) enforces exactly this, and the tail path
  and `Reset` already release before their continuation — so the late release was
  sound but kept the value alive across the continuation needlessly. Where the
  value is a **matched cell** whose boxed field was projected out and is mutated
  in the continuation, that defeats in-place update: the cell still references the
  field, so the field is shared (`rc > 1`) during the recursion. The headline
  victim was an `Array` threaded through a tuple-returning recursive sort
  (`match partition … with | (p, a2) -> … qsort … a2`): the result tuple was
  dropped only *after* the recursive sort, so the array was copied once per
  recursion frame — O(n) full-buffer copies, i.e. O(n²) work, making the
  contiguous `Array` sorts slower than the linked-`List` sorts they replaced.
  - **Fix.** Emit the release **before** `body` (`drop_local` then the
    continuation), matching the tail path (`expr_tail`), `Reset` (which already
    calls `fai_drop_reuse` before its body), and the soundness interpreter's
    consume-then-body model. The matched cell is freed at its death point, so a
    field projected from it (duplicated when projected) becomes uniquely owned for
    the recursion and is mutated in place. `Array.sort` and a hand-written
    in-place quicksort now copy the buffer **zero** times on a uniquely-owned
    array (an allocation-/copy-count test guards it via a debug-only array-copy
    counter that, unlike the allocation count, makes a per-element copy visible —
    each copy is one allocation but O(length) work).
  - **Soundness.** Purely a code-generation reordering of the existing `Drop`
    node; the reference-counted IR (and so the object-cache fingerprint) is
    unchanged. Releasing a dead value earlier is unobservable in a pure
    reference-counted language (no finalizers; free order is invisible) and can
    only improve allocator reuse. The cache key carries an `early-drop` token in
    its codegen-config stamp so a cache warmed before this change cannot serve a
    stale drop-after object (the fingerprint alone would not distinguish them).
  - **Blast radius.** Global (every non-tail drop releases earlier), but the
    existing reuse differentials and allocation-independence tests are unchanged
    (they share genuinely, so the timing does not make a value unique), and the
    codegen IR tests assert only instruction *presence*, not order. New coverage:
    the array copy-count tests, a random-input sort property test (both
    `Array.sort` and a hand-written quicksort: exactly sorted vs a Rust oracle,
     leak-free, zero copies), and a generated-tree destructure-and-recurse property
     test (folds exercise the drop path, maps the reset path) asserting result and
     leak-freedom.

- **D123 Inter-procedural reuse-token passing (forwarding a freed cell into an
  accepting callee).** Reuse (D77) is intra-function: a freed cell can only be
  recycled by a construction in the same body, so a rebuild that happens in a
  *called* function (a non-inlined helper) cannot reuse the caller's freed cell.
  The headline victim was the weight-balanced `Dict`/`Set` rebalancer: `insert`/
  `remove` free the matched search-path node, but the rotation branch calls the
  large, non-inlined `balance`, so on a rotation the node was freed and `balance`
  allocated fresh — a rotation-heavy unique build cost ~3 cells per entry instead
  of one. Reuse tokens are already plain `i64` values with a runtime null/wrong-
  size fallback, so a token can cross a call boundary.
  - **Two sides.** *Source:* a freed reuse token the intra-function pass could not
    home locally (it would `FreeReuse` it) is **forwarded** into a saturated direct
    call on its path whose callee accepts a token, recorded in the call's reuse
    list (`App.reuse`). *Sink:* a function that can consume incoming tokens gets a
    **token-taking specialized entry** (`{base}__reuse`) whose leading parameters
    are reuse tokens, threaded into its leftover sinks (a construction its own
    resets did not fill, or another forwardable call). Both reuse the intra-
    function first-sink-per-path threading, generalized so a *sink* is a
    construction **or** a forwardable call.
  - **Reuse signature (the seam, modeled on borrow inference D79/D100).**
    `reuse_signature(def)` is the size-classed (field-count) token slots a
    function accepts: the sinks reachable by threading, **net of the function's own
    dying cells**, per-class max across paths. It is inter-procedural via
    forward-through (a forward sink contributes the callee's full capacity), so it
    is a monotone salsa fixpoint — acyclic call graphs resolve as ordinary
    dependencies, a mutual-builder cycle resolves through cycle recovery (start
    empty, grow to the least fixpoint, capped). Early cutoff on the small signature
    bounds a callee edit's ripple to callers that forward to it; the entry **arity**
    needed to test saturation is read from the callee's *borrow signature* (also a
    firewall-stable small value), never its full lowering, so a body edit that
    leaves the arity unchanged does not ripple.
  - **Calling convention & ABI.** `App.reuse` is a `Vec<Option<LocalId>>`, one
    entry per callee slot — a forwarded token (`Some`) or a null-token pad
    (`None`) — so the slot count travels in the IR (and the cache fingerprint),
    needing no extra cross-crate plumbing. A forwarded call passes one leading
    `i64` register per slot (the token, or the null token `0`) ahead of the value
    arguments, to `{base}__reuse`. Tokens are raw `i64`s, never reference-counted.
    The specialized entry is emitted as a **separate object**, so the per-
    definition primary object stays a pure function of the definition (the cache
    firewall); the driver links it only for definitions a reachable caller actually
    forwards to (AOT, JIT, and the daemon-run wire bundle alike), so an
    accepting-but-never-forwarded-to definition costs no extra code generation.
  - **Soundness.** The reference-count oracle (D76) models the new edges: a
    forwarded token is consumed by the call (exactly like a `MakeData` reuse
    token), and a specialized entry's leading token parameters are linear (born at
    entry, consumed once per path). The runtime null/wrong-size check (D77) makes
    any pairing correct, so the analysis is a pure performance choice. A self-tail-
    call is **never** a forward target — the tail-call transform (D99) owns per-
    iteration loop reuse via its destination hole, keeping the two token mechanisms
    disjoint.
  - **Result.** A rotation-heavy unique `Dict`/`Set` build now allocates exactly
    one cell per entry (every rebuilt path, including the `balance` rotations,
    recycled in place); a unique `remove` recycles its rebalanced path. Guarded by
    allocation differentials and a reuse-signature firewall guard (a
    signature-preserving callee edit re-runs only the callee; a signature-changing
    edit recompiles the callee and the one forwarding caller — both independent of
    workspace size). Forwarding currently fires where the freed token reaches a
    *tail* accepting call (the `insert`/`remove` → `balance` shape); extending it to
    the bulk operations (`union`/`intersection`/`difference` → `join`/`split`,
    whose freed operand is plain-dropped rather than freed-for-reuse) is noted as
    future work, as is class-precise multi-slot caller marshalling.

- **D123 Specialize structural `=`/`compare` for known-immediate operands
  (extends D108).** Polymorphic structural comparison — `=`/`<>` and `< <= > >=`/
  `compare` on a *type variable* — previously always called the runtime
  `fai_equal`/`fai_compare`, even when the value at runtime is an immediate (an
  `Int`/`Char`/`Bool` or a nullary constructor), which is the common case for the
  keys of a generic `Dict`/`Set` and the elements of a generic sort. Three changes
  make that common case an inline word compare with no monomorphization.
  - **Inline immediate fast path for maybe-immediate operands (codegen).** D108
    inlined `=`/`compare` only on statically immediate or scalar (`Int`/`Float`)
    operands. Code generation now also emits the immediate guard — both operands
    immediate ⇒ inline word equality / raw three-way, else the structural runtime
    call — for an operand whose type *may* be an immediate at runtime but is not
    statically known: a **type variable**, or a discriminated union / `List` /
    empty record (whose nullary constructors are immediates). The always-boxed
    types (`String`, tuples, non-empty records, arrays, interfaces, functions)
    keep the direct structural call (the guard would always miss). The fallback
    honours the borrow decision reference counting made for the operand type — the
    *owned* `fai_compare`/`fai_equal` for a type variable (`is_boxed_rc` is false),
    the *borrowed* variant for a reference-counted union/`List` — so the emitted
    (non-)consumption agrees with the runtime variant; the immediate fast arm drops
    nothing (immediates), sound in both modes. Purely a code-generation lowering of
    the unchanged `Prim::Eq`/`Prim::Compare` node, so reference counting and the
    object-cache fingerprint are untouched; the codegen-config stamp gains a
    `poly-cmp-inlined` token so a cache warmed before the change cannot serve a
    pre-inlining object. The fallback remains exactly the prior behavior, so the
    fast path is a pure optimization.
  - **`compare` is a primitive wrapper.** `Prelude.compare` was ordinary Fai
    (`if a < b … else if a > b …`, two structural comparisons). It is now the
    one-line wrapper `let compare a b = Prim.compare a b` over a new prelude-private
    `Prim.compare` intrinsic (the structural three-way primitive, the first
    polymorphic non-array intrinsic, typed `'a -> 'a -> Int`). The intrinsic
    inliner folds a saturated `compare x y` to the bare primitive (one inline
    immediate compare), and `compare`'s own first-class body drops from two
    comparisons to one. `Dict`/`Set` now compute `let c = compare key k` once per
    node and branch on `c` (the search-tree three-way is one comparison, not the
    two of `key < k` then `key > k`) — halving both the per-node comparison work
    and, for boxed keys, the per-node key duplications, while preserving the
    in-place reuse of `insert`/`remove`.
  - **Default-ordering sorts compare directly.** `List.sort`/`Array.sort` went
    through `sortBy compare`, so every comparison was an `apply_n` into a passed
    comparator. Each now has a comparator-free recursion (`List.merge`; `Array`'s
    `qsortOrd` family) that compares with the structural `<`/`>`/`<=` directly — an
    inline immediate compare with no `apply_n`. `sortBy`/`mergeBy` keep the
    comparator path for a caller-supplied order (whose `apply_n` is inherent to
    passing a function); the `Array` quicksort body is duplicated for the default
    sort, the deliberate cost of removing the indirection without monomorphization.
  - **Ceiling.** A *boxed* monomorphic key (`String`/record/tuple — e.g. a
    tuple-keyed dictionary) still takes the structural runtime call (the operand is
    always boxed, so the guard misses), and a custom `sortBy` comparator still pays
    its `apply_n`. Inlining those needs specialization at a concrete instantiation
    (opt-in monomorphization), noted as future work.

- **D124 In-place amortized `String` append, with `++` chains left-reassociated
  (closes the concatenation half of #101).** `String` was an immutable contiguous
  byte buffer whose concatenation always allocated a fresh buffer and copied *both*
  operands, so building a string by repeated `++` was O(n²) copying. Two changes
  make incremental construction amortized O(total length), with no surface, type,
  or representation change (the on-disk string layout is unchanged).
  - **`fai_string_concat` appends in place into a unique left operand.** It now
    **owns both** operands (the `Array.push` model — `Prim::StrConcat` dropped from
    the inspect-only borrow set, so reference counting consumes both and an operand
    reused after the concat is duplicated first). Capacity is derived from the
    `size` header (`string_cap = size − STRING_BYTES_OFFSET`), exactly as `Array`
    derives element capacity, so no field is added and the codegen static-literal
    emission is untouched. When the left operand is uniquely owned (`rc == 1`) it
    appends `b`'s bytes into the spare capacity and bumps the length. Otherwise, a
    fitting unique inline right buffer can absorb the prefix with an overlap-safe
    byte shift. If neither buffer fits, a unique left grows into a **doubled**
    buffer; a shared left forks a fresh **tight** buffer (a counted uniqueness-loss
    copy). Right-buffer reuse preserves shared operands and borrowing slice bases.
    Collection joins first check the complete output size and then copy parts and
    separators directly into one Fai buffer. Both list and array inputs remain
    borrowed; the two passes use constant auxiliary storage and support slice views.
    Equality against a short String literal uses a byte-length check before
    any payload reads. Up to 16 bytes fit in two native-width unaligned reads
    covering the start and end; their ranges may overlap. A view resolves to
    the retained base and byte offset. Either operand order, `<>` and pattern
    matching keep the ordinary UTF-8 byte equality and borrowing contract.
    Character-indexed slicing resolves an ASCII prefix by its byte count after a
    wide-byte ASCII check. For a non-ASCII prefix, the remaining scalar index
    gives a conservative byte distance. Round down to a UTF-8 boundary and
    count complete scalars in bulk, leaving a short scalar walk at the end.
    Negative and oversized indices remain clamped without narrowing a full-width Int.
    A second immutable descriptor of the same String kind records proven ASCII
    contents without adding per-object fields. Constructors and completed joins
    establish it, concatenation propagates it in constant work, and a Unicode
    append clears it, including inline native appends. Views inherit only their
    retained base's evidence. Known-ASCII lengths and boundary lookup use byte
    counts directly; unknown descriptors retain the existing scalar scans.
    Direct `Bytes.slice`, `String.take`, `String.drop` and `String.substring`
    calls accept raw integer bounds. A substring looks up the second boundary
    relative to the first, with the absolute end clamped after saturated
    addition so a negative start still counts toward the requested length.
    The consumed substring/take/drop index operands are released after decoding,
    including boxed full-width counts and shared start/length boxes.
    Concatenating the empty string returns the other operand without copying. Leaf
    constructors (`make_string`, `Int.toString`, …) allocate tight: only the
    unique-but-full grow path over-allocates, so a one-shot `a ++ b` wastes nothing
    while a builder amortizes. A new `string_copies()` debug counter (the peer of
    `array_copies()`) records uniqueness-loss forks; a unique builder forks zero
    times.
    A bounded scalar-only loop of short literal appends can check its incoming
    unique, nonempty inline String once. Every carried String derives from that
    owner, so successful growth preserves the proof and each fast iteration only
    checks capacity. If every transition appends a nonempty literal, an initially
    empty, shared or sliced value can re-enter the guard after ordinary startup.
    At most two appends establish the unique buffer; all carried scalar state is
    rebound simultaneously. Uncertain loops keep their ordinary path. This changes
    no owner lifetime or allocation-retention policy.
  - **`++` chains are left-reassociated before reference counting.** `++` is
    right-associative, so a source chain `a ++ b ++ c` is a right-leaning tree of
    `StrConcat` nodes (after the prim/helper inliners), whose left operand at each
    step is a fresh small piece — the in-place append never fires, and a long chain
    re-copies the growing suffix (O(n²)). A `fai-core` transform
    (`reassociate_concat`) rewrites a maximal `StrConcat` tree to **left-nested**
    form so the growing prefix is the unique left accumulator. It runs in
    `rc_lowered` (so it also normalizes synthesized harnesses), reads the
    pre-reference-counting body, and is **behavior-preserving**: concatenation is
    pure and associative, and code generation evaluates a primitive's operands left
    to right, so flattening the tree to its ordered leaves and rebuilding it
    left-nested keeps operand evaluation (hence effect) order. Borrow signatures and
    purity read the un-reassociated inlined body (the rewrite changes neither), so
    only reference counting and codegen observe it.
    When an appended leaf is the resolved `Int.toString` primitive, the same
    pass combines the prefix, the integer and an optional following literal.
    The runtime formats up to 20 ASCII bytes in stack storage, checks the total
    size and appends directly with the usual uniqueness and growth rules.
    The shared decimal renderer divides the unsigned magnitude into two-digit
    groups. A compile-time table supplies ASCII digit pairs in byte order;
    only the leading group can use a single digit.
    A computed suffix stays after the append. An independently bound decimal
    string keeps its original lifetime and can be shared.
    A single immediately borrowed decimal string can occupy a 96-byte native
    frame slot, reused across disjoint reads. The compiler reserves twenty
    bytes for the signed integer and permits at most 44 literal bytes around
    it. Only scalar readers and encoders that copy their inputs are eligible.
    The final drop must follow the reader within a bounded straight-line
    sequence. A substring, split, user callback, alias or other potential
    escape keeps its original allocation.
  - **Proven structurally, not by the named bellwethers.** The acceptance signal is
    a deterministic gate — a `string_build` registry algorithm (a recursive
    literal-append builder) whose allocations stay sub-linear (only the O(log n)
    doublings) and whose `string_copies()` is zero — plus a folded `++` property and
    a first-class `List.foldl (++)` build that likewise never forks. The issue's two
    named cases stay roughly flat in this change: `json_serialize` is dominated by
    `String.join` and the recursive re-copy of subtree strings (already single-pass;
    not a `++` chain or a single accumulator), and `word_count` by `split`'s
    per-piece allocation and list/closure overhead — both addressed elsewhere
    (borrowing slice views for `split`; the array-backed sequence work). The win
    here is structural: any heavy `++`/accumulator builder is now O(n).

- **D125 Borrowing `String` slice views, large-piece-only (closes the slicing half
  of #101).** Substring/`split` previously materialized an owned copy per piece. A
  new heap kind, **`KIND_STRING_SLICE`** (header + byte length + base pointer + byte
  offset, 48 B), is a borrowing view sharing an inline base's bytes; `String.take`,
  `String.drop`, `String.substring`, and `String.split` return one when the piece is
  large, an owned copy when small.
  - **Char-indexed, view-large / copy-small.** The new ops index by **character**
    (consistent with `String.length`; a byte index could split a code point), so a
    slice scans O(position) to the byte boundary then makes an O(1) view. A piece is
    a view iff `byte_len >= 32 && byte_len*4 >= base_byte_len` — the absolute floor
    skips pieces too small to be worth a 48 B header, and the quarter-of-the-base
    ratio bounds retention (a view pins at most ~4× its own bytes), so a small piece
    of a large base is copied rather than pinning it. The ratio is measured against
    the **ultimate inline base** (slicing a slice flattens to that base and adds the
    offsets, so a slice's base is always inline and the byte reader never recurses).
    `split` into a few large pieces views them; many small pieces (words) are copied
    — so `word_count` is unchanged (its per-piece *allocation* is the cost, not the
    byte copy; addressed by the array-backed sequence work).
  - **Transparent to the rest of the language.** A `String` value is inline or a
    slice at runtime; the distinction is invisible to types and to user code. The
    byte length lives at the same offset for both, so length reads are uniform;
    every `String` reader goes through one byte accessor that branches on the kind;
    **equality and ordering treat the two kinds as one "string-like" category** (a
    sliced `"abc"` equals and orders identically to an inline `"abc"`, e.g. as a
    `Dict` key); and the drop child-scan releases a slice's base. Because a `String`
    value may now own a child, **code generation no longer treats `String` as a
    child-free leaf on drop** (only boxed `Int`/`Float` are): a dead string is
    released through the child-scanning runtime drop — a direct free for the inline
    case, a base release for a slice. `++` still appends in place only into a unique
    *inline* left operand (a slice owns no extensible buffer, so it forks).
  - **Proven by a view counter, not by `word_count`.** A `string_views()` debug
    counter (the peer of `string_copies()`) records the zero-copy slice path —
    allocation *count* cannot tell a view from a copy (both are one allocation). The
    deterministic gates assert a large slice is a view (`string_views` increments)
    and a small one a copy, that a view exits leak-free (the shared base released
    when the views die), and that the standard library's own `take`/`drop`/
    `substring` examples run. A `StringSlice` registry algorithm (200 large
    substrings of a base) is the informational Fai-vs-Rust bench (runtime and peak
    memory). Char-indexing means the win is *no byte copy* — asymptotic for `drop`
    (the kept suffix is neither scanned nor copied), a constant factor for the
    scanning ops.
- **D126 Niche (wrapper-free) representation for a monomorphic `Option`, plus
  fused get-or-default accessors (closes #102).** `Some x` previously always
  allocated a one-field cell. A **monomorphic** `Option` is now encoded without it,
  by one of two schemes decided from the payload type at lowering:
  - **Scheme A — always-boxed payload** (`String`, a tuple, a record, another
    boxed ADT): `None` is the immediate `1` and `Some x` is the payload pointer
    unchanged. A boxed payload is never an immediate, so the two never collide.
  - **Scheme B — the payload may itself be an immediate** (`Int`, `Bool`, `Char`,
    `List`, a nullary-bearing union, …): `Some x` is `x` in its uniform
    representation and `None` is a single **immortal, shared sentinel object** of a
    new `KIND_NONE` heap kind (so all `None`s are pointer-equal). The sentinel is a
    **process-static** (`FAI_NONE_VALUE`) that generated code references by its
    **relocatable address** (a `symbol_value`, as for the static descriptors) rather
    than fetching through a `fai_none_value` runtime call — so a tight `Option Int`
    loop pays no per-operation call for its tag tests and `None` builds. It is also
    **never reference-counted**: a `None` is the bare address (no `dup`), niche
    Scheme-B dup/drop skip both an immediate payload and the sentinel (counting only
    a boxed `Some` payload), and the niche/standard conversions leave its count
    alone — so the loop pays no per-`None` count write either. (The static is an
    `UnsafeCell` header — writable — only so it *could* be touched; its count is in
    fact never written, so it is effectively a constant and not a normal allocation,
    and it never trips the leak counter.) The `fai_none_value` accessor remains for
    the niche/standard conversions.

  Scheme B also applies to `Option 'a` with a type-variable payload. That payload
  reaches the generic boundary in standardized uniform form and cannot itself be
  the internal None sentinel. This removes Some cells from generic lookup returns
  without specializing their bodies. A switch between schemes changes only the
  None sentinel, preserving the owned payload. Unannotated data inspections stay
  standard, including generic results instantiated at concrete Float or nested
  Option types; first-class, captured and data-slot values retain their ordinary
  boundary conversions.

  The scheme is carried on the IR's data nodes (`MakeData`/`DataTag`/`DataField`
  gain a `niche` field), so it **survives the object cache's wire form** and is
  part of the content-addressed fingerprint (a niche and a standard def must not
  share an object). It is **erased where the value crosses a uniform slot** — a
  generic position, a closure environment, an `apply_n`/first-class argument or
  result — via runtime conversions (`fai_niche_{a,b}_to_std` /
  `fai_std_to_niche_{a,b}`); the first-class wrapper bridges the ABI. *Within* a
  function the niche encoding is **kept wrapper-free across every local, branch
  merge, and loop carry**: codegen classifies a local niche when any value reaching
  it (an alias, an `if`/`match` arm, a `Recur` argument, an entry parameter) is
  niche, propagated to a fixpoint, so conversions happen only at the true erasure
  boundaries above. Without this, a niche value flowing through a reference-count
  wrapper or a branch merge reverted to the standard form — heap-allocating a
  `Some` cell and converting straight back — so an `Option` threaded through a loop
  allocated once per iteration.
  Constructing `Some payload` gives the Option a distinct SSA identity before
  recording its representation, even when its bits equal the payload's. A live
  payload alias keeps its original interpretation at subsequent comparisons and
  uniform boundaries. The identity instruction is optimized away after emission,
  so this separation adds neither an allocation nor a runtime wrapper.
  - **Owned, not borrowed.** A niche `Option` parameter is always passed **owned**
    (the borrow signature never borrows one): a borrowed niche argument would force
    the caller to convert a *duplicate* (the conversion consumes its input), so
    keeping it owned lets the callee drop it cheaply — an immediate `Some`, or the
    immortal sentinel. A niche value flowing into a *generic* function's borrowed
    parameter still converts a duplicate.
  - **Comparison converts first.** A niche value and a standard value of the same
    type have incomparable encodings, so `=`/`compare` convert a niche operand to
    the standard form before comparing; `KIND_NONE` also gets runtime equality and
    ordering cases (`None = None`; `None` sorts before any `Some`, matching the
    declaration order). The reuse pass excludes a niche `Some` (it is wrapper-free,
    so there is no cell to reset).
  - **Scope.** **Nesting is not niche-encoded** (an `Option (Option …)` payload
    uses the standard representation) — which is why a single global sentinel
    suffices rather than per-type ones. **`Result` keeps its standard two-cell
    representation**; instead, the lookup-and-default idioms get **fused
    get-or-default accessors** that never materialize the intermediate `Option`:
    `Dict.getOr`/`getOrElse`/`member`, `Option.getOrElse`, and
    `Result.withDefault`/`getOrElse`/`toOption`. (A `getOrCompute` taking a thunk
    was considered and dropped: a cross-file callback overflowed the stack on deep
    memoization; `FibMemo` uses `member` + `getOr` instead.)
  - **Measured.** Three Option-heavy registry algorithms — `OptionEval` (a safe
    evaluator threading `Option Int` through binds), `OptionPath` (association-list
    next-pointer walks), and `OptionTreeFind` (binary-search-tree lookups) — bench
    the Scheme-B path against Rust.
- **D127 Stack-allocate non-escaping closures (closure escape analysis, the
  `MakeClosure` facet of #103).** Every `fun … ->` previously heap-allocated a
  reference-counted cell, even a non-capturing one and even a lambda that is merely
  handed to `List.map`/`foldl` and dropped at the end of the call. A `MakeClosure`
  now carries a **`ClosureAlloc`** (`Static` / `Stack` / `Heap`) choosing its cell.
  - **`Static` (no captures).** A non-capturing lambda has no per-activation
    environment, so it references one immortal static closure (D51) — no allocation,
    set at lowering, always sound (it captures nothing and is never freed).
  - **`Stack` (captures, non-escaping).** A capturing lambda that provably does not
    outlive its creating frame is built in a stack cell, laid out exactly like a
    heap closure but tagged **`KIND_STACK_CLOSURE`**: `apply_n`, `dup`, and the env
    child-scan are unchanged, but when its reference count reaches zero the runtime
    releases its captures yet does **not** free the cell (the frame reclaims the slot
    on return). Reference counting is therefore *identical* to the heap case — only
    the cell's storage and the elided free differ — so the single new soundness
    obligation is that the closure never escapes the frame. **Partial applications
    get the same treatment:** an under-application of a known function that does not
    escape carries `Stack` on its `App` node and builds its cell — the target's
    static closure plus the stored arguments — in a stack slot tagged
    **`KIND_STACK_PAP`** (the `KIND_PAP` peer), again released-not-freed at death.
  - **`Heap` (may escape).** The conservative default. For an under-applied
    known function in scheduled code, the emitter can store its partial
    application in static data when one to eight evaluated uniform slots are
    all tagged constants or permanent data. The target relocation keeps the
    uniform closure. The usual `KIND_PAP` application path handles extension,
    saturation and excess arguments. Dynamic captures and larger prefixes
    continue to use the heap.
  - **Escape analysis** (`fai-rc/escape.rs`) establishes non-escape. A value escapes
    when it is returned, stored in a constructor/record or a storing primitive,
    captured into another closure, or passed to a callee parameter that itself
    escapes. An under-application retains its callee in a partial application,
    so non-escape requires a runtime-arity proof of saturation. The internal
    per-parameter **escape profile** distinguishes unconditional retention from
    applying a parameter to at least `n` arguments: a known callback of arity
    at most `n` can still stack-allocate in `List.map`/`foldl`, while an unknown or
    under-applied callback stays on the heap. The public **`escape_signature`**
    is the conservative boolean projection. Profiles use an inter-procedural monotone fixpoint —
    optimistic (nothing escapes), a self-call uses the in-progress signature, a
    cross-function call reads the callee's signature, mutual recursion a salsa cycle
    — mirroring `borrow_signature`; a row-polymorphic definition (only ever called
    curried) is conservatively all-escape. A context-aware marking pass then restamps
    each non-escaping capturing `MakeClosure` `Stack`, deciding an inline closure by
    the position it occupies and a `let`-bound one by whether its local reaches an
    escaping sink. Let-bound partial applications are tracked roots; conditional
    aliases merge both branches' origins, including nested-let results. Unknown
    (first-class) callees' arguments, primitive operands, and captures
    are conservatively escaping.
  - **Direct-calling a known closure.** A saturated application of a local bound to
    a `MakeClosure` (a `let f = fun … -> …` applied in scope, which the inliner keeps
    when `f` is used more than once) is code-generated as a **direct call** to the
    lifted function — its environment read from the closure cell, its arguments in
    the uniform slot array — then the closure dropped, exactly the machine call
    `apply_n` makes for a saturated closure, minus the dispatch (descriptor/arity
    checks and the indirect code pointer). Reference counting is unchanged (the
    closure is still *consumed* at the call, the drop replacing `apply_n`'s), so this
    needed no borrow analysis; it works uniformly for a static, stack, or heap
    closure local.
  - **Validated** by `closure_allocations()`/`pap_allocations()` debug counters (the
    peers of `string_copies()`/`string_views()`: a non-capturing or non-escaping
    lambda — or partial application — built per loop iteration adds zero heap cells,
    an escaping one adds one each), by the runtime leak check (a stack cell's
    children are released and the cell is never freed), and by the closure-heavy
    algorithm benches running correctly. A closure *returned from a CAF* (e.g.
    `FoldPipeline`'s `transform`) escapes its definition, so escape analysis cannot
    confine it directly; that case is instead reduced away before reference counting
    by the simplify pass (see D132).

- **D128 Deforest `List`/`Array` combinator pipelines (a Core-level fusion pass):**
  a pipeline of directly-nested standard combinators — a producer, transformers,
  then a consumer (`Array.sum (Array.map f (Array.range 0 n))`) — builds one
  intermediate sequence per stage only to walk it once. A new pass (`fai-core`'s
  `fuse_def`) recognizes such a chain and rewrites it to a single synthesized loop
  that materializes no intermediate, eliminating the buffers/spines between stages.
  - **Where/how it recognizes.** Run just before reference counting (the
    `reassociate_concat` slot), on the `helper_inlined` body, where a recursive
    combinator call is still a `Call` to its resolved std symbol. Recognition is by
    **resolved `DefId`** (a `fusion_defs` resolver reads only module headers), never
    by reading a combinator's body — so editing a combinator's body never changes
    what fuses (the cross-module firewall; guarded by a `perf_guards` test).
  - **Menu.** Producers `range`/`Array.init`/`Array.repeat` and a syntactic
    list/array literal; transformers `map`/`filter`; consumers
    `foldl`/`foldr`/`sum`/`length`/`all`/`any`/`find`/`member` and a terminal
    `map`/`filter` builder — for both `List` and `Array`, and over any
    `List`/`Array`-typed *value* source (a Local, a call result, or a fusion
    barrier's output like `reverse`).
    Array ranges use the library's wrapping `hi - lo` count and `lo + index`
    elements; list ranges compare endpoints directly. Reverse list-range loops
    carry an exclusive upper cursor, and reverse indexed producers handle
    nonpositive counts before computing their final index, so `i64::MIN` cannot
    wrap the loop back into a nonempty range.
  - **What it emits.** One synthesized self-tail-recursive top-level loop (a
    `fuse#…` name, sharing no name with a source binding) — a numeric index loop for
    a range/`init`/`repeat`, an indexed loop for an `Array` value, a spine walk for a
    `List` value, a `foldr` driving downward, a `List` builder via
    tail-recursion-modulo-cons. The loop is emitted exactly like the
    mutual-recursion combined loop: the consuming definition's `fuse_def` result
    carries both the rewritten body and the loops; the driver reference-counts them
    in memory (`rc_owned`) and code-generates them at assembly across every path
    (AOT, JIT, run-bundle, `jit_compile`, the contract harness). The loop takes the
    **raw-scalar register ABI** (untagged `Int` index/accumulator), so a pure
    arithmetic pipeline (`map_sum`) becomes a register loop. A **small literal** is
    instead **unrolled** to straight-line code under a node budget (no loop, the
    literal's cells gone), falling back to walking it as a value source when over
    budget. A **literal element lambda is inlined** into the loop (lifting its
    captures to loop parameters), so `map_sum` has no per-element dispatch; a
    non-literal element function (e.g. `FoldPipeline`'s composed `transform`) is
    passed and applied via `apply_n` (the residual dispatch is #94/#103, not this
    pass). `find` builds a niche-correct `Option`. Dead lifted lambdas left after
    inlining are pruned (renumbering `FnId`s).
  - **Behavior-preserving.** Only directly-nested applications fuse, so every
    intermediate is an unnamed temporary consumed exactly once (a shared/`let`-bound
    value is the loop's *source*, never fused away — `map_sum_shared`); and a stage
    fuses only when its element function is **pure and provably total**. The shared
    Core reorder-safety analysis excludes effects, potentially trapping primitives,
    unknown calls, and recursion. A named function's arity-aware boolean query
    inspects its body and provides early cutoff when an edit preserves totality;
    pure effect rows alone do not establish termination or absence of traps.
    Unsafe literal elements, fold initializers, member targets, and producer
    arguments retain eager evaluation. Ordinary finite-allocation resource
    exhaustion is outside the totality classification.
  - **Strict literal folds.** A small directly consumed List literal can unroll
    even when its callback is effectful or not proven total. Callback and initial
    accumulator evaluation precede the producer prefix and every strict element
    initializer; only then do calls run in fold order. A bounded non-recursive
    same-file producer can expose its literal through a separate eligibility
    query, preserving early cutoff for rejected bodies. Shared sources, dynamic
    tails and resource-bearing or unknown element types stay materialized.
    Resource-bearing producer arguments retain their original call boundary.
  - **Single-operation Array lowering** shares the typed loop generator without
    relaxing cross-stage safety. Standalone `range`/`repeat`/`init` build their
    arrays directly; individual maps, folds, filters, and searches walk an already
    evaluated array. Operand bindings preserve callback construction, initial
    accumulator, and source order even when they have effects or trap. Literal
    callbacks with the supported capture shape inline; other callbacks, including
    nested lifted closures, retain a first-class argument and its original function
    identities. Exactly saturated, small, non-recursive same-file helpers inline
    under the ordinary helper budget, exposing element updates to reuse analysis;
    other known direct globals remain direct calls. The loop retains scalar
    accumulator types and the library's capacity/count/wraparound rules.
  - **Repeated independent numeric maps.** A counted tail loop carrying one
    array solely through a small, capture-free, total numeric callback can run
    its iterations per element instead. The non-wrapping unit-step counter and
    invariant bound preserve the exact number of transitions. Float states up to
    four components run in pairs to retain independent instruction streams; an
    odd element uses the single-state worker. The original no-iteration branch
    returns its input, and ordinary array ownership copies a shared input once.
    Scalar replacement keeps the states in registers. Generated functions expose
    their explicit ABI to ownership lowering as well as native emission. Effects,
    traps, resources and cross-element dependencies remain conservative barriers.
  - **Exposed intrinsic calls.** Fusion reruns the existing intrinsic-wrapper
    recognizer on generated loops and rewritten continuations before ownership
    insertion. Exactly saturated calls become primitives with the same operand
    order; partial and first-class uses retain the uniform value boundary. Source
    wrapper summaries keep their existing early-cutoff behavior.
  - **Materialized concatenation.** `List.concat` traverses chunks directly in
    one constructor-tail loop, without first reversing the outer list. Unique
    prefix cells are reused, shared prefixes are copied, and the final chunk is
    transferred intact. `concatMap` still evaluates every producer before this
    flattening starts; its materialized results and their order are preserved.
  - **Staged concatenation folds.** A fold can walk a materialized list of chunks
    instead of copying `List.concat`'s flattened spine, including a single-use
    concatenation binding. `concatMap` retains a strict map stage: every producer
    callback completes before the fold begins, so no totality assumption or
    producer/consumer reordering is needed. Shared/escaping flat lists keep their
    construction. The loop consumes chunk spines through ordinary Perceus rules.
  - **Prefix reversal.** The standard `append (reverse (take n xs)) (drop n xs)`
    idiom becomes one ownership-aware traversal when the repeated count/list are
    identical already-evaluated operands. The runtime reverses unique tail edges
    in place, copies shared cells, and fills the first reversed cell's empty tail
    with the untouched suffix. All elements and aliases are preserved; negative
    counts leave the list unchanged and oversized counts reverse the whole list.
  - **Owned same-type maps.** A direct `Array.map` with unchanged element type
    owns its materialized source buffer, copying it once when shared. Internal
    unique/take/put operations move each element into the callback and restore its
    result, leaving a drop-safe hole while the callback runs. This lets a unique
    record remain unique inside the callback. Captured aliases keep the original
    array alive and trigger the copy; generic float slots retain their self-tag
    and re-box only at generic boundaries. Other map shapes keep the regular
    builder/fusion paths. The operations are compiler-internal, never source names.
    Bounded owned Float-record map continuations can be versioned after one
    unique/raw-layout header check. The common path carries exact scalar metadata
    through projections and reset, while boxed/shared inputs keep the generic
    branch. Duplicates and calls invalidate uniqueness, and fixed-shape reset
    tokens carry their exact allocation size to avoid redundant size decoding.
    Bounded record/tuple and cons resets inline their unique-owner path, including
    scalar-aware child release; rebuilding into a correctly sized token writes the
    header and fields directly. Missing/wrong-sized tokens, shared or unknown
    cells, and concurrent execution retain runtime handling. Descendant release
    remains iterative, and immortal/shared child counts retain their protocol.
    Fresh non-niche data constructions of up to eight fields use the same exposed
    pool heads as array allocation, writing the header and fields inline on a hit.
    Empty pools, wider shapes and concurrent code retain runtime construction.
    For concurrent construction of compact cells with up to four uniform fields,
    generated code passes a precomputed initial header and the owned slot words
    in registers after evaluating the fields in source order. A reuse entry also
    receives the token. Windows x64 has four argument registers, so only three
    fresh fields or two with a token fit. The six arguments of four-field reuse
    fit on x86-64 System V and AArch64. The runtime checks the original physical
    allocation size before reuse and otherwise allocates on the current worker.
    Calls exceeding the register budget, larger shapes, scalar bitmaps and
    extended headers retain the general field-array ABI.
    Tail loops cache the pool base; a non-looping branch fetches it at allocation
    so recursive leaf calls do not pay a lookup. Debug counters remain balanced.
    Native SSA values known to be permanent String literals or capture-free
    closures need no ownership operations, including under concurrency. Unknown
    merges and loop-carried values keep their ordinary reference-count behavior.
    Read-only Array length/get/peek can inline during concurrent execution:
    immutable slots require no pool pointer or uniqueness test, while owned boxed
    results retain concurrency-aware reference acquisition. Mutation stays runtime.
    A missing reuse token takes the same inline small-data allocation path; a
    wrong-sized token retains runtime handling. Pool lookup stays lazy for a
    function that otherwise only reuses cells, avoiding overhead on successful
    unique reconstruction.
  - **Carve-outs.** `foldr` over a non-reversible `List` value is left unfused (a
    single tail loop is impossible without a reverse pass or unsafe deep recursion,
    which std itself avoids); a pipeline inside a **mutual-recursion group member**
    is not fused (the combined loop is built from the pre-fusion body); fusion is
    skipped entirely inside the standard library (so the combinators stay tested by
    their own contracts). Deferred (per #116): `zip`/`concat`/`concatMap`,
    `take`/`drop`/`takeWhile`/`dropWhile`, the `toList`/`fromList` bridge, and
    fusing across an effectful stage.
  - **Rationale (over alternatives).** A bounded, symbol-keyed Core rewrite wins the
    target shapes now, fits the salsa firewall, and has a direct precedent
    (`reassociate_concat` + the mutual-recursion machinery). foldr/build and stream
    fusion both rely on inlining/eliding per-element step closures, which the
    uniform-boxed, `apply_n`-dispatched runtime does not yet do (#94/#103), so they
    would pessimize. The synthesized-loop form (over rewriting to existing
    combinators + a composed closure) has the higher performance ceiling — a fully
    inlined literal-lambda pipeline reaches a zero-allocation, zero-dispatch register
    loop — at the cost of threading synthetic definitions through the driver, as the
    mutual-recursion combined loops already do.
  - **Validated** by allocation tests (`map_sum` over a range allocates the same as
    a pure-arithmetic baseline — zero buffers; a `List` pipeline's allocation count
    is independent of `n`), IR-shape unit tests (which chains fuse, which are barred
    — the effect barrier, the shared-source materialization), AOT/JIT e2e tests
    across the menu, the `algorithms` oracle suite (`MapSum`/`MapSumShared`/
    `FoldPipeline`/`SpectralNorm`), and the firewall/edit-churn `perf_guards` test.
    The deforestation half of #85 (the array-backed representation half was #111).
- **D129 Inline `Array` element access (get/set/length/push):** every `Array`
  element operation used to compile to an out-of-line runtime call, so a hot index
  loop over an `Array Int`/`Array Float` paid a call + index-unbox + dup/drop per
  touch where Rust emits one load/store. Codegen now compiles `Prim.array{Length,
  Get,Set,Push}` **inline** when the array operand is a statically recognized
  `App(Con::Array, elem)` (`array_prim` in `fai-codegen`'s `emit`, after the
  int/float inliners), returning `None` to keep the runtime call only for an
  unrecognized (bare `Ty::Error`) operand.
  - **Representations.** `length` is a field load yielding a raw `Int`. `unsafeGet`
    is an inline unsigned bounds check + a slot load: an `Int` element read to a raw
    `i64` and a `Float` to an unboxed `f64` (both borrow the array — no dup/drop),
    any other element (a concrete boxed type, a **type variable**, or an erased
    `App(Con::Array, Error)`) the slot word with an inline tag-checked dup, so the
    returned reference outlives the borrowed array. `unsafeSet`/`push` inline the
    unique-owner (`rc == 1`) fast path — an in-place slot store (set releasing the
    overwritten element via a uniform-representation drop; push bumping the length,
    capacity derived as `(size − ELEMS) / 8`) — and fall back to the runtime
    `fai_array_set`/`fai_array_push` for the shared-copy / grow case (set's fallback
    also serves the out-of-bounds abort).
  - **Generic too (not just monomorphic).** Inlining keys off the operand being an
    array, not a concrete element, so the generic std combinators (compiled once at a
    type variable — `Array.foldl`/`map`/`sort`/`swap`) inline as well; an immediate
    element behind the type variable skips its tag-checked dup/drop at runtime. This
    is what speeds up the std `Array.sort` (the `MergeSort` workload), which never
    sees a concrete element. The `unsafeGet` wrapper is intrinsic-inlined to
    `Prim.arrayGet` carrying the call-site operand's concrete type, so a direct
    `Array.unsafeGet i (xs : Array Int)` reaches codegen at `Int`.
  - **Out-of-bounds still aborts (a located fault, "like `/`").** The inline get's
    bounds check, on failure, calls a new `fai_array_index_panic` runtime symbol
    (`fai_panic("array index out of bounds")`) on a cold branch, preserving the
     documented abort. The bounds check was kept unconditionally (`unsafeGet`/`get`
     lower to the same `Prim`, so it can't be selectively skipped at the primitive),
     so the safe `get`/`set` paid a redundant second check — since elided by the
     difference-bound bounds-check elimination (D131).
  - **rc helpers.** The local-keyed inline reference-count emitters were refactored
    to value-keyed cores (`emit_rc_incr_value`/`emit_rc_dec_then_value`/
    `emit_inline_drop_value`) so an array element (a value with no backing local) can
    be dup'd/dropped inline; `uniform_drop_class` is `drop_class` except a slot
    `Float` is the boxed leaf it is in a slot, not the unboxed scalar a `Float` local
    is.
  - **Cache.** A codegen-only change does not move the rc'd-IR fingerprint, so the
    `CODEGEN_CONFIG` stamp gains an `array-access-inlined` token to invalidate stale
    cached objects.
  - **Standing notes.** `Array Float` now stores raw, inline `f64`s (D133), so a
    concrete Float-array write loop is allocation-free too — `unsafeSet`/`push` store
    the raw bits in place, no per-element box. The redundant safe-path bounds check is
    since elided by bounds-check elimination (D131). `withCapacity`/`split`/`join`
    stay runtime calls (their cost is the irreducible allocation/string work).
  - **Validated** by codegen IR-shape tests (the inline bounds/unique checks and slot
    load/store, not a runtime call), `arrays` e2e tests (`Int`/`Float`/boxed/generic
    correctness + leak-free, in-place preserved), the array generate-and-run oracle
    proptest, and a `native` subprocess test asserting an out-of-bounds `unsafeGet`
    aborts with the located message. Issue #138 (under #136); complements #112
    (`Array Float` storage) and #120 (aggregate SROA).

- **D129 Hash-based associative containers (`HashDict`/`HashSet`) over a structural
  hash primitive, open-addressed and `Array`-backed.** std's only map/set was the
  O(log n) weight-balanced BST (D116); the associative-container benchmarks (a
  whole cluster of the Fai-vs-Rust gap) were dominated by that algorithmic +
  representation gap against Rust's flat `HashMap`. Add an unordered O(1)-average
  family alongside the ordered one.
  - **Hashing is a structural primitive, not an interface.** A new `Prim.hash`
    (runtime `fai_hash`/`fai_hash_borrowed`) mirrors `Prim.compare`/`fai_equal`: a
    borrowing recursive walk over the uniform value representation, kind-dispatched
    on the descriptor, that **agrees with structural equality** (`a = b` ⇒
    `hash a = hash b`) — Ints by logical value, `Float`/scalar slots by raw bits,
    inline-and-slice strings by content, data cells by tag + fields, arrays by
    length + elements, the niche `None` sentinel like a standard `None`. It returns
    a non-negative immediate `Int` (a splitmix64 finalizer, masked to 62 bits so it
    never boxes). Chosen over a user-facing `Hash` interface for the same reasons
    `Dict`/`Set` use structural `compare` rather than an `Ord` dictionary:
    consistency, no per-key-type instance burden, and it works on tuple/ADT keys
    with no user code. Prelude-private (`Prim.*`, std-only), consumed by the
    containers; `borrows_operand` so hashing a key does not consume it.
    Aggregate hashing uses an ordered rotate/xor/multiply fold followed by one
    final avalanche. Numeric leaves contribute raw logical words inside that
    fold, while standalone scalar hashes retain their existing finalizer.
    Compact/extended headers and boxed/raw Float layouts produce identical
    hashes for equal values. This changes aggregate hash values and may change
    the containers' unspecified iteration order between compiler versions.
  - **Open addressing, `Array`-backed, copy-on-share — "like `Array`", not a
    persistent trie.** Each container is an opaque single-constructor wrapper of a
    live count and a power-of-two `Array` of slots (`HD Int (Array (Slot 'k 'v))`),
    with a private `Slot = Empty | Full …`. Linear probing; backward-shift deletion
    (so the slot type stays two-state — no tombstones touching the hot paths).
    Index is `hash & (cap-1)`; grow and rehash past load 3/4; `HashDict` grows its
    bucket count fourfold to reduce rehash work, trading more spare capacity for
    fewer scans, while `HashSet` retains twofold growth. The empty
    container holds a zero-length array and allocates on first insert. Entry
    cells are reused during rehash: the new bucket array takes a reference to each
    existing `Full` cell rather than reconstructing its identical fields. The
    old buffer releases its references after rehash, preserving shared snapshots.
    Value semantics come from `Array`: a uniquely-owned table mutates slots in
    place (a threaded build allocates only the per-entry `Full` cell), a shared one
    copies. The inspect-only `get`/`getOr`/`member` only read slots, so borrow
    inference lends the table — a `get`-then-`insert` step stays in place. A HAMT
    was rejected: worse constant factors and it does not match the Perceus in-place
    model the benchmarks reward.
  - **`Slot` (one boxed cell per entry) over parallel arrays.** `Empty` is a
    nameable nullary immediate, so the backing array is `Array.repeat cap Empty`
    with no per-empty-slot heap cell and RC-clean drops; an occupied slot is one
    `Full` cell (tag + key [+ value]) — one allocation per entry, cheaper than a
    5-field `DictNode`. The alternative (parallel `keys`/`vals`/control arrays with
    no per-entry box) needs a generic "array of a chosen immediate" intrinsic and
    delicate RC for the uninitialized slots; left as **future work** (it intersects
    the "scalarize `Array` elements" and inline-array-access items), since the
    boxed-`Slot` form already turns O(log n)-with-`compare` into O(1)-with-`hash`.
  - **Iteration order is unspecified but deterministic** (slot/probe order, a pure
    function of the operation sequence — no per-run seed or pointer addresses), so
    `HashDict`/`HashSet` omit the ordered-only operations (`foldr`, range, a sorted
    `toList`); the ordered `Dict`/`Set` remain for those. Container `=` compares
    the representation, not the contents, for both families (different layouts/balances
    of the same entries differ), so contents are compared via a canonical form
    (sorted `toList`); the laws are membership-based to avoid order.
  - **Value-oriented single-probe updates.** `HashDict.updateOr fallback f key d`
    invokes its pure callback once on the existing value or fallback and stores
    the result, without building an `Option`. The key is hashed once; hits and
    nongrowing misses use one probe chain. Only an absent insertion can grow,
    and placement afterward reuses the saved hash. The probe returns its slot
    index without allocating; a unique wrapper is recycled at the final update.
    Shared tables and independently shared values retain normal
    value semantics. Histogram and neighbour-count samples use this operation.
  - **Validation.** Runtime unit tests for the hash/equality agreement across every
    kind; the containers' own `example`/`forall` laws (insert/remove/member, size,
    set ops) under property testing; a scale suite vs Rust `HashMap`/`HashSet`
    (sorted/reverse/scrambled, removal, set ops) with order-independent checksums
    and leak-free exit; an allocation test pinning the unique-build-is-in-place
    (zero copy-on-write) contract; and the nine migrated `algorithms` oracles. Adds
    `Prim.hash` across resolve/types/core/codegen/runtime, `std/collections/HashDict.fai` and
  `std/collections/HashSet.fai`, and the `Prelude` re-exports. The hash-container half of the
  associative-container cluster (#137).

- **D130 Inline the structural hash (`Prim.hash`) for immediate/`Int`/`Float`
  operands.** The hash containers (D129) compute a bucket on every
  `insert`/`get`/`member`/probe via `indexFor cap key = Int.and (Prim.hash key)
  (cap - 1)`, but `Prim.hash` always lowered to an out-of-line
  `fai_hash`/`fai_hash_borrowed` call — one call per operation whose body is just a
  splitmix64 finalizer. Codegen now compiles `Prim.hash` of an immediate-shaped
  operand **inline** (`inline_hash` in `fai-codegen`'s `emit`, the peer of
  `inline_compare`/`inline_eq`), mirroring their operand ladder: a `Bool`/`Char`/
  `Unit` untags its payload and mixes it bare; an `Int` mixes a raw operand
  directly and guards a tagged immediate over the `fai_hash` fallback (a boxed,
  overflowed `Int` hashes its full 64-bit value out of line); a scalar `Float`
  reinterprets its bits and mixes them (matching the runtime's boxed-`Float` hash);
  a possibly-immediate operand (a type variable, nullary-bearing union, `List`,
  empty record — the generic container's key) guards the immediate fast path over
  the structural call, honouring the same borrow decision reference counting made;
  and an always-boxed operand (`String`, record, tuple, `Array`, interface) keeps
  the out-of-line call.
  - **Bit-identity is the contract.** The inline finalizer (`mix64`/
    `hash_payload_raw`) is emitted instruction-for-instruction equal to the
    runtime's `mix64` — the splitmix64 avalanche (logical shifts, wrapping
    multiplies) masked to 62 bits, then tagged — so the inline and out-of-line
    paths agree (a key hashed inline at insert finds the same bucket as one hashed
    out of line elsewhere). The result is a non-negative immediate `Int`.
  - **Niche carve-out (the correctness pitfall).** A niche `Option` operand is
    *never* hashed on its wrapper-free encoding: a niche `Some x` is the bare
    payload, but a key stored in a uniform `Array` slot is standardized (hashed as
    `tag + field`), so hashing the bare payload would land in a different bucket and
    never be found. The inline path converts an owned standard temporary and hashes
    that (consuming it), exactly as `inline_compare` does. Through the generic
    containers the key is a type variable (standardized at the boundary), so this
    branch is defensive parity rather than a path the containers reach.
  - **Cache.** A codegen-only change leaves the rc'd-IR fingerprint untouched, so
    the `CODEGEN_CONFIG` stamp gains a `hash-inlined` token to invalidate stale
    cached objects.
  - **Float in scope (unlike the issue's initial sketch).** A scalar `Float`
    operand inlines too (no box + call), since the bit-reinterpret machinery
    already exists for `=`/`compare`.
  - **Validated** by JIT bit-identity tests (an immediate/boxed `Int`'s inline hash
    equals the runtime `fai_hash` of the same value, bit for bit, including
    negatives), a `Float` agreement test (inline equals the boxed out-of-line
    path), a niche carve-out pin (a niche `Some "…"` hashes as its standard form,
    matching a laundered copy), codegen IR-shape tests (the inline finalizer for
    `Int`/`Float`, the runtime call kept for a `String`), and `HashDict`/`HashSet`
    round-trips over niche `Option String` keys alongside the existing
    Fai-vs-Rust scale suite. Issue #173 (under #136); complements #138 (inline
    `Array` access), the sibling per-operation call in the same loop.

- **D131 Bounds-check elimination for inlined `Array` access (a difference-bound
  analysis eliding a provably-redundant inline check).** The inline `Array`
  get/set (D124/#138) kept an *unconditional* unsigned bounds check on every
  access, so the safe `get`/`set` (which already guard `i >= 0 && i < length`) paid
  a second check and an `i`-from-`0 .. length` loop re-checked every iteration. A
  small **difference-bound fact engine** (`fai-core/src/bounds.rs`) now proves an
  index within `0 .. len`, and code generation drops the redundant check (the set
  keeps its `rc == 1` uniqueness branch).
  - **The domain.** A weighted graph of difference constraints `a <= b + c` over
    terms `{0, an int local, len(an array local)}`; an inequality is entailed when
    the shortest path's weight allows it (`i >= 0` is `0 -> i <= 0`, `i < len(a)`
    is `i -> len(a) <= -1`). Transfer functions interpret `+`/`-` (literal and
    var), `&` masks (`0 <= x & m <= m` for `m >= 0`, the hash-bucket idiom), `%`
    non-negativity, and the `Array` length-producing primitives; an `if` refines
    each branch with its dominating guard (including a disequality-from-zero bump,
    so `cap != 0` with `cap >= 0` gives `cap >= 1`). Reference-count wrappers are
    peeled. Since integers wrap, an arithmetic difference relation is admitted
    only when operand intervals prove it cannot overflow. Those intervals use
    the existing graph and architectural limits (a valid array's eight-byte slots
    fit within a signed-size allocation), computed in wider arithmetic. Guard
    offsets, negation, and constant folding handle the complete `i64` range;
    unrepresentable facts are discarded. A cost cap bails to no-facts on a
    pathological definition. Sort bounds should come from the actual array length,
    including when a negative requested size creates an empty array.
    A successful checked get/peek/set contributes its index postcondition only
    after evaluation. This can justify later same-array accesses and caller facts,
    while the initial required check remains. Proven unique, in-bounds writes
    emit their store directly rather than retaining an always-taken guard and
    unreachable shared-copy fallback.
  - **Interprocedural, file-local.** A loop index passed a literal `0` start is
    non-negative only because of its caller, so entry facts are inferred caller-
    directed. A `private` definition's whole caller set is in its own file
    (cross-file references can only name `public` members), so `entry_bounds` is a
    **file-local** greatest fixpoint (`fai-rc/src/bounds_sig.rs`): the meet over
    every in-file call site of the facts provable for the arguments, with a
    self-call (loop back-edge) made to preserve each candidate and an
    upward-creeping bound **widened** away to converge. A `public` or
    first-class-used definition gets no entry facts (its callers are unknown). This
    caller graph includes synthesized sequence loops with their actual parameter
    layouts, bodies and result facts. Calls and first-class references moved into
    those loops must constrain private helpers just like source-level callers. This
    analysis keeps contract-referenced helpers conservative because their generated
    harness inputs are independent of ordinary callers. Resolution retains these
    contract dependency roots even when a value body also references the same helper.
    It keeps `object_code` a pure per-definition unit (facts depend only on the
    definition's own module), so the cross-module codegen firewall holds. So the
    hot index loops and the `HashDict`/`HashSet` bucket probes (`h & (cap - 1)`
    with `cap == length slots`) elide. The recursive in-place sorts need the
    relational extension layered on top (see D134).
  - **Cache & wire.** A codegen-only change leaves the rc'd-IR fingerprint
    untouched, so the `CODEGEN_CONFIG` stamp gains a `bounds-check-elim` token and
    the on-disk key mixes in the definition's entry facts and its callees' result
    facts; the wire bundle carries both so a daemon worker elides identically.
    Generated fusion loops use their owning file's inferred facts when emitting
    AOT objects, and both run and contract bundles retain those same facts.
    Synthetic wrappers and combined functions with different parameter layouts
    retain conservative metadata. Bounds propagation does not change ownership
    signatures or release points.
  - **Validated** by codegen IR-shape tests (the redundant `ult` gone for the safe
    `get`/`set`, a `0 .. length` loop, and a masked bucket index; kept for an
    unguarded or partially guarded access), a **shadow-check** soundness net (a
    test mode retains an elided check but routes its failure to a distinct abort,
    so a generate-and-run proptest over random array pipelines and quicksort turns
    any over-elision into a loud failure), the array/`HashDict`/`HashSet`/algorithm
    oracle suites, and a perf guard pinning the cross-module firewall. Issue #175
    (under #136); follows #138 (inline `Array` access).

- **D132 Confine composed/partially-applied/CAF closures by local reduction (the
  simplify pass).** A point-free value built from `>>`/`|>`/`identity`/`const` and
  partial application — especially one bound at a top-level value (a *constant
  applicative form*, e.g. `let transform = (fun x -> x + 1) >> shift 3`) — otherwise
  compiles to reference-counted heap closures called through the first-class
  `apply_n` path. Worse, a CAF is **not memoized** (every reference re-forces its
  static closure), so one referenced in a loop body is *rebuilt* per iteration: the
  `fold_pipeline` workload allocated two `>>` closures and one `shift` partial
  application per element. Escape analysis (D127) cannot help — the closure escapes
  its CAF's definition. A new Core pass (`fai-core/src/simplify.rs`, the
  `simplified` query) contracts these redexes before reference counting, so escape
  analysis and fusion then see ordinary direct code.
  - **Placement.** Layered `core_inlined → simplified → helper_inlined → fuse_def →
    rc`: the small same-file helpers a reduced composition leaves (e.g. a
    now-saturated `shift` call) are folded by helper inlining, and a pipeline whose
    element function is thereby reduced to arithmetic is then deforested into a
    register loop by fusion (D128). So `fold_pipeline`'s `transform x` becomes
    `((x + 1) * 2) + 3`, the fold becomes a raw-`i64` loop, and `transform` is
    dead-code-eliminated.
  - **Behavior-preserving rewrites**, to a fixpoint within each definition
    (a defensive step cap keeps the query total): **CAF inlining** (a
    saturated-or-over application of a same-file, non-recursive, nullary, small value
    binding splices that binding's body in head position, relocating its lifted
    lambdas into the caller with freshened local *and* function ids);
    **combinator reduction** by the resolved `Prelude` identities (`(f >> g) x →
    g (f x)`, `x |> f → f x`, `identity x → x`,
    `const a b → (let saved = a in let _ = b in saved)`);
    **application flattening** (`App(App(h, xs), ys) → App(h, xs ++ ys)`, collapsing a
    curried partial application into a saturated direct call); and **beta reduction**
    of an applied literal lambda (binding arguments to fresh locals, mapping captures
    to the supplied locals).
  - **Behavior-preserving.** Recognition is by **resolved identity** (a
    `combinator_defs` resolver reads only `Prelude`'s module header, never a body),
    so editing `>>`'s body never changes what reduces and a user-shadowed operator
    (a different id) is left alone — the cross-module firewall. The reordered
    operands of `>>`/`|>` must be **pure and total** (the shared reorder-safety
    check), so an unsafe composition stays a closure; `const` first saves
    its retained operand and then evaluates the discarded operand, preserving
    left-to-right effects and trap ordering before any surplus arguments. CAF inlining
    is **intra-file** (a body edit never crosses a module boundary). Combinator
    reduction is skipped inside the standard library, so its operators stay exercised by
    their own contracts. Reference counting re-runs afterward, so it re-derives all
    dup/drop on the reduced body.
  - **Validated** by per-rule Core tests, an IR assertion that the `fold_pipeline`
    shape reduces to pure arithmetic, the `closure_allocations()`/`pap_allocations()`
    counters showing **zero** per-element heap closure/partial-application cells, an
    end-to-end allocation-scaling test (the composed-CAF fold's total is independent
    of `n`), an event-log guard (a CAF body edit re-simplifies its caller but does
    not re-run recognition), and rc-soundness property tests over random `>>` chains.
    Closes the `fold_pipeline` Fai-vs-Rust gap (#130, carved from #103).
  - **Literal values also expand in value position**, including within std.
    A separate `constant_value_eligible` query admits monomorphic, nonrecursive
    literal/constructor trees up to the CAF size budget, including total scalar
    arithmetic and capture-free dictionary methods. It rejects unknown calls,
    trapping operations, effectful initializers, and generic representations.
    Eligible values retain exact types/bits and fresh local/function identities;
    the ordinary scalar-replacement and RC passes handle their use sites. An
    ineligible initializer's body edit cuts off at the eligibility result, while
    an eligible constant edit invalidates its same-file users. This removes
    repeated `apply_n` and Float boxes for literal globals such as time steps and
    exposes literal bucket divisors to native constant arithmetic.
  - **Known interface choices.** A bounded same-file factory summary exposes
    concrete interface constructions to projection reduction. The field index
    comes from the resolved interface layout, including the logical arrow type
    of an erased method slot. Projections and calls distribute through finite
    choices with fresh local identities, retaining receiver/argument order and
    branch-local captures. Non-escaping local aliases can lose their dictionary
    cell; escaping or unknown values keep it. Continuation duplication is capped
    per site and per definition, and captured resources keep a use at their
    original lifetime boundary. Generic interfaces and cross-file factories are
    conservative fallbacks. This changes local code shape, not the uniform ABI.
  - **Saturated immortal closures** use a guarded uniform-entry indirect call.
    Runtime kind, immortal state and arity are checked after evaluating operands;
    capturing, partial and over-applied cases keep `apply_n`. This retains
    the boxed calling convention and generic code sharing while avoiding the
    dispatcher for common noncapturing callbacks.
    A bounded loop may cache this guarded entry for one callback parameter proven
    unchanged at every back-edge and used at one application arity. A nonnull
    cached entry also proves callback duplication is a no-op. Concurrent loops
    use this same plan with an atomic header read; other dynamic concurrent
    applications keep the runtime path. Capturing, partial,
    over-applied or changing callbacks retain ordinary dispatch; argument and
    result conversions keep the same uniform ABI and effect order.
    A noncapturing, single-operation Int callback may keep once-used arguments
    tagged at that boundary. Checked addition/subtraction on the tags produce the
    tagged result directly, with the existing wrapping runtime operation handling
    boxed inputs or an out-of-immediate result. Direct scalar entries stay raw.
    An exact capture-free two-argument Int subtraction lambda is represented by
    a canonical immortal runtime closure with the same uniform ABI. Invariant
    callback evidence can identify it once and select inline tagged subtraction
    instead of an indirect call and argument spill. Full-width operands retain
    the ordinary consuming subtraction fallback; reversed, capturing and
    effectful functions keep their normal entries.
    A single-use `<= 0` predicate of the canonical subtraction can compare two
    immediate operands directly: their mathematical difference fits signed 64
    bits. Redundant argument duplicates are omitted only on that immediate path.
    Full-width operands still use exact wrapping subtraction and normal owned
    argument release. Other callbacks preserve their call and result conversion;
    a reused comparator result retains the ordinary value-producing path.
    Bounded local constructor/match reduction removes resource-free intermediate
    cells used only through their fields and tags. Field initializers stay strict
    and in source order. Small continuations may move into a bounded set of known
    constructor branches, freshening every copied binder. Generic/mismatched
    representation views, escaped cells and resource-bearing fields keep their
    ordinary allocation and ownership boundaries.
    A later ownership-level pass can remove a private fixed-shape container even
    when its fields own resources: field owners and projection acquisitions stay
    explicit, and the original parent release becomes reverse-order field drops.
    Same-tag, same-field-type constructor branches merge components through one
    continuation. Generated field owners are not candidates for data-cell reset.
    This local representation does not widen native Result return eligibility.
    Local reuse selection uses known field counts in a bounded search, retaining
    runtime storage-layout checks and avoiding new token retention across calls.
    Immediate destructuring of an optional tuple can expose one bounded layer
    of a small monomorphic same-file recursive helper. Inputs are resource-free
    and the body is effect-free. Separate expansion and continuation-copy budgets
    cap code growth; the residual recursive calls retain their shared entry.
    Ordinary tuples and other results retain their existing reuse/bounds boundary.
    A native tail loop can maintain an affine equality bound instead of repeating
    a subtraction: `(x - fixed) = counter` compares `x` with `fixed + counter`,
    and `(fixed - x) = counter` compares with `fixed - counter`. The fixed input
    and constant counter step must hold on every back-edge. Auxiliary values use
    wrapping arithmetic, so the equality is exact for all signed Int values.
    Facts are scoped to the loop, comparisons retain their order, and differing
    steps, invariants or representations keep the original computation.
    A raw positive-power-of-two remainder retains its dividend's SSA provenance
    for a following equality with zero. Divisibility uses a low-bit mask for
    positive and negative dividends alike, while nonzero comparisons and other
    uses retain the signed remainder. Divisor-zero faults keep their normal path.
    Exact scalar fixed-point detection also accepts descending unit counters and
    literal terminal bounds. The strict nonterminal comparison proves that a
    unit step cannot wrap before reaching the bound. Already-finished inputs keep
    their original counter; a shortcut still executes the original terminal
    branch at the exact bound. Effects and counter-dependent transitions remain
    barriers, and signed-zero cycles are not treated as fixed points.
    Small raw-Int value alternatives may use a native select when both arms are
    proven total and allocation-free. The condition is evaluated once, and the
    combined work is bounded. Calls, data projections, potential traps, unknown
    representations and larger bodies keep ordinary conditional evaluation.
    Current nonnegative bounds also allow raw power-of-two division/remainder to
    omit signed rounding bias. A possibly wrapping expression cannot inherit its
    operand's nonnegative bound, and unknown/negative inputs retain truncation
    toward zero. The ordinary branch, loop and call-fact scope rules apply.
    Raw Int multiplication by literal 3, 5 or 9 lowers through a shift and add,
    exposing native scaled-add instructions. Both operands are evaluated before
    rewriting the arithmetic; the low 64-bit result equals wrapping multiplication
    for every input. Float and uniform multiplication retain their own paths.
    Native Float ordering against a literal uses signed bit order for a
    nonnegative constant and reversed unsigned order for a negative constant.
    This preserves totalOrder, including NaN signs/payloads and signed zeros.
    Literal multiplication by 2.0 is exact doubling by addition, with a single
    evaluation of the operand and identical IEEE-754 exceptional values.
    Bounded scalar-only counted loops may advance directly to their invariant
    terminal bound after every changing Float parameter is bitwise unchanged by
    a transition. The unit increment is guarded below that bound and cannot wrap.
    All other carried state is invariant; transitions and internal branches must
    ignore the counter, and calls, allocation, effects or counter-dependent traps
    reject the proof. The original terminal branch runs normally, including its
    final counter value. This is exact fixed-point detection, not approximate
    numerical convergence; signed zeros and NaN payloads are compared as bits.

- **D133 Unboxed `Array Float` (raw inline `f64` slots, self-tagged, no
  monomorphization).** An `Array Float` used to store each element as a pointer to a
  separate heap `Float` cell (a uniform slot word), so a float-array program
  allocated one box per element, pointer-chased on read, and freed a cell per
  element on drop. Its elements are now **raw, inline `f64`s** in the buffer (the
  slot stride is already 8 bytes, so capacity/length/growth math is unchanged — only
  the *interpretation* of the slot changes). The array peer of the unboxed scalar
  `Float` (D113); an unboxed `Array Int` is unnecessary (a small `Int` is already an
  inline immediate, and a float is self-describing where an immediate is not — a
  reason this is Float-only).
  - **Self-tagging, not evidence or monomorphization.** A second runtime descriptor
    `FAI_FLOAT_ARRAY_DESC` keeps `kind = KIND_ARRAY` (so the "same type ⇒ same kind"
    invariant the structural equality/ordering walks rely on holds for an empty vs a
    non-empty float array alike) and carries a non-zero `scalar_bitmap` as a
    whole-array "raw `f64`" flag (the array analogue of a record's per-slot scalar
    bitmap). A buffer is born plain (`FAI_ARRAY_DESC`) and **upgraded on its first
    float `push`** — the generic runtime path detects the boxed-float value's
    `KIND_FLOAT` descriptor, concretely typed codegen stamps it directly — so
    *generic* construction (`Array.init`/`repeat`/`fromList`, compiled once at a type
    variable) builds a correctly-tagged raw float array with no evidence plumbing. An
    empty `Array Float` stays plain-tagged, which is harmless: no walker's element
    loop runs over it.
  - **Concrete access is the win; generic access is the ceiling.** Codegen reads the
    element representation from a wire-preserved standalone type — the get's *result*
    type and the set/push *value* type, never the operand's `App` element (the object
    cache projects an `App`'s argument away). A statically-`Float` `unsafeGet` reads
    the slot word *as* the `f64` bits (no box deref); `unsafeSet`/`push` store the raw
    bits in place (push self-tags the buffer), the hot path allocation-free (the cold
    shared/uniqueness-loss fallback re-boxes for the runtime). A **generic
    (type-variable/erased) element** cannot know the representation statically, so it
    branches on the array's (or pushed value's) runtime descriptor: a float array
    re-boxes on read and stores-raw + self-tags on write; any other array keeps the
    uniform-word path (a single hot, header-cache-line load + compare, so non-float
    generic access — the common `Array Int` combinator case — is not regressed). The
    re-box at the generic boundary is the permanent no-`#16` ceiling: generic
    float-array *traversal* (non-fused `sort`/`toList`/`append`/… and first-class
    folds) gains no per-element compute and adds transient allocation, but the memory
    win (no persistent per-element boxes, O(1)-leaf drop, contiguous `f64`s) holds for
    *all* `Array Float`, and concrete index loops + fused user pipelines are faster.
  - **Runtime.** `scan_push` treats a float array as a leaf; `fai_array_get`/
    `get_borrowed` re-box a raw slot; `fai_array_set`/`push` store raw bits (freeing
    the transient value box) and self-tag, copying raw slots (no per-element dup) on a
    shared copy and re-stamping a grown/copied buffer; `array_equal`/`array_compare`/
    the hash arm compare/hash by `f64` bits (`total_cmp`, like a boxed `Float` and a
    scalar float field). Arrays are excluded from the reset-reuse token mechanism and
    the pool always rewrites the descriptor, so no stale tag survives recycling.
  - **Cache.** A representation change to the emitted loads/stores may leave the
    rc'd-IR fingerprint untouched, so the `CODEGEN_CONFIG` stamp gains an
    `array-float-unboxed` token to invalidate stale boxed-element objects.
  - **Validated** by runtime unit tests (raw-slot get/set/push/drop/equal/compare/
    hash, the empty-array edge), codegen IR-shape tests (a float get is a slot load +
    bit-reinterpret with no box deref; float set/push store raw bits), `arrays` e2e
    tests (a concrete build/read allocates independently of length; the keystone
    generic-build-then-concrete-read consistency; structural eq/ordering and
    `Dict`/`HashDict` keys; leak-free), a float generate-and-run oracle proptest, and
    the `SpectralNorm` + new `FloatMatrixMultiply` algorithm benches. Issue #112
    (under #136); follows D113 (#72, unboxed scalar `Float`) and D129 (#138, inline
    `Array` access); recommended after #86 (record/tuple float scalarization).

- **D134 Relational bounds-check elimination for the recursive in-place sorts
  (result facts + coinductive length preservation).** D131 elides an access proven
  from a definition's own *entry* facts, but the recursive sorts — the hand-written
  `quicksort` and the std `Array.sort`'s median-of-three quicksort — index by
  parameters bounded only *relationally*: `hi <= len(a)` must thread through the
  recursion (needing the partition pivot's bound and that the threaded array keeps
  its length), and the length relation holds *through* the recursion, so it must be
  assumed to be proved. Three pieces close this, all behind the same `result_facts`
  query (wired but empty at D131) and a no-monomorphization, file-local design.
  - **Coinductive length preservation (`length_preservation`, `fai-rc/src/length.rs`).**
    A callee-directed **greatest fixpoint** (the peer of `borrow_signature`: a salsa
    cycle, started optimistic and demoted) over `(result-component, parameter)` pairs
    deciding `len(result.component) == len(param k)`. It runs on the fused,
    pre-tail-flattening body (self-recursion still an `App`), with `arraySet` the only
    length-preserving primitive, preservation through a call read from the callee's own
    signature, and a self-call using the in-progress assumption. It is the **sole
    source** of result length *equalities* (so `partition` returns a same-length array,
    `qsort` preserves its argument's length).
  - **Coupled entry↔result fixpoint (`module_bounds_facts`, `fai-rc/src/bounds_sig.rs`).**
    Entry facts and the numeric result facts (length *inequalities* like
    `Array.init`'s `len >= n`, and integer bounds like a pivot in `[0, hi)`) are
    mutually recursive, so one file-local fixpoint computes both: an outer loop grows
    the result facts monotonically (read off each definition's return paths) while an
    inner two-phase entry-fact fixpoint runs with the current result facts applied —
    **phase 1** propagates a fact across the call graph external-only (so a fact that
    arrives only once a *caller's* facts are known is seeded), **phase 2** is the
    coinductive narrowing (assume a fact to prove it preserved by the self-recurrence;
    widen from the second round to drop a genuine creeper). `entry_bounds`/
    `result_facts` are thin projections; `result_facts` merges the length equalities
    in. The coupling is internal to one query, so entry/result form no salsa cycle
    between themselves; the only (defensive) salsa cycle is the cross-file one a cyclic
    module-call graph would create.
  - **Engine extensions (`fai-core/src/bounds.rs`).** Two additions let the
    `hi - lo <= 1` base-case guard establish `lo <= hi - 2`: a **literal-constant
    guard** (a comparison against a non-zero literal becomes a `Zero`-relative edge
    offset) and **two-variable subtraction** (a `d = a - b` binding is recorded in a
    side-table and, when a guard bounds `d` against a constant, emitted as the implied
    difference edge). The core graph stays a two-term difference-constraint system, so
    the shortest-path soundness argument is unchanged.
  - **What elides.** `quicksort`'s `partition` (the `j`/`hi-1` scan, with `swap`
    inlined into it) and `checksum`; the std sort's `partitionRangeOrd` scan. The
    median-of-three `pivotToEnd`'s `mid = lo + (hi-lo)/2` access keeps its check — that
    midpoint needs integer-division and two-variable-addition reasoning beyond a
    difference-bound domain — but it is O(log n) (the median selection), not the
    O(n log n) scan, so the dominant cost is elided.
  - **Cache & wire.** The `CODEGEN_CONFIG` stamp gains a `result-bounds` token (the
    relational extension changes emitted code for the same reference-counted IR); the
    object-cache key already mixes in a definition's entry facts and its callees'
    result facts, and the wire bundle already ships both, so daemon and cached builds
    elide identically. Entry facts now carry a bounded cross-file dependency on a
    callee's result facts (e.g. `gen` → `Array.init`), which follows the call graph
    and is early-cutoff, so the cross-module firewall for independent modules holds.
  - **Validated** by engine unit tests (the literal-constant and two-variable-guard
    cases), `fai-rc` fact tests (length preservation of `swap`/`partition`/`qsort`;
    the coupled `qsort` `hi <= len(a)`, `partition` pivot, `Array.init` `len >= n`,
    `checksum` `n <= len(a)`; a no-drift convergence test), codegen IR-shape proofs
    (no per-element `ult` in `partition`/`checksum` and the median-of-three partition
    scan; an unprovable access still checks), the **shadow-check** soundness proptest
    extended to `Array.sort` (every elided check re-verified at run time over random
    arrays), and the array/algorithm oracle suites plus the firewall perf-guard.
    Issue #182 (under #136); follows D131 (#181, difference-bound BCE).

- **D135 Scalar replacement of fixed-shape float aggregates (SROA + multi-value
  returns; the register/return half of #86, complementing D113's in-cell `Float`
  slots).** A **fixed-shape float aggregate** (FFA) — a tuple of all-`Float`, or a
  *closed* record of all-`Float`, with 1..=8 fields — that does not escape is held
  as its scalar `f64` **components in registers** rather than a heap cell, and
  crosses a direct call boundary in registers: an FFA **parameter** occupies N
  consecutive `f64` registers (arguments past the argument registers spill to the
  stack, so a parameter is register-eligible up to all 8 fields on every target),
  and an FFA **result** is returned via a Cranelift multi-result signature **when
  it fits the target's float return-register budget** — a wider result is returned
  as the boxed scalar-slot cell instead, because a multi-value return must fit
  entirely in registers (unlike arguments, returns cannot spill). The cap is the
  host's default float return-register count — **AArch64 eight, x86-64 System V two,
  Windows x64 one** — a compile-time constant, since the compiler only ever targets
  the host (the JIT and the AOT object path both build for the host triple, which
  the object cache key already includes). So `Vec2`/`Mat2` vector-matrix algebra,
  `(Float, Float)`-returning helpers, and intermediate aggregates in numeric
  pipelines compute allocation-free, where D113 only unboxed a *scalar* `Float` and
  #114 (the in-cell slot layout) only stopped per-field boxing of a *heap-resident*
  aggregate.
  - **Private wide returns.** An x86-64 direct entry that already takes a spread
    aggregate parameter may return up to eight Float components through
    Cranelift's private `Tail` convention. The choice is signature-derived;
    scalar-only and uniform entries keep the default budget, preserving existing
    tail-loop eligibility. Native and first-class boundaries retain their C ABI
    wrappers. This removes the result box from three-component vector helpers
    without monomorphizing generic code or exposing a representation change.
  - **Type-directed, not escape analysis.** The representation is the exact analog
    of the scalar-`Float` rule (D113): an FFA is carried as its components and
    **materialized into the in-cell `f64`-slot layout on demand** wherever it
    crosses a *boxed boundary* — a field of a non-FFA cell, a closure capture, a
    uniform/`apply_n`/generic argument, a uniform-ABI return, a `=`/`compare`/`hash`
    operand. An FFA arriving **boxed** (a generic call result, a CAF, a boxed
    parameter/capture, a field of a larger cell) is exploded with field loads only
    where a spread boundary needs its components, and otherwise left boxed (the
    descriptor-aware reader handles its slots). No global escape pass is needed;
    soundness is the same "boxed where it crosses a uniform slot" boundary as D113,
    so the no-monomorphization ceiling holds (a generic/row-polymorphic/opaque
    position keeps the boxed cell — a tuple/record with a non-`Float` field, an open
    row, or a type variable is never an FFA).
    A generic producer may store a Float field boxed where a concrete producer
    stores raw bits. Projections, boxed-to-spread conversion, and first-class
    wrappers consult the actual descriptor unless local construction proves the
    layout. Field drops likewise distinguish raw slots from owned boxes, and
    structural comparison reads each operand's bitmap independently; hashing
    agrees across both layouts. Generic or opaque fields that may represent a
    Float use descriptor-aware comparison rather than uniform-slot inlining.
  - **ABI is signature-derived (the firewall).** A new `Repr::Spread(components)`
    extends the per-slot ABI representation (the groundwork #114 laid). A shared
    `definition_abi` query in `fai-core` derives each definition's calling convention from its
    *signature* (the SROA pass, reference counting, and code generation all consult
    it directly), so a caller's compiled object
    depends on a callee's signature, not its body. Spread is **register-ABI only**:
    a uniform entry (row-polymorphic / nullary, reached via `apply_n`) keeps the
    boxed cell, bridged by the first-class wrapper, which explodes boxed arguments
    and reassembles the spread result.
  - **SROA pass (`fai-rc`, on the A-normal-form body before reference counting).**
    Two new Core nodes — `Spread { components }` (the exploded components as a
    multi-value unit: a spread result tail, or a spread call argument) and
    `LetMany { locals, value, body }` (binding a spread-returning call's result
    components). The pass replaces an FFA construction with its component atoms, a
    projection with the component, a spread-returning call with a `LetMany`, and a
    spread-result tail with a `Spread`; it reassembles a cell at most **once per
    straight-line scope** (cache-one). A spread parameter's aggregate slot is a
    **borrowed anchor** that carries no runtime value (reference counting must not
    duplicate or drop it); its components are bound directly from the incoming
    registers, recorded in `LoweredDef::entry_spread_params`.
    Conditional values bound by a `let`, including nested short-circuit Boolean
    expressions, rewrite component projections in each branch too; no branch may
    retain a reference to an aggregate anchor whose cell was eliminated.
  - **Code generation.** Multi-value entry/return signatures (each parameter group
    keyed on the runtime arity, a spread expanded to its `f64` registers); the
    body's tail returns its components directly (an `if` returns from each branch,
    so no N-value merge is needed); spread call arguments are marshalled to
    registers; the first-class wrapper bridges `apply_n` ⇄ the spread entry. A
    `spread-aggregate` `CODEGEN_CONFIG` token retires stale cached objects.
  - **Loop-carried components.** A register entry that returns a spread aggregate
    can loop an exactly returned self-call by simultaneously rebinding the scalar
    parameters and aggregate component locals. The public/direct/first-class ABI
    is unchanged. Post-call work and caller-owned conversion temporaries retain
    ordinary calls; non-tail recursion does too. Closure allocation treats
    self-call arguments as escaping the current iteration. A locally created
    closure or partial application passed that way must survive reuse of the
    same stack slot. The interprocedural escape profile remains unchanged:
    a caller's frame outlives the whole loop. A frame-local callback used in
    a terminating branch or consumed before a back-edge therefore cannot
    disable loop lowering for the rest of the function.
    These loops preserve argument/effect order and avoid both recursive frames
    and aggregate cells. Broader boxed-result and nested-aggregate loop shapes
    remain deferred. Structural `=`/`compare`/`hash` on an FFA **reassembles**
    then calls the runtime (an inline component-wise compare is a follow-up).
    Nested FFAs (a record of records, e.g. a `Body` of two `Vec2`s) are not
    flattened. Per-#16, these are representation ceilings, not correctness gaps.
  - **Validated** by e2e allocation tests (a non-escaping `Vec2`/`Mat2`/`(Float,
    Float)` program allocates exactly as many cells as the equivalent scalar
    baseline — zero aggregate cells — on a target whose return-register budget fits
    the result, and is checked for correctness/leak-freedom where a narrower-budget
    target returns it boxed; an escaping aggregate still boxes; first-class spread
    closures via the wrapper are leak-free; a unit test pins the boxed-return
    reassembly directly, since it is reached only when the budget is below the
    result's width), the `algorithms` oracle suite (the `Array`-resident
    `NBody`/`Particles` float-record programs and the new register-resident `VecMat`
    vector/matrix benchmark run correctly on every target — a wide return boxes
    rather than overrunning the return registers), and the full
    backend-incremental/cache round-trip (the new IR nodes and ABI survive the wire
    form and the firewall). Issue #120 (the SROA + multi-value track of #86); D114
    delivered the in-cell-slot half and laid the `Repr`/`FnAbi` groundwork.

- **D136 Hoist a generic array's element-access self-tag out of the per-touch path
  (fixes a generic-traversal regression from D133).** Storing `Array Float`
  elements unboxed (D133) made every *generic* (type-variable element) array
  `get`/`set` branch on the array's runtime float self-tag — a descriptor load +
  compare deciding raw-`f64`-slot vs boxed word (`array_load_elem_generic`/
  `array_set_store_generic`). The standard `Array.sort`/`reverse`/… are compiled
  once at `Array 'a` (no monomorphization), so they paid that self-tag load on
  **every element touch** in their O(n log n) hot loops — where a *monomorphic*
  `Array Int` access (a hand-written quicksort) reads the slot directly with no
  self-tag. Measured on the `MergeSort` workload: the per-touch self-tag was the
  **whole** of a ~36% slowdown (≈866µs vs a ≈639µs floor with the self-tag
  removed), while the monomorphic quicksort was unaffected — the two diverged
  exactly along the generic-vs-monomorphic line.
  - **The tag is loop-invariant** within any body that re-tags no buffer: a
    descriptor word is rewritten **only** by a float `push`'s self-stamp, so a body
    that performs no `Array` allocation or `push` never changes one. Code generation
    therefore precomputes a generic array's `array_is_float` **once** — in the entry
    block (which dominates the whole body) for each generic array parameter, and at
    a `Join` (tail-loop) header for each loop-carried generic array parameter — and
    a generic element access reuses it instead of reloading the descriptor. The
    cache is keyed by the array's **pointer value**, not its local, so it hits
    through reference-counting aliases (a borrowed read keeps the parameter's own
    value, and an in-place `set` returns it unchanged) and is correct for any number
    of distinct arrays (each keyed by its own value); a value that misses (a freshly
    duplicated/copied array) falls back to the inline load. Dominance is automatic
    (the value is a parameter or loop block-parameter, computed where it dominates
    its uses), and the per-iteration loop value is one SSA block parameter, so the
    header computes it once for the whole loop.
  - **Soundness** rests only on "no buffer is re-tagged in this body": gated on the
    body containing no `Array` allocation/`push` (the existing `body_uses_array_alloc`
    predicate, the sole stamp sites). A body that *may* stamp keeps the conservative
    per-access load. The reused tag is the exact `array_is_float` of that value, so
    reuse is a pure common-subexpression — no representation assumption beyond tag
    stability.
  - **The float re-box arm is marked `cold`.** A generic array is far more often a
    boxed-element one than an (unboxed) float one, and the float arm holds an
    allocating `fai_box_float` call; laying it out of line keeps the call's clobbers
    off the hot boxed/immediate read path. This helps only *with* the hoist (once
    the per-access descriptor load is gone), the two together recovering the gap to
    ≈694µs (~77% of the regression).
  - **Residual (accepted ceiling).** The hoist removes the per-access *load*, but a
    generic access still *branches* on the (now loop-invariant) tag, and a
    duplicated/copied array value re-loads it; closing the last gap to the floor
    would need whole-loop specialization on the tag (two loop bodies), deferred as
    not worth the code-size/risk. A concrete (monomorphic) element never had a
    self-tag and is untouched.
  - **Cache.** A `array-tag-hoisted` `CODEGEN_CONFIG` token retires stale cached
    objects (the reference-counted IR fingerprint is unchanged — this is purely
    emitted-code).
  - **Validated** by codegen IR-shape tests (a generic two-read function emits
    exactly one self-tag `symbol_value`, with the re-box arm `cold`; a monomorphic
    `Array Int` emits none), the existing `arrays` e2e suite (generic/`Float`/boxed
    correctness + leak-free, in-place preserved, the constant-buffer-copy sort guard,
    the option-`Float`-not-mistaken-for-a-float-array guard), and the random sort /
    pipeline proptests and their bounds-check shadow checks. Issue #144 (under #136);
    follows D133 (`Array Float` unboxed) and D128 (inline array access).

- **D137 Generic foreign calls + a `foreign` declaration (extensible host side).**
  The host capabilities were a closed set: each of the seven host primitives
  (`Console`/`Clock`/`Random`/`FileSystem`/`Env`) was a dedicated `Prim` variant
  threaded through five synchronized tables (the resolver intrinsic allow-list, the
  type schemes, the `Prim` enum + `from_builtin`/`runtime_symbol`/`arity`, the JIT
  symbol registry, and the runtime implementations), so a new host meant editing
  the compiler. Since a capability already compiled as a generic out-of-line
  runtime call (the `Prim`-enum membership bought it nothing), the host side is now
  extensible too — the type side already was (effect rows track interface
  references, not a fixed enum).
  - **One generic Core node.** A new `ExprKind::Foreign { symbol, args }` names its
    native runtime symbol directly (an interned `Symbol`, which
    `Prim::runtime_symbol -> &'static str` cannot carry). It consumes its operands
    and returns an owned result like a primitive, but is a **host-effect barrier**
    (never reordered ahead of recursion, never fused across, never borrows). It
    serializes by symbol *name* across the run-worker wire and is part of the
    object-cache fingerprint; codegen routes it through the existing out-of-line
    path (the runtime-import cache rekeyed to an owned `String`). The seven host
    `Prim` variants are removed.
  - **A `foreign` declaration.** `foreign "native_symbol" name : Type` binds `name`
    to a native function with no Fai body. It is modeled as a definition whose
    synthesized entry is the un-wrapped eta-expansion `fn(p…) = Foreign{symbol, [p…]}`
    (arity = the type's arrow count), so a saturated call folds to a bare `Foreign`
    via the prim/foreign-wrapper inliner and a first-class reference compiles the
    entry closure — no new resolution, calling-convention, or codegen path. Its
    `DefInfo` points its `signature` and `binding` at the one foreign item, so the
    written type *is* its declared scheme. Rules: a `foreign` is **always
    module-private** (`public foreign` is **FAI2019** — a raw native function is
    exposed only through a capability interface), and its signature **must name a
    capability in its effect row** (**FAI5002**), closing the pure-laundering hole.
  - **Dogfood.** The seven hosts are now ordinary `foreign` declarations in
    `std/core/Prelude.fai`; the Rust name tables are deleted, leaving only the
    symbol→pointer registry (JIT) and the linked archive (AOT). `Prim.*` is no
    longer the path for host effects.
  - **Contract purity (amends D14).** The contract-purity check (`FAI6004`) is
    redefined off effect rows: an interface is a *capability* iff it declares an
    **effect-carrying method**, so a user-declared capability is rejected in a
    contract for free (the hardcoded host-name list is gone), while a plain pure
    interface stays usable.
  - **Extensible `Runtime` bundle (amends D53).** The default capability instances
    (`stdConsole`/…) and `defaultRuntime` are now `public`, so a program can compose
    them with its own (foreign-backed) capabilities into an extended record. The
    runtime root prefers a zero-arity `runtime` builder in the **entry file**,
    falling back to `defaultRuntime`. Before emission, the driver validates the
    builder's zero runtime arity and checks its value against `main`'s argument,
    with a `Unit` result; an invalid launcher is the located `FAI0007`. A
    row-polymorphic `main` uses a synthetic one-argument adapter supplying its
    closed offset evidence, derived by the same row matching as ordinary calls.
    AOT, JIT, and run bundles share the validation/elaboration. The instantiated
    main effect and the runtime initializer's actual effect choose scheduler
    mode, and both initialization and main then run inside the root task.
  - **Forward-target lambda linkage fix.** A definition that emits a separate
    token-taking reuse object *and* has a lifted lambda the reuse body reconstructs
    (a capturing capability-instance method built by a runtime builder is the
    natural trigger) now **exports** its `{base}__fn{i}` lambda symbols, which the
    reuse object imports — previously they were object-local, so the cross-object
    reference failed to link. The cache's codegen tag is bumped
    (`reuse-lambda-export`) so a warm cache cannot serve a pre-fix object.
  - **Marshalled user-FFI ABI.** A user (non-std) `foreign` uses a **marshalled**
    native ABI, not the raw Fai value ABI the built-in hosts use: each operand and
    the result are converted between the Fai value and a plain native type
    (`Int`/`Bool` ↔ `int64_t`, `Float` ↔ `double`, `String` argument ↔ a borrowed
    `(ptr, len)` pair, `String` result ↔ a `const char*` returned with its length
    through a trailing `int64_t* out_len` and copied into a fresh Fai `String` —
    input buffers remain alive until that copy finishes, so a result may borrow
    an input; other returned buffers remain foreign-owned; `Unit` is the empty
    value). Retained first-class entries carry the fully expanded declared
    argument/result types, including signature aliases, and partial applications
    use the same marshalling as direct calls. The driver and lowering share the
    declared source arity. A `marshalled` flag on `K::Foreign` (set at lowering from
    the declaration's origin) selects the ABI, carried in the wire form and the
    cache fingerprint; codegen emits the conversion glue (the `fai_marshal_*`
    runtime helpers). A foreign signature outside the marshallable subset is
    **FAI5003** (a type-level check, surfaced by `fai check`).
  - **Native linking.** A program's native dependencies are declared in a
    `fai.toml` (`[native]`: `library-dirs`/`libraries`/`objects`) at the workspace
    root — the first project-config file (breaks the single-`Main.fai` assumption,
    so `docs/CLI.md` documents it). **AOT** (`fai build`) threads the `-L`/`-l`
    flags and object files into the system linker. **JIT** (`fai run`) ships the
    resolved shared-library paths in the run bundle and the isolated worker
    `dlopen`s them (via `libloading`), installing a JIT symbol resolver that owns
    the handles for the run; objects are AOT-only. Contracts cannot call a foreign
    (its capability effect makes the contract impure), so the test worker loads
    nothing.
  - Issue #132. Builds on the type-level effect rows (D115).

Concurrency (tasks, channels, the M:N scheduler, biased reference counting):

- Child registration links a task to its parent before scheduling it.
  Each pruning pass retains live weak links and allows another batch of new
  children proportional to that live set. This bounds the total registration
  scan work linearly and keeps stale links bounded at fixed concurrency.
  Cancellation still collects all live children in order under the parent
  lock and acts on them after unlocking. A new child also checks for
  cancellation after registering to cover either ordering of the race.

- **D138 Biased reference counting (the foundation for sharing across tasks).**
  Perceus counts (D2) are non-atomic, which is unsound once a value is reachable
  from two tasks. Because Fai is pure, the *only* cross-task hazard on a shared
  value is its **count word** (the payload is immutable; in-place reuse fires only
  when uniquely owned), so the fix is confined to reference counting rather than the
  whole heap. Each count carries one of three states, distinguished by a single
  unsigned compare after masking inline metadata (`rc < IMMORTAL_RC`):
  - **single-threaded** — a plain non-atomic count, the default and the common path;
  - **shared** — a marker bit (`MT_FLAG = 1 << 39`) with the count in the low
    bits, manipulated atomically (relaxed increment; release decrement with an
    acquire fence on the last reference — the `Arc` discipline);
  - **immortal** (`≥ IMMORTAL_RC`) — a reference-counting no-op, so sharing a static
    across threads is race-free (and ThreadSanitizer-clean; previously immortals
    were still incremented).
  **Compact data headers** share this word without changing boxed/immediate
  values or Perceus ownership. The high 24 bits encode the compact marker, a
  four-bit field count, an eight-bit scalar bitmap, and an eleven-bit constructor
  tag; the low 40 bits carry count/state (`IMMORTAL_RC = 1 << 38`). Ordinary counts
  are guarded at 2^37 before reaching flags or metadata. Increment checks
  the shared bit before distinguishing immortal and local storage. Decrement
  subtracts directly when both state flags are clear, then tests the new count
  independently of the metadata. Shared operations keep their atomic ordering
  and final acquire fence. A fitting data cell's
  fields begin at byte 8, making a two-field cons/tuple 24 bytes. Larger shapes
  retain the existing descriptor/size/tag header and fields at byte 32. Metadata
  readers use atomic loads because count updates share the word. Structural
  equality/ordering/hash, projections, reuse and record update decode either form;
  a record update copies if changing its scalar bitmap changes the header size.
  Iterative destruction decodes compact metadata once for a child scan and once
  for reclaiming storage, avoiding repeated descriptor/shape classification.
  Child traversal order, shared counts and native-resource finalization remain
  governed by the same ownership protocol.
  Per-local data-shape bounds survive reference counting, cache fingerprints and
  wire erasure: maximum constructor tag, maximum field count and the union of
  possible scalar bits. Codegen uses these type-derived facts to prove a compact
  header and emit constant-offset reads. Generic nominal fields remain uniform;
  structural type-variable fields may be supplied in raw-Float slots. Unknown
  shapes retain runtime decoding, and cross-file function bodies remain behind
  the signature firewall.
  A bounded multi-array tail loop reuses entry layout predicates when every
  back-edge preserves its origin through aliases, set/put or unique-copy
  operations. Growth and unknown replacements retain per-iteration reads, and
  nested loops remain conservative. Only the scalar predicate is carried; no
  extra owner or delayed release is introduced. Single-buffer scans keep their
  shorter predicate lifetimes to avoid introducing hot scalar spills.
  Array slots used only for data inspection may borrow from a retained array.
  A bounded post-ownership proof checks each read against the array's lifetime;
  escaped slots, representation conversions and uncertain cases stay owned.
  The internal peek operation and removed balancing drops are checked by the
  ownership verifier, which tracks the parent required by each borrowed local.
  A value becomes shared via **`fai_mark_shared`**, which flips it and its reachable
  boxed subgraph iteratively, using the drop worklist. Spawned thunks and
  repeatably awaited results always use full publication. A channel send consumes
  its message, and the channel mutex transfers it to exactly one receiver or
  discard path. A compact root whose state is exactly one local owner can
  therefore move with its count unchanged. An inline `Bytes` or `String` buffer
  or boxed number can also move if it has one local owner and is the message
  itself or a direct field of the moved root. Each field needs its own check:
  a sender can retain aliases independently of its message. String views and
  nested graphs still publish transitively, as does a retained message. No
  shared object becomes local through this check, even at count one. Repeated
  transfers rescan at most fifteen direct fields. The acyclic heap bounds
  the walk; the spawn/channel
  hand-off is the happens-before edge that publishes the marks. Marking is the Lean-4
  model. A shared cell with an atomic count of 1 is still exclusively owned (no other
  task can hold a reference), so **in-place reuse/update still applies** to it via an
  atomic uniqueness check, and `fai_reuse` resets a recycled cell back to the
  single-threaded state. All runtime reference-count sites funnel through shared
  `rc_inc`/`rc_dec_is_dead` helpers, so the polymorphic and builtin paths count
  correctly regardless of a value's state. Every runtime count inspection,
  including marking and copy-on-write uniqueness checks, uses a **relaxed atomic
  load** before choosing the local/shared/immortal path. Reading the marker with
  a plain load would race with shared atomic updates. Plain stores remain only
  for thread-local counts, initialization before publication, and reconstruction
  after the final release/acquire. Focused Miri tests cover concurrent count churn,
  re-marking, copy-on-write, immortal values, and reuse followed by republication.
  **Gating:** this is keyed (at code
  generation) on whether a program uses concurrency at all — a program with no
  `Concurrency` in any reachable effect row keeps today's exact non-atomic inline
  reference counting, so single-threaded code and the benchmarks are unaffected (the
  inlined-codegen branch and the cache tag for it land with the capability; the
  runtime helpers carry the branch already, on the cold polymorphic path).
  **Shared host PRNG.** `Random.nextInt` retains its xorshift64* seed and sequence,
  but advances the process-global state with a compare/exchange loop. Each valid
  draw commits exactly one transition; a contender retries from the installed
  state. Relaxed ordering suffices because the state publishes no other memory.
  Nonpositive bounds still return zero without advancing. A forced simultaneous-
  read test compares the complete raw outputs and final state to the serial
  sequence, and one/four-worker benchmarks measure contention.

- **D139 An M:N green-thread scheduler runs a program's tasks.** A task is a
  **stackful coroutine** (`corosensei`) whose body runs compiled Fai code; a fixed
  pool of worker OS threads runs tasks from **lock-free Chase-Lev work-stealing
  deques** (`crossbeam-deque`), so a task can migrate between workers. Awaiting a
  task or a blocked channel send/recv **parks** the task — freeing its worker — and a
  completion or freed slot **wakes** it by re-queueing, so many tasks multiplex onto
  few threads and `await` never blocks a worker. Each task's coroutine sits behind a
  mutex held for the duration of a resume, so it can never run on two workers at
  once; a parked task is referenced only by the one object it waits on. The
  coroutine's yielder pointer is re-established in worker-thread-local storage after
  every suspend, which keeps suspension correct across migration. The coroutine is
  `!Send`, so it is wrapped in a `Send` newtype justified by the task stack holding
  only `Send` data (Fai values are plain words, the runtime is thread-safe). The
  pool starts **lazily** on first use, so a program that never spawns pays nothing.
  The **worker count** is the host's available parallelism — which on Linux already
  honors the process's cgroup CPU quota and scheduler affinity, so a containerized
  or pinned run scales to its CPU budget with no extra probing — overridable by
  `FAI_WORKERS` (a positive integer; `=1` forces sequential multiplexing); the
  parallel-speedup benchmark measures the scaling. Because these crates and an IO reactor cannot be linked by a single
  `$RUSTC`, the runtime is no longer dependency-free and its archive is built by a
  nested `cargo` (amends D54). The reasoning behind choosing general concurrency, a
  capability surface, structured (nursery) scope, the M:N scheduler, an IO reactor
  with a TCP capability, and proven crates over hand-rolled coroutine/deque code is
  recorded with the work that builds the language surface on this foundation.
  - **Thread-local reads across migration.** Task-context and yielder accessors
    are kept out of line and return the loaded pointer values, never TLS cell
    addresses. Otherwise LLVM can hoist a cell address out of an optimized I/O
    retry loop, retaining the old worker's context after a coroutine migrates.
    Cancellation could then be missed and structured shutdown hang. A forced
    two-thread migration test runs in both ordinary and optimized builds, and
    native HTTP checks exercise one-, two-, and four-worker pools.
  - **Nursery retention.** A nursery tracks a live-child count and its joining
    task, rather than retaining a history of task handles and their results.
    Registration precedes scheduling; completion releases the task's private
    result handle before decrementing the count. Public `Task` handles independently
    keep results alive for repeatable await. A child registering more work in the
    same nursery increments the count before it completes, so scope exit still
    joins that work while metadata stays bounded by active work.
  - **Fai handles.** A `Task 'a`/`Channel 'a`/`Nursery` value is a reference-counted
    Fai heap cell (`KIND_TASK`/`KIND_CHANNEL`/`KIND_NURSERY`) whose slot owns a raw
    `Arc` to scheduler state; the free path drops that `Arc`, and the handle's
    `Drop` releases any Fai values it still owns (a task's stored result, a
    channel's buffered values), so the whole path is leak-free. Channel capacities
    are decoded as uniform signed Ints (consuming any box), clamped to at least
    one before conversion, and capped at the platform's `usize` limit. The buffer
    grows lazily, so a large limit does not allocate storage up front. Channels are bounded
    MPMC with backpressure and an explicit close (`recv` yields `None` once closed
    and drained). Closing wakes both senders and receivers; pending and later
    sends drop their owned payload and return `Unit`, preserving the existing
    unit-returning API, while pre-close buffered values remain receivable. A
    repeated close is a no-op. `await` is memoized (the result is duplicated out,
    so a handle may be awaited again).
    Resource comparison uses the retained resource's identity, not a wrapper's
    allocation address. Equality, ordering, and hashing agree for scheduler,
    network, file, and TLS handles, including inside aggregates and containers.
    A contended channel operation owns a one-shot waiter registration, removed
    on every resumption (including cancellation and spurious wakes). The task
    stores the active bit and the queue holds the task directly. Notification
    and close claim that bit under the channel lock. A resumed task that wins
    the claim must remove itself under the same lock before re-registering.
    A detached notifier only schedules the task, so a delayed wake cannot
    clear a registration on another channel. Notifications
    skip inactive/cancelled registrations. Cancellation after a waiter has already
    been selected forwards any still-available value or slot to another waiter,
    so a departed task cannot consume the channel's only readiness notification.
  - **Capability surface.** `Concurrency` is a capability in the default `Runtime`:
    its interface (`scope`/`spawn`/`await`/`channel`/`send`/`recv`/`close`) and the
    native primitives + standard instance live in `Prelude`; the opaque
    `Task`/`Channel`/`Nursery` types live in a `Concurrency` module that depends on
    nothing (so `Prelude` re-exports and builds on them with no cycle). `scope` and
    `spawn` are **effect-polymorphic** — a method-local `'e` forwards the spawned or
    scoped body's own effect (`spawn : Nursery -> (Unit -> 'a / 'e) -> Task 'a /
    { Concurrency | 'e }`), so a function that spawns surfaces `Concurrency` without
    hiding what runs concurrently. The opaque handle types are single-constructor
    unions, so code generation never specializes their layout and drops them through
    the runtime (which frees the `Arc`).
  - **Execution gate (zero cost when unused).** Whether a program *uses* concurrency
    is a whole-program property — `Concurrency` is in `main`'s reachable effect row
    (merely holding the capability, which is in the default `Runtime`, does not
    count). When set, code generation switches to the thread-safe paths: inlined
    reference counting routes to the branchful runtime `fai_dup`/`fai_drop` (a value
    may be shared across tasks) and inlined `Array` allocation routes to the runtime
    allocator (the cached thread-local pool base would go stale across a task's
    worker migration). An append can still use a spare slot, and a set can
    overwrite a live slot, after an atomic header load proves a local count
    of one. Both regular and reserved appends take that guard in scheduled
    code. A shared count (even one remaining owner), growth or a failed
    index check uses the normal runtime operation. This preserves
    publication of new children and avoids any worker-local allocation state.
    `main` runs as the scheduler's **root task**
    (`fai_run_main_concurrent`, which `block_on`s it) so `scope`/`spawn`/`await` run
    inside a task. The flag rides the code-generation config — part of the
    `object_code` query key, the on-disk cache fingerprint, and the run-bundle wire
    form — so a single-threaded program keeps the fully inlined fast paths byte for
    byte (the common case pays nothing) and the two modes cache separately. Making
    the *inlined* reference counting itself branch per-object (so a concurrent
    program keeps inline RC rather than calling out) is a future refinement.

- **D140 A blocking-work thread pool keeps blocking host calls off the workers.**
  A host operation that blocks the OS thread (file I/O; later, DNS resolution) must
  not run on a scheduler worker, or it would stall every task multiplexed onto it.
  The runtime grows a separate pool of OS threads (lazily — a new thread only when
  every existing one is busy, up to a cap, `FAI_BLOCKING_THREADS`, default 512), and
  `run_blocking` offloads a closure to it while the calling task **parks**, waking
  the task (`schedule`) when the work completes. The offloaded closure yields a plain
  Rust value, so no Fai heap allocation happens off-worker — the parked task builds
  the Fai values back on its own worker after it resumes, which sidesteps any
  cross-thread allocator/reference-count question. `FileSystem.readFile`/`writeFile`
  use it **when called inside a task** and run inline otherwise (a program without
  concurrency has no scheduler to park on), dispatched on whether the caller is a
  worker. The pool wake may race ahead of the park; that is safe, because the task is
  queued exactly once and resumes only after it yields (its coroutine lock serializes
  the resume against the running worker).
- **D141 A built-in `Bytes` type — an immutable binary byte buffer.** Network (and
  future binary) payloads need a byte sequence distinct from the UTF-8 `String`.
  `Bytes` is its own built-in `Con` (global, no import), **not** `Array Byte`:
  modeling it as an array would force introducing a `Byte` scalar type (its own
  representation, literals, arithmetic, `Int` conversions) and a packed array
  representation — large scope for no gain, and against the existing choice not to
  pack element-typed arrays. `String` is the precedent (a distinct buffer type, not
  `Array Char`). At runtime `Bytes` reuses the inline `String` buffer layout (length
  then inline bytes) but carries a **distinct kind** (`KIND_BYTES`), so a binary
  buffer is never treated as a UTF-8 `String` and the two never compare equal in a
  generic position; equality/ordering/hash compare it by byte content. It has no
  borrowing-slice form (slicing copies). Its elements are bytes exposed to Fai as
  `Int`s (0–255); the `Bytes` std module wraps byte-oriented `Prim.bytes*` intrinsics
  (`length`/`get`/`unsafeGet`, `concat`, `slice`, `fromList`/`toList`,
  `fromString`/`toString`). The runtime primitives stay simple (they return
  `Int`/`Bool`/`Bytes`/`List`/`String`); the `Option` results (`get`, `toString`) are
  built in Fai, so the niche `Option` representation is unaffected. Conversions copy:
  `fromString` always succeeds; `toString` is guarded by a UTF-8 check (so invalid
  bytes can never masquerade as a `String`).

- **D142 A readiness-based network reactor and the `Net` (TCP/UDP) capability.** The
  host network surface is built on a **readiness** I/O model (a single reactor
  thread running `mio`'s Poll — epoll/kqueue/IOCP) rather than a completion/callback
  loop, because it fits the M:N work-stealing scheduler: worker threads register
  their own sockets (the registry is `Send + Sync`) and perform the read/write
  syscalls themselves, and the reactor only reports "this socket is readable/
  writable" and wakes the waiting tasks. So the worker that owns a task does its I/O
  and only readiness wakeups cross to the reactor thread — no socket data or
  operation is marshalled between threads (the decisive reason **`mio` was chosen
  over `libuv`**: libuv's single-loop, handle-affine, callback model would funnel
  every operation through the loop thread and marshal buffers across threads, a poor
  fit for work-stealing, and would add a C/cmake/libclang toolchain dependency for
  capabilities — DNS, file I/O — the blocking pool already covers). A per-direction
  readiness latch closes the lost-wake race (a readiness edge that arrives between a
  failed syscall and the park is recorded, so the task retries rather than parking
  forever). The direction lock spans the syscall and waiter registration. A
  `WouldBlock` result invalidates a previously delivered latch before registering,
  avoiding a redundant immediate retry; a new delivery cannot acquire the lock
  until registration is complete. Successful probes and other errors preserve
  the latch. Each direction stores its first waiter inline and queues additional
  simultaneous operations in registration order. A task owns one coroutine and
  cannot enter its next wait until the previous cleanup has returned. Its live
  task identity therefore distinguishes its entry without a second allocation.
  Readiness wakes the whole group to retry its syscalls. A resumed
  operation removes its own registration on cancellation or a spurious wake and
  never clears a newer latched edge. Read and write queues are independent, and
  close/error notifications wake the affected operations. The reactor starts
  lazily on first use. **`Net` is a capability** in the
  default `Runtime` — TCP `listen`/`localPort`/`accept`/`connect`/`send`/`recv`/
  `close` and connectionless UDP `udpBind`/`udpLocalPort`/`udpSend`/`udpRecv`/
  `udpClose` (each datagram addressed by host/port, `udpRecv` reporting the sender as
  a `(Bytes * String * Int)` tuple) — surfaced exactly like `Concurrency`: the
  interface, foreign primitives, and standard instance live in `Prelude`; the opaque
  `Listener`/`Connection`/`UdpSocket` types live in a dependency-free `Net` module
  that `Prelude` re-exports. Payloads are `Bytes`; fallible operations return
  `Result _ String` (built by the runtime, the standard two-cell representation).
  TCP/UDP port arguments are decoded as full signed Ints and checked in 0..65535
  before narrowing or doing network work. Bind/listen retain ephemeral port zero.
  A successfully registered socket immediately has a lifetime owner, including
  while a non-blocking connection is still pending. Failure or cancellation drops
  that owner and removes the reactor's source-table entry; successful completion
  transfers the same owner into the connection handle.
  TCP connect preserves the full resolver result and attempts addresses in order,
  closing each failed candidate before the next. Task cancellation is checked
  before resolution and between attempts; all failures return the final error
  (an empty result returns "no address for host"). HTTP inherits this behavior
  through its Net capability for both one-shot and pooled connections.
  Each operation runs on its task and parks on the reactor at every would-block; a
  hostname (in `connect`/`udpSend`) is resolved on the blocking pool (D140) while an
  IP literal is parsed inline (no park). The whole-program **execution gate** (D139) triggers on
  `Concurrency` **or** `Net`, since a networking program must run `main` as the
  scheduler root task so its socket operations can park — so a `Net` program runs on
  the scheduler (and pays the biased-RC cost) just as a concurrent one does;
  decoupling scheduler-execution from atomic reference counting for a `Net`-only,
  spawn-free program is a possible future refinement.

- **D143 An `Async` combinator library — ergonomic concurrency over the structured
  primitives.** The low-level `Concurrency` capability (D139) exposes
  `scope`/`spawn`/`await` and channels, which are powerful but verbose used
  directly — a nursery threaded through, a per-task `spawn`, a matching `await`.
  `std/concurrency/Async.fai` adds a high-level layer — `parallel`/`parallel2`/`parallel3`,
  `mapConcurrent`/`iterConcurrent`, and the channel helpers
  `collect`/`sendAll`/`produceList`/`pipe` — so the common fan-out, concurrent-map,
  and producer/consumer patterns are a single call. It is **pure Fai over the
  existing primitives** (no compiler or runtime change): each combinator takes the
  `Concurrency` capability as its first argument and opens its own structured
  `scope`, spawning every task and *then* awaiting them (the two-phase split is what
  makes the work run concurrently rather than serialize), so the structured guarantee
  is preserved — no task outlives the call — and the effect row still surfaces
  `Concurrency` (forwarding the supplied work's own effect through `'e`).
  `pipe` cancels its producer and closes the shared channel as soon as the
  consumer returns, before joining, so a finite producer cannot remain parked
  on a full channel after an early-returning consumer has finished.
  - **Direct style, not a monad.** Fai's concurrency is direct-style: a deferred unit
    of work is an ordinary thunk `Unit -> 'a`, `await` returns `'a`, and a blocking
    host call parks transparently (D139/D140). So the reason F#/.NET needs a cold
    `Async<'T>` value and `async { let! … }` computation-expression sugar — an explicit
    continuation to sequence — does not apply here. `Async` is therefore an ordinary
    library of functions over thunks, **not** a new type or block syntax, which keeps
    the small, regular grammar. The one residual difference from an ambient-runtime
    async is the explicit `Concurrency` argument; that is the capability model (a
    function's reach stays visible in its type), reduced to one occurrence per
    high-level call.
  - **No contracts; tested end-to-end.** A contract may not reference a capability
    (FAI6004), and every combinator requires the `Concurrency` capability, so they
    carry no `example`/`forall`. The std example-coverage guard is widened to exempt
    any public function whose signature names a capability type (keyed off the same
    rule as FAI6004: an interface that carries an effect is a capability). The library
    is covered instead by end-to-end tests that JIT-run real programs and assert
    deterministic results and a leak-free exit.
  - **Cancellation-dependent combinators deferred.** `race`/`choice`/`timeout` (and
    cancel-siblings-on-error) are **not** provided: there is no task cancellation, and
    `scope` joins every child unconditionally, so a race would return the winner yet
    still block on the loser running to completion. These need a cooperative
  cancellation primitive in the runtime (a nursery cancel plus a cancel check at the
  park points), noted as future work.

- **D144 Effect-kinded parameters on user data types (extends D118).** A `type`/alias
  parameter used only in effect position (an arrow's `/ 'e` tail, or the effect slot
  of another type/interface it is applied to) is now an **effect** parameter — the
  same rule interfaces already used (D118), generalized from `interface` to `type`.
  This lets a plain data type *store an effectful suspension in its type* — the basis
  for the lazy `Stream` (D145), and for any deferred-effect value (a thunk, a parser
  combinator) that previously had to be smuggled through an interface existential.
  Without it the effect annotation inside a constructor field decoupled from the type
  parameter and **laundered to pure** (the field's `/ 'e` and the type's `'e` were
  unrelated variables), which is unsound; this closes that gap.
  - **Kind inference is a per-file monotone fixpoint.** Classifying a parameter as
    type- vs effect-kinded must handle recursion: in `type Stream 'a 'e = MkStream
    (Unit -> Step 'a 'e / 'e)` the recursive `Stream 'a 'e` makes `'e` *look*
    type-used, but the `/ 'e` tail is an unambiguous effect anchor. So every type in
    a file is classified together by a fixpoint that routes a recursive reference's
    arguments by the referenced type's *current* kinds, and **defers** an immediate
    variable in a not-yet-settled slot rather than counting it as a type use. This
    classifies **mutually-recursive** types that both thread an effect (`Stream`
    references `Step` and vice versa) correctly. A cross-file type cycle breaks
    conservatively (every parameter a type).
  - **Reuses the rest of the machinery.** The constructor scheme seeds an effect
    parameter as an effect-row variable shared with its fields' arrows (so projecting
    a field yields the scrutinee's effect, not a fresh one), and a use lowers the
    effect argument to the same `Ty::EffectArg` interfaces produce. Unification, deep
    subsumption (covariant under an effect argument), instantiation, pattern
    projection, generalization, and the whole back end (effects are erased, D118) are
    unchanged — they were already generic over `Ty::EffectArg`. An **alias** that
    threads an effect parameter (the `Prelude` re-export `type Stream 'a 'e =
    Stream.Stream 'a 'e`) substitutes effect rows in expansion, not just types.
  - **Diagnostics.** A parameter used as *both* a type and an effect is `FAI3019`
    (generalized from interfaces); a wrong-kind argument is `FAI3020`. The change is
    purely additive — a parameter flips to effect-kinded only when used *solely* in
    effect position, so no existing type is reclassified.

- **D145 A lazy `Stream` and progressive file/stdio I/O.** A `Stream 'a 'e` is the
  composable abstraction for streaming data — generated sequences and progressive
  file/stdio reading — without materializing it. It is a **pure data type** (an
  effect-carrying ADT, D144), not an interface or a channel: `type Stream 'a 'e =
  MkStream (Unit -> Step 'a 'e / 'e) | Materialized (List 'a)` with
  `Step = Done | Yield 'a (Stream 'a 'e) |
  Fail String`. A suspension yields one step when forced; the effect rides inside it,
  so **building** a stream is pure and only **consuming** it (forcing steps) performs
  `'e`. This fits a strict, pure language: it is the strict-ML `Seq` shape with an
  effect row, so it needs no laziness primitive beyond the explicit thunk.
  - **Available elements.** Empty streams hold the empty list. `fromList` retains
    the original immutable list; `singleton` and `cons` on materialized tails
    build ordinary lists. `toList` can transfer that list directly, including
    a shared suffix after a pull. A suspended tail stays deferred; only its
    consumer can run effects or observe failure. HTTP uses the same operations
    for buffered request chunks and single-buffer bodies.
    A fold can consume a materialized suffix through `List.foldl`, including
    after a suspended prefix. Mapping and filtering keep the remaining list
    in the result suspension and inspect it on demand. Rejected elements
    advance a tail-recursive list cursor with no intermediate stream step.
    Filtering stops at the first accepted item on each pull. A suspended
    source still runs only when pulled and propagates the first failure.
  - **API shape.** `Stream` is **fully opaque** (its constructors, the
    `Step` observation type, and the `next` step function are all internal, so the
    representation stays swappable) — consumption is through the terminal consumers
    (`fold` is universal, so no public eliminator is needed; a public `Step` would
    also be unexampleable, since it carries a function-bearing `Stream`). A
    construction kit (`empty`/`cons`/`defer`/`failed`/`unfold`) builds custom sources;
    producers (`fromList`/`range`/`iterate`/…), transformers (`map`/`filter`/`take`/
    `flatMap`/`zip`/`scan`/…), and consumers (`fold`/`toList`/`forEach`/…) round it
    out. Transformers are **pure** (`Stream → Stream`) and thread `Fail` through
    unchanged; terminal consumers return **`Result _ String`**, short-circuiting to
    `Err` on the first `Fail`. Consumers loop self-tail-recursively, so consumption is
    constant-stack and constant-memory (consumed nodes are freed by reference
    counting).
    `iterate f seed` suspends `f seed` in the tail itself: construction and the
    first pull never invoke `f`, and each later pull invokes it once. Taking `n`
    elements therefore makes `max(0, n - 1)` successor calls, with no look-ahead
    effect or trap from a dropped tail. The deferred tail retains the same effect
    parameter and is released normally by reference counting.
  - **Errors as values (not traps).** Fai library code cannot abort with a message
    (only the runtime can, and only with fixed messages), and every host I/O op
    already threads errors as values — so a mid-stream failure is the structural
    `Fail`, surfaced by consumers as `Err`. I/O sources are **lazy**: `fileLines`/
    `ofReader`/`fileBytes` are pure to build, the file opens on first consumption, and
    both open and read errors become `Fail`. The handle closes when the stream value
    is dropped (reference counting) — full, partial, or zero consumption all release
    it promptly, with no `bracket`.
  - **The progressive I/O primitives.** `FileSystem` gains `openRead`/`openWrite`/
    `openAppend` (returning opaque `Reader`/`Writer` handles, declared in `std/io/Io.fai`
    like the `Net` handles), chunked `readChunk` (an empty `Bytes` is EOF) and
    `writeChunk`, and `closeReader`/`closeWriter` (the latter flushes). `Console` gains
    `write` (stdout, no newline), `writeError` (stderr), and `readLine` (stdin, an
    `(Int * String)` status pair the standard instance wraps into `Result (Option
    String) String`). Each blocking call runs on the blocking pool inside a task (the
    task parks) and inline otherwise — the same dispatch `readFile` uses (D140), so
    streaming I/O is transparently async on the scheduler with no awaitable type
    (direct style, D143). A new `KIND_FILE` handle cell owns the `Arc` to the OS-side
    `BufReader`/`BufWriter`, released (closing the file) by `free_obj` when the cell
    dies, mirroring `Net` (D142). `decodeUtf8Lines` turns a byte stream into UTF-8
    lines, buffering across chunk boundaries so a multi-byte character split between
    chunks decodes whole.
  - **Single-consumer, not deforested.** A stream is consumed linearly (each step
    forced once; re-forcing an effectful node would repeat its effect). Concurrent
    fan-out uses `Async`/channels (a `fromChannel`/`toChannel` bridge is future work).
    The List/Array deforestation pass does not apply (a different mechanism); a stream
    wins by *not materializing* and constant memory, not by zero-alloc-per-element.

- **D146 A NodaTime-style date & time library (`std/datetime/`).** A set of distinct
  value types in the ML/NodaTime tradition, each its own module with the type name
  re-exported by `Prelude`: `Instant` (a UTC timeline point), `Duration` (a fixed
  elapsed length), `LocalDate`/`LocalTime`/`LocalDateTime` (calendar values with no
  zone), `Offset` (a fixed UTC offset), `OffsetDateTime` (a local date-time pinned by
  an offset), `Period` (a calendar-aware length), and the `DayOfWeek`/`Month` enums.
  Operations are subject-last so they pipe (`date |> LocalDate.plusDays 3`),
  mirroring `List.map`/`Dict.insert`.
  - **Nanosecond precision, two-field representation.** `Instant` and `Duration` are a
    whole-day count plus a nanosecond-of-day in `[0, 86_400_000_000_000)`; `LocalDate`
    is an epoch-day count; `LocalTime` a nanosecond-of-day; `LocalDateTime` the two
    counts; `Offset` whole seconds. A single `i64` of nanoseconds would cap the
    calendar at ~1678–2262, so the split keeps the range vast while arithmetic stays
    exact integer work. The calendar uses the standard civil↔days conversion (Howard
    Hinnant's algorithm), first splitting eras with floor division before adding
    epoch/January offsets to bounded remainders. Its inner divisions then use
    non-negative operands. Weekdays reduce modulo seven before adding their offset.
    A shared `Int.floorDiv`/`Int.floorMod` (also
    added) handles the genuinely-signed normalization of nanosecond-of-day and offset.
    Time-unit additions split whole days and bounded remainders before multiplying,
    and LocalTime reduces offsets modulo a day before addition. Duration scaling
    computes a fractional quotient/remainder in at most five radix-32768 steps;
    each partial product fits Int while the final whole-day field follows Int's
    wrapping policy if out of range. Period time components use these safe additions
    individually rather than summing overflowing nanosecond products. Wide-integer
    oracle properties pin canonical remainders, signed carries, and final overflow.
  - **Opaque, validated value types.** Every type is `opaque` with a module-private
    constructor; smart constructors validate and return `Option` (`LocalDate.of`,
    `LocalTime.of`, `Offset.ofHours`), so an out-of-range date/time is unrepresentable.
    Structural `=`/`<`/`compare` still work across files (opacity permits structural
    comparison), and the components are laid out chronologically so the built-in order
    is the chronological one; each type also offers explicit `compare`/`isBefore`/…
    `Period.between` computes in the requested direction and in the same order as
    `addToDate`: maximal whole years without passing the target, apply/clamp,
    maximal months from that intermediate date, apply/clamp, then residual days.
    Forward differences cannot simply be negated because month-end clamping is
    not reversible; the add-back law is verified across a bounded proleptic
    Gregorian domain as well as explicit leap-day and month-end boundaries.
    Offset bounds are checked on the original signed input before multiplication
    or absolute value. `ofHoursMinutes` requires hours in -18..18, minutes in
    -59..59, matching signs for nonzero components, and a total within ±18h. The
    ISO offset parser accepts only exact-width unsigned ASCII digits and rejects
    minute/second fields outside 00..59, rather than normalizing malformed input.
  - **ISO-8601 everywhere + a custom pattern engine.** Each type renders and reads its
    canonical ISO form (`toString`/`parse`, pure). `DateTimeFormat` adds a custom
    pattern mini-language over `LocalDateTime` (`yyyy`/`yy`, `M`…`MMMM`, `dd`/`d`,
    `HH`/`hh`, `mm`, `ss`, `fff`/`ffffff`/`fffffffff`, `tt`, `EEE`/`EEEE`, and quoted
    literals): a tokenizer feeds a format emitter and an inverse parse consumer.
    Parsing tracks supplied fields separately from defaults, requires exact padded
    widths (one-letter numeric forms allow one or two digits), validates the
    12-hour range before conversion, and checks the weekday against the built date.
    Duplicate fields must agree, including mixed numeric/named month and 12-/24-hour
    representations. Fractional fields use their exact one-to-nine digit width;
    unsupported widths and unterminated quoted literals fail. Missing fields use
    the epoch date/midnight template; a 12-hour value without a marker is AM, and
    a lone PM marker chooses noon.
  - **Offset-based; IANA time zones deferred.** The library is pure except
    `Instant.now`/`OffsetDateTime.now`, which take the `Clock` capability. To read
    *local* wall-clock time (not just UTC) the `Clock` interface gains
    `localOffset : Unit -> Int / { Clock }` — the system UTC offset in seconds — backed
    by `fai_clock_local_offset`. Platform-correct `libc` bindings convert into
    caller-owned `tm` storage (`localtime_r` on Unix, `localtime_s` on Windows).
    Linux/macOS use `tm_gmtoff`; other targets compare owned local/UTC calendar
    fields, handling year boundaries without a mutating `timegm` call. Conversion
    failure yields zero. Concurrent calls never share calendar scratch storage;
    fixed-zone tests cover daylight-saving transitions and cross-year offsets.
    Full IANA `DateTimeZone`/`ZonedDateTime` with daylight-saving rules
    is **deferred**: it needs an embedded, periodically-updated tz database; the
    offset-based model covers fixed-offset wall-clock use without that maintenance
    burden.
  - **Subfolder embedding.** The modules live under `std/datetime/`; the std-embedding
    build step and the std-scanning gates now recurse subdirectories and name each
    embedded module by its path relative to `std/` (e.g. `datetime/Instant.fai`).
    Module resolution is unchanged (it keys off the `module` header, not the path), and
    origin is loader metadata independent of the subfolder, so users still reach everything qualified
    (`Instant.now`) with no import.

- **D147 An `internal` visibility tier (same-origin visibility).** Visibility gains a
  middle tier between `public` and module-private: `public > internal > private`.
  `internal` exports a binding/type/interface across files **only within the same
  *origin***, where an origin is today the standard library vs. user code (explicit
  source metadata assigned by the loader) and becomes a package id when
  a Fai package system lands. The motivating problem is standard-library API hygiene:
  cooperating std modules could previously share a helper only by marking it `public`,
  which leaked it into the user-facing API (e.g. the `datetime` modules' raw
  `fromEpochDayAndNanoOfDay`/`fromNanoOfDay` constructors). `internal` lets std share
  such seams among its modules while hiding them from user programs.
  - **Same-origin rule, reused machinery.** A cross-file reference to an `internal`
    member is allowed iff `origin(referrer) == origin(definer)`. The value
    gate is in `walk_cross_file` (the referrer's origin is the resolver's existing
    `is_std` flag); cross-file *type*/*interface* resolution gates the same way in
    `fai-types`'s `lower.rs` (`lookup_type`/`lookup_interface`). A cross-origin
    `internal` reference is **`FAI2020`** (one code for value/constructor/type/
    interface, with an origin-accurate message). In user code there is a single
    origin, so `internal` is currently observably identical to `public` — a legal,
    forward-compatible no-op that gains teeth when packages arrive.
  - **Purely name-level; orthogonal to `opaque`.** Because resolution hides an
    `internal` *name* cross-origin, and the leak rule forbids a public surface from
    naming an `internal` type, cross-origin code can never name, hold, or infer a value
    of an `internal` type — so there is **no new types-layer (`FAI3xxx`) enforcement**,
    unlike `opaque` (which hides a *representation* and needs `FAI3018`). The two axes
    compose: `internal opaque type` is allowed and reuses the existing
    visibility-independent opaque machinery (the constructor/representation hiding,
    `FAI2018`/`FAI3018`); the cross-file gate checks **origin before opacity** (a
    cross-origin sibling sees `FAI2020`, a same-origin sibling sees the opaque
    `FAI2018`). `internal` is rejected on `foreign` (always module-private, **`FAI2019`**
    generalized) and on nested modules (which carry no visibility marker, like the
    absence of `public module`).
  - **Required signature + visibility monotonicity.** An `internal` binding requires an
    explicit signature, like `public` (**`FAI3003`**, generalized; its quick-fix moves
    the keyword to a new signature line). The leak check (**`FAI2015`**, generalized from
    "private type in a public signature") now enforces the full ordering: an exported
    surface may not name a type of lower rank — a `public` surface naming an `internal`
    or `private` type, or an `internal` surface naming a `private` type — and it resolves
    *cross-module* type references (a public std surface naming a same-origin `internal`
    type from another std file still leaks), flagging only types that are nameable here
    (a cross-origin type is the unresolved/`FAI2020` case, not a leak).
    The same reach check includes interfaces and named effect atoms, traverses
    declarations with their true nested-module scope, and resolves qualified
    same-file names locally. Effect-row diagnostics underline the individual
    atom, including whitespace-separated qualified names. Opaque representations
    remain hidden surfaces and may refer to private implementation types.
  - **Firewall kept public-only; tooling gets its own.** `module_interface` (the
    cross-module incremental firewall) stays **public-only**, so all existing
    early-cutoff guarantees and perf guards are untouched; `internal` value resolution
    rides the body-independent `module_defs`/`type_decls` queries it already used, so an
    `internal` edit invalidates dependents exactly like a `public` one and never a
    cross-origin importer. A new `module_internal_interface` query (the `Internal`-tier
    peer) feeds **origin-aware tooling** only: cross-module completion, the
    qualify-an-unbound-name code action, and `fai query api` offer/list `internal`
    members when the request shares the target's origin (for `fai query`, that means a
    user module's own `internal` members, never a std module's).
  - **Codegen/RC treat `internal` like `public` (conservatively).** `internal` is *not*
    a whole-module-private optimization assumption: borrow-signature entry-fact
    eligibility stays `private`-only (an `internal` member is callable from sibling
    same-origin modules, so its call sites are not all known here). The `jit_compile`
    image makes the entry file's exported API fetchable by name with `!= Private` (the
    entry file is one origin, so its `internal` bindings are as fetchable as `public`
    ones); the minimal AOT path stays main-only.
  - **Standard-library cleanup.** The first user is `LocalDateTime`: a zoneless local
    date-time has no meaningful public "epoch day", so its raw epoch-day/
    nanosecond-of-day storage bridge (`fromEpochDayAndNanoOfDay` and the `epochDay`/
    `nanoOfDay` accessors) — previously `public` only so the sibling date/time modules
    could convert representations — is now `internal`, and a clean `public epoch`
    replaces the idiom of `fromEpochDayAndNanoOfDay 0 0` (which a sample had reached
    for). `Instant` (epoch-relative) and `LocalTime` (nanosecond-of-day is a first-class
    concept) keep their decompositions public. A sweep of the other multi-module
    clusters (`Stream`/`Io`, `Concurrency`/`Async`, `Net`, `Dict`/`Set`/`HashDict`/
    `HashSet`) found no further leaks: they already encapsulate via opaque handle types
    and capabilities and use each other's intended public APIs. `samples/Visibility.fai`
    demonstrates the three tiers.

- **D148 Timers, cancellation, TLS, and an HTTP stack.** Added in dependency order
  on the existing scheduler/reactor and `Net`:
  - **Timer & cancellation (runtime).** The `mio` reactor gains a deadline min-heap
    and a `Waker`; `Clock.sleep` parks a task on it (or sleeps the thread when run
    inline, so a non-scheduler program still works). A sleep checks sticky
    cancellation before registering and after every wake, keeping its timer
    across unrelated wakes until the actual deadline. Each registration is
    removed on exit, and oversized durations use checked, representable intervals.
    Cancelled sleeps return Unit immediately, including later teardown sleeps.
    Task cancellation is
    **cooperative and sticky**: `cancel` sets a per-task flag and unparks the task;
    every park point (sockets, channels, the blocking pool, sleep, await/join)
    re-checks it and returns a cancellation `Err`, so the task unwinds and frees its
    resources by reference counting. It is **structured**: cancellation propagates
    down the task tree (a task spawned under a cancelled parent is cancelled too), so
    a `timeout`/`race` (in `Async`) or a server shutdown tears down the whole subtree
    while `scope` still joins. No exceptions: a task ends only by returning, so
    cancellation surfaces as a value, never a forced unwind (which would skip RC
    cleanup). Considered and rejected: trap-based forced termination (leaks the
    task's live handles/memory).
  - **TLS (native, thin).** A `Tls` capability wraps a **sans-I/O rustls** engine
    with the **ring** provider — chosen over reimplementing TLS in Fai (impossible to
    keep constant-time/side-channel-safe in a boxed, reference-counted language, and
    it would need native entropy/trust-store anyway) and over `aws-lc-rs` (adds a
    cmake/NASM build step; ring needs only the C toolchain the compiler already
    requires via blake3). The engine steps the handshake/record layer over in-memory
    buffers (`feedIncoming`/`takeOutgoing`/`readPlaintext`/`writePlaintext`), so Fai
    keeps **all** the networking — it drives the handshake and shuttles ciphertext
    over the existing async `Net`. A `KIND_TLS` handle owns the `rustls` connection;
    trust is the bundled `webpki-roots` plus an explicit `clientWithRoots` (no
    insecure "accept any cert" mode).
    Plaintext writes report the number of bytes accepted by the bounded rustls
    buffer (`Result Int String`), including zero when it is full. Callers drain
    outgoing ciphertext before retrying the remainder. Incoming ciphertext also
    reports its consumed prefix as `Result Int String`, preserving progress under
    receive backpressure. An empty feed marks transport EOF. Plaintext reads use
    `Result (Option Bytes) String`: None is pending, Some(empty) is authenticated
    close-notify, and truncation is an error after buffered bytes are drained.
    HTTP returns on close-notify without waiting for TCP EOF and never accepts
    raw EOF as a clean close-delimited TLS body. HTTP writes use 16 KiB
    slices and flush between them, preventing both a large-write `WriteZero`
    failure and quadratic copying of a whole unaccepted suffix.
  - **URL reference resolution.** Scheme and authority presence are independent:
    network-path references inherit the base scheme, relative paths merge with its
    directory, and empty paths inherit its query unless a replacement is present.
    `resolve` accepts an empty reference while standalone `parse` rejects an empty
    URL. Literal dot segments normalize without decoding percent escapes or
    collapsing repeated slashes. Authorities reject empty/malformed hosts and
    invalid decimal ports; bracketed host spelling is preserved for rendering.
    Parsing locates the first `?` and `#` in the original reference. Only a `?`
    before the fragment introduces a query; a present empty component remains
    `Some ""`. A validated authority carries its mandatory host directly until
    construction of the final component record, retaining the path's leading
    slash. The scheme, query and fragment are available at that construction.
    Single-byte delimiter search uses `memchr` because ASCII bytes never occur
    inside multibyte UTF-8 scalars. Non-ASCII inputs still convert the match
    position to a scalar index before slicing.
    HTTP removes IPv6 authority brackets at the socket/TLS handoff, shared by
    one-shot and pooled connections, while retaining them in the Host header.
  - TCP reads up to 4 KiB use bounded scratch storage in their coroutine frame,
    with a smaller frame for reads up to 256 bytes. Larger reads keep the heap
    path; returned Bytes never borrow scratch storage or expose unused bytes.
  - A single-worker scheduler drives network readiness and timers at its idle
    point. External scheduling interrupts the poll with its waker. A reactor
    initialized outside that mode keeps its dedicated thread; socket readiness
    locks and task ownership rules are unchanged.
    A blocking worker poll rechecks the injector after observing the installed
    reactor. The check and the submitter's notification use the same idle
    mutex. If submission enters first, the worker sees its queued work. If
    the worker enters first, the later submitter sees the waker. No scheduler
    lock is held during I/O. This covers publication before the first reactor
    initialization, when the external thread can only signal the condition
    variable.
    A bounded batch of task resumes also triggers a nonblocking poll, preventing
    a continuously runnable queue from starving sockets or expired timers.
    A successful nonempty TCP write records the socket registration token
    on a single worker for the remainder of the current turn. A following
    nonempty read on that socket can give already-runnable work a turn before
    probing, reducing failed reads in request/reply protocols. The worker moves
    its task reference to the global queue. No data buffer, readiness lock
    or waiter is held across this handoff. The hint is single-use and clears
    before every resume. A readiness poll is due on a voluntary handoff after
    sixteen resumes, or after 64 resumes unconditionally. Reads still probe
    before a readiness wait, and check cancellation after the handoff.
  - URL decoding returns an unescaped component directly. Shared strings remain
    immutable, and escaped/malformed input retains the existing byte decoder.
  - Request field scanning also collects framing, expectation and connection
    values, preserving their wire order. Their interpretation remains after
    complete head validation, so field and framing error precedence is unchanged.
  - Buffered HTTP messages render their computed length directly, preserving the
    field order of replacing Content-Length while avoiding a transient header list.
    Authored framing is still validated before the body is collected.
  - Bytes concatenation appends into a unique left buffer and grows geometrically,
    preserving shared inputs. Empty operands transfer the other value directly.
    A buffer whose atomic reference count returns to one can also append after
    acquiring earlier owners' release decrements. It stays atomically counted
    and contains no boxed children requiring publication. Immortal and aliased
    values never enter this path.
    This bounds repeated-prefix copying during HTTP body collection.
    Allocating paths check the complete output size and copy both inputs directly
    into the final buffer, without an intermediate native vector.
    Aliases and binary content retain their existing semantics.
    Spare Bytes growth stops below the independent-mapping boundary when the
    required complete allocation still fits there. After that boundary stop,
    growth resumes normal doubling sizes rather than propagating the truncated
    capacity. Actual large allocations retain their final-drop unmapping.
  - Text HTTP responses construct their Content-Type field directly rather than
    creating an empty collection and replacing that field. Their body, status,
    reason and public header behavior are unchanged.
    Internally assembled status lines validate their bounded status and variable
    reason directly, retaining the same wire bytes and error ordering without
    slicing and validating the fixed protocol text again.
  - String/Bytes conversion transfers unique inline storage and copies shared
    values or substring views. Byte-to-text validation remains explicit, and a
    transferred String receives the ASCII descriptor only when its bytes qualify.
  - `String.splitOnce` searches once and returns the prefix/suffix without a full
    split list. Coordinates remain Unicode-scalar based; an empty separator
    matches at the start. HTTP/URL helpers use it for nonempty delimiters.
    `Int.fromString` scans ASCII bytes, preserving optional-minus syntax and
    wrapping arithmetic without per-digit substrings or string comparisons.
    A private String byte reader borrows the visible UTF-8 window and returns
    -1 beyond either bound. The index is owned, including a possible uniform
    integer box. Decimal parsing applies the sign after wrapping accumulation.
    URL component encoding advances by byte, retaining an all-unreserved input
    and copying its initial ASCII run once before any escapes. Decoding keeps
    malformed escapes and the original spelling on invalid decoded UTF-8.
    URL scheme and date/time digit checks use the same reader.
    `Url.queryValue` and `Web.query` agree with the first matching entry of
    `Url.queryPairs`. Compare plain names in their original UTF-8 windows
    and decode escaped keys and selected values by component. Literal `&`
    and the first literal `=` delimit before decoding; missing keys, bare
    keys, empty names and repeated names retain distinct behavior.
  - Unchanged text transforms return an owned reference to their input. ASCII
    lowercase output and decimal integer formatting avoid native temporary
    Strings. Empty Bytes share immortal storage, and native drop plans retain
    the immortal-state guard for byte buffers.
  - Buffered Content-Length request bodies read at most 15 KiB per receive, bounded
    by their remaining length. Keeping transient buffers below the page-mapped
    allocation class reduces mapping churn while final large bodies retain their
    normal reclamation. No per-connection buffer is retained and streaming response
    reads are not enlarged.
    Header and framing-line reads resume delimiter search at the previous suffix,
    retaining three bytes for a header terminator and one for CRLF. Byte offsets
    survive buffer growth, preserving the first terminator and buffered surplus.
    The server's read result carries the parsed method, URL, headers, body
    chunks, close policy, receive buffer and unread offset in one record.
    The handler's request stream is assembled from those independent chunks
    after a successful read. Clean EOF between requests is distinct from a
    transport error, which retains its message even before the first byte.
    A concrete byte stream collector returns materialized lists directly
    and drains suspended inputs with the ordinary stream collector. Buffered
    sends measure only after collection succeeds; a single chunk already has
    a representable length, while sums retain checked addition.
    A server carries the unread byte offset alongside the immutable receive
    buffer between requests. Complete heads and buffered fixed-length bodies
    advance this offset without copying the next request. An incomplete head
    compacts its unread portion before appending; limits and delimiter overlap
    use that portion's length. The shared chunk decoder carries the same cursor
    across size lines, data, terminators and trailers. A fragmented line
    resumes at the last possible CRLF start after compaction. Hex digit spans
    parse in place with checked arithmetic. Other size lines retain UTF-8 and
    extension validation before numeric errors. Only the unread suffix passes
    to a pooled client on completion. Independent headers and body chunks reach
    the handler. Exhausting a buffer resets the offset and releases the input.
    The validated request line uses bounded ASCII delimiter searches. Known
    methods and protocol versions are recognized in place. Origin-form targets
    with one leading slash and no fragment use the same URL representation
    as `Url.parse`, preserving the distinction between absent and empty queries.
    All other targets use the general parser. Separator count still precedes
    version validation, which precedes target interpretation.
    Large native TCP receives fill their final Bytes allocation directly and
    compact a short result below one quarter capacity. A scoped owner frees the
    private buffer on failure. Full 15 KiB TCP receive allocations have a distinct
    Bytes descriptor. At final release, up to 64 can be recycled on the releasing
    thread (under 1 MiB of backing storage, charged to system bytes through thread
    exit). Reuse resets sharing and visible length. On Unix, `recv` initializes
    only the returned prefix of private stack or heap storage. The readiness
    lock and `mio` probe still cover each attempt. Other platforms initialize
    the full requested window once for `Read`. EOF, errors and cancellation
    expose no spare bytes. Other sizes, ordinary Bytes, retagged Strings and
    page mappings retain normal reclamation.
    `Net.sendMany` retains ordered chunks across bounded vectored writes. Linux
    batches up to 128 nonempty buffers to reduce split writes; other platforms
    keep 16. Managed plain HTTP uses it after buffering the complete body.
    TLS and arbitrary Transport values retain the contiguous send fallback.
    Scheduled TCP and UDP sends return a permanent compact `Ok ()` on
    success. Its sole field is immediate, so it owns no socket or buffer.
    Inline callers retain ordinary result storage. Errors keep their text.
    Unix vectored writes use per-call SIGPIPE suppression so a disconnected
    peer becomes an ordinary send error, including in native executables with
    default signal handling. Existing process signal handlers are untouched.
  - `Bytes.concatMany` checks the complete length and copies ordered chunks into
    one output allocation, transferring a sole nonempty chunk directly. HTTP
    buffering uses it after full stream consumption, preserving failure order.
    Buffered sending joins the rendered head and chunks directly after checking
    their total length, avoiding an intermediate flat body.
  - `Bytes.slice` borrows its buffer and owns both signed bounds. A clamped
    full range acquires a reference for the result. The consuming runtime
    entry can transfer its input directly. Partial ranges copy; boxed indices
    are released on both paths, and aliases keep their original contents.
  - Byte length, slicing, element access and UTF-8 validation borrow their immutable input.
    Reader helpers and invariant-buffer loops propagate the loan through ordinary
    borrow inference. Concatenation remains owned for transfer and reuse.
    Byte length and indexed access lower to native loads, including concurrent
    code. An unsigned bounds check rejects negative and oversized raw indices;
    uniform scalar arguments are consumed at conversion and results keep the
    ordinary raw-Int/boxed boundary rules.
  - Request header fields use byte-oriented token/value validation and ASCII
    whitespace trimming. Final strings use the existing byte-addressed String
    slicing primitive after whole-head UTF-8 validation. Accumulated fields are
    reversed once, preserving duplicate order and first-error precedence.
  - HTTP validation retains the exact ASCII token and field-value rules while
    avoiding per-byte membership lists and repeated buffer-length reads. A
    validated outgoing response head enters body framing without revalidation.
    Ordinary server responses classify their validated fields once per send,
    retaining protocol values in wire order. Connection policy, framing and
    rendering share that response-local result; no analysis is reused across
    requests. HEAD/bodyless field removal precedes framing interpretation as
    before, and buffered or chunked body evaluation retains its original order.
    Received headers retain validated UTF-8 text and field ranges rather than
    eagerly copying every name/value. A standard-library-private ordered
    text-pair primitive can own either those ranges or existing pair lists;
    its structural operations compare logical pair contents in order, independent
    of source text, whitespace, offsets and storage form. This preserves header
    equality/order/hash inside generic aggregates and associative containers.
    A validated, local, uniquely owned range array with a spare slot can become
    the table allocation. At most sixteen immediate offsets move one word to
    leave room for the text owner and a positive tagged slot count. Only the
    first two words may reference other objects, just as for separate storage.
    A zero immediate still identifies a list, and a pointer identifies a separate
    array. Published, aliased, full, empty and wider indexes keep their storage.
    Selective lookup copies only matching values and bulk enumeration copies
    all ranges directly. The native primitive handles storage and text operations;
    HTTP scanning, validation, metadata interpretation and framing remain in Fai.
    Whole-head UTF-8 validation precedes interpretation. Only the request-line
    prefix is copied for parsing; after field scanning, the uniquely owned head
    transfers into retained header text. Shared inputs copy as usual. Retained
    headers may keep normal buffer growth capacity rather than a tight copy.
    The field-value loop uses a generic bounded byte-class span. Names keep their
    token scan, and Fai checks the span's stopping byte for CRLF/end-of-input before
    trimming optional whitespace and recording offsets. The primitive borrows
    its buffer/class and consumes scalar bounds;
    validation order and public APIs remain unchanged.
    Long valid prefixes use nibble lookup tables and bounded 16-byte
    vector loads on supported x86-64/ARM64 processors. A known class from four
    raw constants or a permanent tuple of four integer constants uses a read-only
    table of 256 scalar membership bytes and two 16-byte vector masks. The
    compiler records this fact on the evaluated SSA value, so a branch merge or
    changed loop argument cannot retain stale class bits. Dynamic classes
    compute masks on demand. Short prefixes and other targets keep scalar
    scanning; byte classes remain arbitrary and no request
    data is cached. Empty protocol-metadata lists are handled directly after
    head validation, retaining framing defaults and all nonempty error ordering.
    A whole-String byte-class test borrows the inline text or the exact window
    of a substring and shares that prefix scanner. Four scalar mask arguments
    avoid a tuple and temporary binary copies. HTTP keeps the byte sets and
    empty-input policy in Fai. Token text must be nonempty ASCII `tchar`;
    values accept HTAB, space, visible ASCII and non-ASCII UTF-8 bytes, while
    request targets exclude HTAB and space and must be nonempty.
    Incoming names use the same token bit set in a bounded byte span. When
    a name is malformed, a scan to the first colon or line end distinguishes
    invalid tokens from missing colons without borrowing a later line's colon.
    After head validation, empty protocol metadata implies an empty request
    body and leaves the complete surplus for the next request. Numeric header
    text uses checked byte indexing. A plain hex size fits if each previous
    accumulator is at most `maxInt / 16`; other inputs go through the normal
    extension, UTF-8 and overflow checks in their original order.
  - **Persistent server connections.** HTTP/1.1 servers process requests in wire
    order on one connection task. Fully decoded request chunks do not capture the
    transport; bytes beyond a length-delimited body or chunked trailers are carried
    into the next request. Either peer's `Connection: close`, HTTP/1.0, framing
    failure or failed response transmission terminates reuse. Scoped producers
    expire their writers before advancing. Cancelling the server or ending its
    accept loop cancels connection children, including idle reads; no implicit
    idle timeout or request-count cutoff is imposed. Existing serving signatures
    remain unchanged; clients needing one-response lifetime send `Connection: close`.
  - **HTTP (pure Fai).** `std/networking/Http.fai` is an HTTP/1.1 client and server over `Net`,
    with an opaque validated `Url` (`std/networking/Url.fai`) and a case-insensitive, order- and
    duplicate-preserving `Headers` (`std/networking/Headers.fai`). `Url` is an opaque
    union. References with neither fragment nor authority store the path, query
    and scheme directly. Their missing fragment and host are the first two
    component sort keys, so this case sorts first. Other values retain their
    complete record. Both parsing and resolution choose the same representation
    for the same components. The query presence flag and String follow the path,
    with an empty payload for an absent query. This preserves the ordering of
    absent and present queries and needs no stored option cell. Component decoding
    walks UTF-8 bytes, preserving every literal byte and consuming `%XX` only when
    both hex digits are valid. Malformed escapes remain literal; if decoded bytes
    are not valid UTF-8, the entire original component is preserved. `+` remains
    literal, and valid encoded Unicode round-trips exactly. Framing is written
    against an abstract `Transport` (recv/send/close), so it is socket-independent: a
    `plainTransport` runs over a TCP `Connection`, and a `tlsTransport` drives the
    rustls handshake and shuttles ciphertext over the same `Connection` (so HTTPS is
    pure-Fai orchestration of the `Tls` engine over `Net`). The client picks
    plain-vs-TLS by the URL scheme at runtime, so its whole surface is uniformly
    `/ { Net, Tls }`: `plainTransport` is typed `Transport { Net, Tls }` and
    over-declares the `Tls` effect it never performs, so the two transports unify in
    the scheme `if` (whose branches must agree — a user data type's effect argument is
    invariant). `get`/`getWith`/`post`/`postForm`/`request`/`requestWith`/`requestOnce` (client,
    the `With` forms taking extra trusted roots) and `serve`/`serveTls`/`serveListener`/
    `serveListenerTls` (server) follow. Bodies are `Stream Bytes`. A **received** body
    is a **lazy** stream decoded on demand per its framing — chunked transfer-encoding,
    Content-Length, or read-to-EOF — so a client streams a large response without
    buffering it (the body owns the connection, dropped to close it); a server request
    body is drained in full so the transport is free for the response.
    Framing selection is fallible: decimal lengths are bounded and nonnegative,
    all repeated/comma-joined values must agree, and only a single exact `chunked`
    transfer coding is supported (combining it with Content-Length is rejected).
    Header lines validate field syntax. One incremental chunk decoder serves both
    pooled and one-shot bodies: checked hexadecimal sizes, data in at most 16 KiB
    pieces, required data CRLFs, and trailers through the final empty line.
    Framing lines cap at 8 KiB, header/trailer blocks at 64 KiB; invalid framing
    returns an error and never checks the connection back in. Buffered bytes past
    a validated boundary are stored with a pooled transport for its next response.
    HEAD, 204, and 304 response bodies are empty by protocol, including on pooled
    connections; their metadata does not cause body reads. Clients skip up to 32
    informational heads, preserving buffered bytes for the final response, and
    reject unsupported upgrades/tunnels explicitly. Servers suppress these
    payloads without driving the body stream, stripping Transfer-Encoding and
    retaining Content-Length only where it is valid metadata.
    Pool reuse follows the response version (HTTP/1.0 needs explicit keep-alive).
    A server honors `Expect: 100-continue` before reading the body and responds
    with `417` to unsupported expectations without waiting for body bytes.
    Automatic pool retry is restricted to `getOn`'s known-empty GET body and a
    reused connection's EOF before any response byte. General requests cannot
    establish stream replayability and are never replayed. Write/producer errors,
    cancellation, partial or malformed heads, and errors after an informational
    response retain their original error and discard the failed transport.
    A **sent** body is drained to a `Content-Length` by default, or streamed **chunked** without
    buffering when the headers select `Transfer-Encoding: chunked` (`chunkedResponse`,
    or the header on a request). Chunked sending is driven by a new low-level
    **`Stream.uncons`** (`Stream 'a 'e -> Result (Option ('a * Stream 'a 'e)) String /
    'e`): the sender's own recursive loop unions the body's effect `'b` with the
    transport's `{ Net, Tls }` into the row `{ Net, Tls | 'b }` — a generic dual-effect
    *consumer* (`fold`/`forEach`) cannot, since it ties the element action and the
    stream to one effect, and `{ 'e | 'f }` (two effect *variables* unioned) is not an
    expressible row, but concrete atoms plus one tail var is. The client **follows
    redirects** automatically up to a hop limit: a 301/302/303 becomes a `GET` and a
    307/308 is followed only for a known-empty body (`get`/`getWith`, or a GET
    produced by an earlier 301/302/303 rewrite). General request streams cannot
    establish replayability and retain an initial 307/308 response. A relative
    `Location` is resolved against the request URL, and
    `Authorization` is dropped on a cross-origin hop (along with the hop-specific
    `Host`/`Content-Length`/`Transfer-Encoding`); each 3xx response is dropped before
    re-requesting (closing its connection), and `requestOnce` is the single-shot,
    no-follow path. **Auth and form helpers** round out the request side: `basicAuth`/
    `bearer` build an `Authorization` value over a `base64Encode`, `formBody`/`postForm`
    build an `application/x-www-form-urlencoded` body, and `field`/`filePart` +
    `multipartBody`/`postMultipart` build a `multipart/form-data` body (each `Part`
    carrying an optional filename and content type, framed with a `randomBoundary` —
    built in memory, not streamed). Outgoing heads are validated before any
    transport write: token names/methods, request-target whitespace, status/reason
    structure, and field control bytes. `multipartBody` returns a `Result` so
    invalid boundaries or part metadata fail before transmission. Quoted
    disposition parameters escape quotes/backslashes, and non-token boundaries
    are quoted in Content-Type. A **connection-pooling
    client** reuses keep-alive connections: `withClient` opens a structured scope that
    spawns a pool **actor** — a task owning the idle connections (a `HashDict` keyed by
    origin), reached over one command channel (`Checkout`/`Checkin`) — and hands the
    callback an opaque `Client`. `getOn`/`requestOn`/`postOn` check a connection out for
    the request's origin (reusing an idle one or opening a fresh one), send the request
    keep-alive (the per-request client sends `Connection: close`; the flag is threaded
    through `sendMessage`/`sendRequest`), and the pooled response body, threaded linearly
    through the readers, hands its connection back to the pool at the body's natural end
    (`releaseToPool` sends a `Checkin`) — so an abandoned or errored body instead drops
    the transport, closing it. `getOn` retries an empty-response EOF once on a
    fresh connection; general requests and other errors are not replayed. The actor
    exits when `withClient` closes the command channel on scope exit, dropping the idle
    map (closing every connection). An interface instance (the `Transport`) rides a union
    field and a channel — validated by the runtime's uniform value representation. HTTP/2
    and a cross-`withClient` shared pool remain follow-up.
  - **Web response accumulation.** The optional `packages/web` handler layer
    preserves middleware headers when a terminal responder sets its status/body.
    Responder-owned Content-Type/Location values replace prior ones, and stale
    Content-Length is removed before HTTP framing. `setHeader` replaces all
    same-name fields case-insensitively; `addHeader` appends, preserving duplicates
    such as Set-Cookie through routing and response construction.
  - **A codegen fix surfaced by this work:** a definition that both has a string
    literal and a token-taking reuse entry emitted its entry body twice in the single
    in-process JIT module (the primary and the reuse entry shared a `{base}__fn0__strN`
    local-data prefix), panicking with a `DuplicateDefinition`; the reuse entry now
    names its local data under a distinct `{base}__reuse` prefix (AOT was already fine
    — separate objects, local symbols).

- **D149 Native JSON library.** `packages/json` is an ordinary Fai source library.
  Its tree preserves object order, duplicate members and validated number text;
  precision is narrowed only at an explicit typed conversion. This avoids losing
  large identifiers or decimal data on parse/render round trips. `JsonNumber`
  converts exactly integral decimals to checked signed 64-bit integers and rounds
  decimals to binary64 by exact midpoint comparison (nearest, ties to even).
  Overflow and non-finite Float encoding return errors. Parsing validates UTF-8,
  escapes and complete JSON syntax, rejects lone surrogate escapes, and reports
  byte offsets plus Unicode-scalar display positions. Explicit container frames
  decouple document nesting from native stack depth; a configurable limit defaults
  to 256. Rendering preserves member order and numeric spellings and normalizes
  string escapes. The library is pure and uses public Fai primitives.
  Its Fai contracts travel with the package and run directly with `fai test`.
  Compiler-only differential checks drive a Fai-built native executable through
  stdin, avoiding compile-time embedding of library sources in the Rust test suite.
  Typed codecs are explicit, composable Fai values. `JsonDecode` validates unique
  object names once at its entry boundary, including unused subtrees, and reports
  structured field/index paths. Missing fields and null are separate combinators;
  unknown fields are otherwise accepted. `JsonEncode` uses ordinary fallible
  functions so non-finite Floats cannot silently become null; object builders
  reject duplicate fields and dictionary encoding sorts keys. User records and
  unions choose their own wire formats through combinators and ordinary functions.
  The web package consumes these source modules directly: JSON responders retain
  accumulated headers, replace the content type and clear stale length metadata.
  Typed request binding reads once, accepts JSON and concrete application `+json`
  media types, returns 415 for unsupported types and 400 for syntax/schema errors,
  and forwards body/handler effects. Transport and encoding failures remain
  framework `Fail` values. The lower-level reader exposes structured errors for
  applications with a different response policy. The packages share a source
  workspace and each owns its Fai contracts; compiler integration fixtures load
  their sources at runtime rather than embedding them in Rust artifacts.

- **D150 Portable compiler bundles and executable identity.** Compiler builds use
  cached, optimized `ci` or `package-dev` bundles with assertions and runtime leak
  checking. A declared source manifest is hashed identically by the build script
  and Python bootstrap, including newly added compiler files and optional Cargo
  configuration but excluding package sources. The bundle key also includes host,
  target and build settings. `fai build-info` exposes the complete tool identity
  separately from the narrower native object-cache identity. Daemon protocol 4
  requires this complete identity, and endpoints include its prefix, so two builds
  of one package version cannot share a stale query database. Non-system native
  dependency libraries are embedded with the runtime and extracted at link time;
  a relocated executable needs only the platform linker/SDK. Bundles are installed
  atomically under a process lock and verified by identity and checksum.
  Compiler CI publishes reusable fingerprinted bundles. The source packages use
  a separate workflow and an independent published release pin. Its manifest
  digest authenticates the platform archives, which are verified on every restore.
  A cache miss downloads the release. The package workflow uses the old and new
  `fai.toml` graphs to select transitive dependents and runs `fai fmt`, `test`,
  `check` and `ci.json` integrations on Linux, macOS and Windows. Compiler-only
  changes skip this workflow. The four protected checks remain stable; a failed
  classifier or selected package workflow blocks merging.

- **D151 Typed command-line declarations.** `packages/cli` is a pure Fai source
  library over already-tokenized argv. An opaque typed parser pairs static
  declaration metadata with a pure decoder; applicative composition builds
  application records and drives deterministic help from the same definitions.
  Schema validation precedes a single token scan, followed by typed decoding in
  declaration order. Value-taking options consume their following word literally;
  `--` in option position ends option parsing. Single-valued options reject
  repetition, boolean switches are idempotent, and counters/repeated options
  retain occurrence order. Help/version requests are explicit successful outcomes,
  while definition/input errors carry stable categories and argv locations. The
  library performs no I/O or process exit and has no source-package dependencies.
  Subcommands share the typed declaration model: one required command group per
  level, composed with options, and child parsers mapped into application unions.
  Parent aliases remain available after descent; conflicts along an ancestor path
  are definition errors, while sibling aliases are independent. Metadata is checked
  across every branch before tokenization, with an explicit validation worklist.
  Raw occurrences retain their declaration scope for decoding and their actual
  command/argv location for diagnostics. The option terminator persists through
  descent, and help displays the active scope with ancestor-first inherited options.

- **D152 Scoped HTTP exchanges.** Additional TLS roots belong to a pool, not an
  individual checkout. Scoped response consumption retains a read gate until the
  callback finishes; only a completed, reusable body is returned to the pool.
  Early return and cancellation close the transport. Closing the gate before
  checkin prevents retained stream closures from reading a reused connection.
  The scoped exchange performs one request without redirects or implicit replay.

- **D153 Typed HTTP clients.** `packages/http-client` composes the standard HTTP
  transport with immutable requests, scoped pools and typed response decoding.
  Defaults are origin-scoped, request headers override case-insensitively, and
  query pairs preserve duplicates. JSON encoding occurs once before I/O. Errors
  preserve codec locations, response metadata and bounded status-body previews.
  Buffered reads enforce a byte limit and concatenate chunks as a balanced tree.
  A supervised operation distinguishes its deadline from caller cancellation;
  both join the worker and release its response scope. Pure preparation and
  decoding use the same rules as live requests and are tested with Fai contracts.
  Redirect and retry decisions are pure and made before exposing a response to
  application code. They replay prepared bytes, release discarded responses, and
  retain one total deadline. Redirects strip default/sensitive headers on an
  origin change; retries are opt-in for GET/HEAD status responses, never inferred
  from transport-message text. Valid Retry-After delays take precedence over the
  backoff cap. Final response metadata records total attempts and the final URL.
  Scoped streaming forwards consumer effects, applies status expectations before
  invoking the callback, and keeps the operation's deadline active through body
  consumption. Consumer failures never trigger retries. Successful streaming has
  no buffered-body limit; response bodies remain valid only during the callback.

- **D154 Shared server-sent events.** A standard-library-only source package
  owns SSE framing and incremental UTF-8 replacement decoding. Ordered event,
  checkpoint and retry observations preserve ID-only blocks and consumption
  boundaries within chunks. EOF discards incomplete events. Validated opaque
  outbound frames prevent metadata from injecting extra fields; payload line
  endings normalize to LF. Byte limits are explicit configuration.
  A protocol-neutral HTTP server response can own a scoped body producer. Its
  writer is serialized and lifetime-checked, headers precede production, and
  bodyless responses never invoke the producer. This permits structured producer
  and timer tasks to live exactly as long as a streamed response.
  Web's producer-backed SSE response uses a bounded, acknowledged message queue
  and a persistent source task. Heartbeat ticks cannot cancel or lose a pending
  event; recent writes suppress idle comments. Both tasks are cancelled and joined
  when sending ends. All enabled heartbeat intervals are explicit milliseconds,
  validated before production; automatic heartbeats are disabled by default.
  The single-connection HTTP event reader supports arbitrary request methods and
  delivers one observation at a time. Its connection, read-idle and overall
  deadlines are optional, validated configuration; application callback time is
  outside read-idle timing. EOF, 204 and explicit stop return committed progress.
  GET subscriptions reconnect after EOF or transport/connect/idle failure, with
  sequential lifecycle notifications. Callback errors never request replay.
  Reconnect hints and retained IDs follow ordered decoder observations, with
  origin-aware header stripping and explicit empty-ID resets. Initial delay,
  delay bounds, reconnect count, and all deadlines are configurable; the default
  subscription runs until stopped. Response gates close before being drained so
  a cancelled nested reader/writer cannot strand cleanup by losing a gate token.

- **D155 Shared SQL sessions.** The optional SQL source package owns values,
  metadata, immutable rows, pure decoders and effect-parameterized operation
  bundles. Drivers own dialects, binding, native resources and transaction leases.
  Scoped cursors close on all result paths; transactions pass a pinned child
  session and retain both operation and cleanup failures. Name-based decoding
  rejects duplicate names, while ordinal decoding remains unambiguous.
  SQLite is the first driver, backed by an embedded native capability. Native
  sessions serialize a connection, while transaction leases reject parent aliases
  until the child commits or rolls back; nested leases use savepoints. Cursor and
  connection scopes invalidate escaped handles. Blocking work carries a task
  cancellation probe to SQLite busy/progress handlers; cleanup ignores cancellation.
  Bound SQL is one statement with an exact parameter count. Transaction-control
  SQL and attachment bypasses are rejected. Values and row data are copied at the
  native boundary; no SQLite-owned pointer escapes a step.

- **D156 Rich SQL scalars.** Shared SQL values retain native booleans, exact
  decimal text, UUIDs, dates/times and JSON text. Temporal infinities and 24:00 are
  explicit values. SQLite adapters use integer/text storage; decoding an exact
  decimal never silently accepts a rounded Float. PostgreSQL wire codecs own the
  database-specific range, precision and type conversions.

- **D157 Protocol cryptography and cleanup.** Wire protocols stay in Fai while
  SHA-256/HMAC/PBKDF2, constant-time comparison, secure entropy and certificate
  channel binding use audited native primitives. Bounded cleanup may mask task
  cancellation; the sticky flag remains set, and normal cancellation resumes at
  the boundary. This lets resource owners restore gates and close connections
  even when the requesting task was cancelled.

- **D158 PostgreSQL wire client.** PostgreSQL framing, authentication state,
  codecs and session ownership live in an optional Fai source package, sharing
  `Sql` values and decoders with SQLite. Native support is limited to general
  cryptographic, TLS, networking and cancellation-cleanup primitives. TLS is
  verified by default; SCRAM server proofs and optional required channel binding
  are checked. Connection and operation deadlines are configurable and optional.
  Extended queries use server-described parameter types. Named portals bound row
  batches and pin an internal transaction outside explicit transactions. Session
  generations and transaction IDs invalidate escaped aliases. Cancellation
  targets the original peer and discards the connection; no SQL is replayed.
  Scoped pools bound capacity and FIFO waiters, validate idle connections, reset
  with rollback/`DISCARD ALL`, and retire expired leases only on return. All
  durations are configurable; optional deadlines/expiry accept `None`.

- **D159 Full-screen terminal applications.** Terminal ownership is an explicit
  capability with exclusive, alias-invalidating sessions. The native backend
  handles raw mode, terminal events and restoration; Unicode segmentation and
  display width use dedicated native primitives. Layout, rendering, widgets and
  MVU application policy belong to an optional Fai source package. The UI uses
  typed attribute lists and stable widget IDs, with application-owned domain
  data and framework-owned focus/caret/scroll state. Forms retain explicit draft
  state and produce typed validated application values.
  Display text is sanitized before cell painting. A wide glyph owns its entire
  span; overwriting a continuation clears that span before constructing the new
  cells. Differential output is derived from immutable frame snapshots.
  Attribute lists are typed by widget kind, with last-value precedence. Layout
  uses terminal cells and deterministic weighted fill. Virtual sources expose
  count/index access and report visible ranges; selection uses stable data keys.
  New focus reveals off-screen descendants, while manual scrolling remains free.
  MVU init receives the initial viewport. The runner serializes messages and owns
  every command/subscription task. Keyed generations reject stale results; task
  slots include cancelled-but-unfinished work. A bounded batch mailbox supplies
  backpressure, and terminal restoration precedes structured shutdown joining.
  Typed forms separate draft storage from decoded application values, accumulate
  independent errors and gate asynchronous errors by draft revision. Streaming
  Markdown retains completed lines in an indexed persistent cache; viewport
  changes reflow explicitly, and display text never carries raw terminal control.
  Native terminal polling uses a positive platform-representable timeout and
  level-triggered Unix readiness so a resize cannot consume a keyboard wakeup.

- **D160 Git-backed package metadata and project boundaries.** Package identity is
  a canonical Git repository plus package subdirectory. Independent subpackages
  publish through path-scoped tags; shared/local lockfiles will retain exact source
  selections for root/platform graphs. The agreed model and remaining detailed
  defaults are in `docs/PACKAGES.md`.
  The `fai-package` crate provides pure, typed source identities, explicit full
  version requirements, platform predicates, strict located manifest parsing,
  comment-preserving package-version edits, and deterministic source plans over
  supplied file inventories. Bare requirements are exact; caret ranges retain
  their tighter zero-major bounds, and prereleases need release-specific opt-in.
  Manifest semantic values exclude spans and comments; the document keeps a
  separate field-location map. Malformed fields accumulate diagnostics, including
  overlapping override scopes and potentially duplicate active dependency aliases.
  Source plans isolate executable entries and tests from the shared library and
  reserve inactive platform roots and nested package boundaries. These APIs perform
  no filesystem/network access or compiler queries. The current compiler loader
  and CLI retain their existing native-manifest behavior until package-aware
  compilation is integrated.

- **D161 Package and target source ownership.** The query database registers
  stable package instantiation keys, separate normal/development dependency
  environments, and library/executable/test source roles. Source identity includes
  ownership and role, so one path in two package instances cannot overwrite an
  input. Automatic module lookup sees std, same-package library modules, and the
  current target's private sources; test inputs never become production imports.
  Duplicate-module checks use the observing scope, and `internal` access compares
  complete source ownership rather than only the std/user distinction. Incremental
  visibility projections stop unrelated package membership changes. Native and
  worker-bundle module identities include the stable package key and source role,
  independent of registration order. Legacy directory sessions retain the shared
  user origin until their loader is migrated to manifest-owned packages.

- **D162 Explicit external module bindings and public re-exports.** A file can
  declare `import dependency.Module` with an optional upper-case `as` alias before
  ordinary items. The first component resolves through that source scope's own
  direct dependencies. Imports bind modules only; values, constructors, types,
  interfaces and effect names remain qualified. `public import` exposes the
  target's public module surface under the current module while retaining all
  original identities. Private imports cannot be followed across files, and
  aliases colliding with local/std modules or the type/module namespace require
  a different name. Import summaries are span-free; declaration locations remain
  in the syntax tree. Re-export traversal detects cycles and bounds its depth.
  Formatting preserves import comments and aliases; IDE module completion and
  definition lookup use the resolved original namespace.

- **D163 Local manifest project preparation.** The CLI, daemon and language server
  share the local project loader. It validates manifests before updating compiler
  inputs, selects host sources, resolves path dependencies and explicit root path
  overrides, and builds package-native dependency projections. Additional tests
  alone acquire development aliases; consumed packages contribute only normal
  dependencies and shared library sources. Workspace members and executable entry
  names are explicit selectors. Personal overrides have a separate warm database
  from shared configuration, selected by protocol metadata and `--no-local`.
  Dependency sources participate in IDE navigation and overlays without becoming
  implicit test selections. Legacy directory/native-only sessions remain available
  during migration.

- **D164 Deterministic package graph selection.** Each request resolves one root's
  normal/development union for a compiler and target. Normal edges alone determine
  package cycles; consumed packages do not contribute their development edges.
  The provider-independent solver distinguishes fatal retrieval failures from
  unsatisfiable constraints. Conservative resolution first tries all relevant
  pins, then retains feasible pins in canonical key order before preferring newer
  candidates. Targeted updates maximize requested keys before retaining other
  pins. Full updates prefer root normal dependencies, root development dependencies,
  then transitive keys, with canonical ordering independent of provider responses.
  Tagged-release requirements remain distinct from untagged commit versions;
  explicit source replacements preserve original version constraints.

- **D165 Exact package storage and generated graph records.** Lock records keep
  source descriptors separate from graph-local alias edges, with checked identity,
  reachability, branch binding, and cycle invariants. Canonical graph hashes exclude
  informational compiler versions and normalize record order. System Git supplies
  raw commit blobs and operation-local ref snapshots; package trees include paths,
  bytes, link destinations, and executable modes in their checksums. Cache entries
  are staged and atomically published under per-key locks. Offline reads cannot
  trigger Git partial-clone fetching, and accepted release mappings are immutable.
  Metadata writes use an exact before/after journal; recovery stops rather than
  overwriting an independent user edit.

- **D166 Integrated package preparation and commands.** Ordinary project sessions
  validate selected lock graphs, restore exact Git bytes, and conservatively repair
  stale unlocked graphs. Root metadata and applicable replacements determine graph
  inputs; source body/comment edits do not rewrite locks. Explicit resolve/fetch/
  update prepares the declared target matrix atomically. Add/remove uses an in-memory
  manifest candidate and publishes its edits with the active lock only after solving.
  An unqualified Git add derives its caret and alias from the selected package.
  Personal graphs track per-key shared baselines, while local edits leave shared
  lock bytes untouched and report affected graphs stale. Read-only deps inspection
  does not fetch sources. Daemon restoration occurs outside the database mutex;
  prepared inputs are checked again before compiler publication.

- **D167 Verified vendor source snapshots.** Vendoring copies exact locked Git
  package trees under a content-addressed source directory and records their full
  logical/actual descriptors, checksums, entry modes, and graph receipts. Required
  configured entries are revalidated before compiler use; missing or modified
  content fails rather than falling through to Git. `--no-vendor` is explicit.
  Refresh prepares source trees before journaling index, root configuration, and
  lock changes. Unrelated vendor-directory files and unselected entries remain.
  Outside-project mutable path inputs cannot form a self-contained snapshot.

- **D168 Candidate release validation and exact publication recovery.** Publishing
  requires explicit version intent and clean committed code. A version-only Git
  tree supplies isolated normal-consumer and development-root validation; a
  temporary repository advertises coordinated candidate tags without weakening
  authored ranges. Public declaration diffs are advisory, with incomplete
  re-export/baseline comparisons marked partial. A receipt records the validated
  tree, prepared commit, edits, and destination before checkout/ref mutation.
  Index/ref replacement checks current state, release tags never force-move, and
  branch/tags push atomically. Resume retains the same prepared release identity.
  Development locks are retained without embedding future commit IDs.

- **D169 Project entries and installed compiler selection.** Commands discover
  owning manifests while standalone source selections load only that file and std.
  Explicit directory roots retain compatibility behavior during migration. Package
  builds warm library artifacts and emit all selected executables under
  target/profile/package-specific paths. An exact compiler pin is resolved before
  daemon startup through explicitly registered installed executables. Registration
  captures release, host, path and complete build identity, and selection rechecks
  that identity. Missing compilers fail rather than downloading or substituting a
  different release.

- **D170 Background editor package restoration.** Manifest projects initialize
  without waiting on Git or metadata locks. One background preparation runs at a
  time; newer requests supersede its publication and coalesce into the next
  generation. The editor continues serving requests from its current database,
  and source overlays win over prepared disk content. Unsaved manifest syntax
  diagnostics do not mutate locks. Saved metadata changes trigger restoration,
  with versioned project-status notifications and located failures. The VS Code
  client displays that status and routes project manifest buffers for validation.

- **D171 In-tree package manifests and CI dependency ownership.** Source libraries
  and shared example packages use versioned `fai.toml` declarations with explicit
  cross-package imports. The package workspace replaces portable repository paths
  with this checkout and records the platform graphs in its lockfile. CI reads
  these same manifests instead of a parallel dependency catalog. Optional
  `ci.json` files retain integration programs and pinned test fixtures only. Normal edges
  determine ordering; normal and development edges both propagate change impact,
  including a test-helper package's permitted dependency back to its library.
  Compiler-only fixtures use explicit package environments or temporary consumers.

- **D172 Graph-local preparation and exact snapshot publication.** Fingerprints
  include only replacements for selected logical keys, and unused replacement
  paths need not exist. Conservative resolve/fetch reuses a valid selected graph;
  an explicit resolve may repair compiler incompatibility without changing the
  ordinary locked failure behavior. Branch pins apply only to the same actual
  repository/subdirectory. Preparation verifies its observed lock contents and
  optional metadata absence before publishing compiler inputs, so a newer lock
  or newly created personal configuration cannot be stamped onto an older graph.
  Source-tree link validation expands intermediate symlinks before applying
  parent-directory traversal, preserving physical package containment.

- **D173 Parameter patterns bind at entry.** A destructured parameter keeps
  one argument position. The callee projects its typed fields before capture
  and ownership analysis, using the same field layout and row evidence as a
  match. A parameter has no fallthrough arm, so its pattern must cover every
  possible input. This applies to module bindings, local functions, lambdas
  and instance methods. A partial pattern receives `FAI4001`; move such a
  test into a `match` with an explicit alternative.

- **D174 Numeric literals use the inferred scalar representation.** Integer
  spellings default to `Int` and may instead be constrained to `Float` by
  surrounding code. Decode the 64-bit signed word first, then round once to
  binary64. The prefix minus is a separate operation, including on zero.
  Integer patterns require `Int`. Already typed values never change numeric
  type implicitly.

- **D175 Self-hosted compiler distribution.** Fai 0.2.0 is the final Rust
  compiler and bootstrapped the original 0.3.0-alpha release. Subsequent
  builds pin that published alpha's full installation per host. Its
  `toolBuildId` identifies the client, Fai compiler, adapter and SDK together.
  The published kit builds the first generation, which builds the installed
  compiler with the current SDK. For releases that executable must reproduce
  itself, including its typed and owned IR, instructions and object files.
  Use the whole installation identity to prevent a different implementation
  from reusing a warm session. The native host
  retains CLI, daemon, editor and package operations in 0.3.0-alpha. Reserve
  stable 0.3.0 for their migration to Fai. The runtime, platform bindings
  and Cranelift adapter have independent native implementation requirements.
  An older stable installation remains usable alongside a prerelease.

- **D176 Prerelease compiler selection.** An omitted local compiler constraint
  permits an explicitly selected prerelease. An explicit requirement, including
  `*`, still follows ordinary SemVer prerelease rules. Publication continues to
  require an explicit compiler requirement. Do not reinterpret published source
  requirements when qualifying repository packages against a new compiler.

- **D177 Code intelligence in the compiler workspace.** The Fai compiler
  projects resolved names, scopes and display types for both `fai query` and
  the language server. Each navigation result includes its source revision's
  bytes. A workspace view can be reused only with the corresponding source
  registry, including package identity, source ids, read-only flags and
  dependency alias bindings. A repeated read can stage only changed sources.
  Validate the entire update against the registered keys before publishing
  it. When several files change, remove all replaced bindings before adding
  new ones so a single revision can exchange module names. Rename
  is speculative: recheck edited snapshots and compare bindings in source
  order before returning changes. The historical `fai-ide` crate stays outside
  the installed graph. CLI and LSP coordinates retain their respective units.

- **D178 Installed command reports.** The Fai tools format command results
  from the revision that ran. The native host resolves byte and line
  coordinates before releasing that revision. Both local and daemon paths
  use the same Fai rendering functions. Preserve program streams separately
  and use a native fallback diagnostic if the renderer cannot start. A lost
  daemon response after submitting a test run is an uncertain outcome:
  return `FAI0008` and record an unsuccessful JUnit result when requested.
  A named test may already have performed external effects.

- **D179 Package command snapshots.** The Fai command retains the requested
  operation, selectors, aliases and targets while the native host retains
  the original documents and exact storage identities. A dependency preview
  belongs to one configuration root and lock context, including when both
  lockfiles are absent. Revalidate the preview's inputs and the final
  selection's inputs together before publishing edits. Vendor publication
  uses the same presence and absence checks. Personal metadata is outside
  the read set when `--no-local` is selected.

To change a locked decision: update this log **and** the table in `AGENTS.md`,
and note the migration in the affected decisions.
