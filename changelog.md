# Changelog

## [Unreleased]

### Changed
- Run source-package publication checks once on Linux x86-64, retaining
  dependency checks for macOS and Windows. Native PR checks and all six
  compiler release targets stay in place.
- Refresh the published JSON example to use `json` 0.1.1 on Fai 0.1.x and
  0.2.x. Check that the README command matches the sample's dependency.

### Fixed
- Include `as` pattern aliases in the Rust compiler's local type
  observations, preserving their shared type with the matched value.
- Isolate TCP, UDP and regex tests that allocate Fai values so parallel
  runtime tests can check live objects and bytes reliably.

### Deferred
- Build and try edits to the private Fai compiler with a trusted
  prebuilt kit. The development command runs a sample or the native
  ownership suite without Cargo and leaves the installed compiler intact.
- Recycle the original record when a private array map converts boxed
  Float fields to raw slots. Preserve aliases, dispose of the old boxes
  once and reject invalid record widths before emission.
- Check the effects of optimized Fai code in execution order, including
  strict operands, fold direction and callback stages. Observe file
  lifetimes across partial applications, maps, stored results and tasks.
- Move same-type array elements through indirect map callbacks in the
  private compiler. Evaluate the callback before its input, preserve
  snapshots and release a replaced element before the next callback.
- Run the compiler's named Fai suites in a single private compiler
  invocation in Linux CI, checking every result against its source and
  declared location. Separate qualification retains the seed replay.
- Exercise each private compiler optimization control in Fai, including
  independent controls for aggregate helpers and integer-state returns.
  Use local tuple bindings so the bootstrap compiler can execute the same
  optimization controls and generated ownership laws.
  Check native and worker code after edits, repeated reads and restoration.
  An optional Linux check disables individual optimizations and verifies
  that the corresponding Fai allocation assertions detect the extra work.
  Include permanent cells, selected methods, decimal appends and text views.
- Check the private Fai compiler's reference counts for repeated call
  arguments and branch joins. Generate call graphs, closure uses and
  branching reconstructions to check borrowing, escape and storage reuse.
  Reject mismatched incoming owners and releases attached to nonexistent
  edges before native emission.
- Run independent Fai tests of native allocation counts, storage
  retention, copy-on-share behavior and last-use resource cleanup in
  Linux CI. Check short and long runs of fixed-size list, array, tree,
  text, header and binary workloads with the same private compiler.
  Measure the cost of sharing each list link and rebuilding ordered
  dictionaries and sets, including rotations and incompatible cell sizes.
- Prepare a large named suite once in the Fai-written compiler. Each case
  runs in a fresh process with separate arguments, deadlines and cleanup.
  After an edit, the private native adapter reuses validated units and
  checks their links against the new program.
- Preserve the private compiler's dependency index when an edit adds a
  previously unseen query that reads only inputs or earlier results. New
  dependencies that change evaluation order still use cycle detection.
- Check the private compiler's product release classes and comparison
  loads against the generated fields. Verify first-class worker exports,
  cross-module names and cache invalidation after edits and repairs.
- Compare public command timings on identical compiler-source edits in
  six persistent daemons, checking error locations, assertion details and
  rebuilt program behavior after every change.
- In the private compiler, answer workspace checks and document requests
  from cached per-file reports. Detailed types stay available for later
  queries without merging them across the project on each check.
  Test requests also reuse each file's assertion locations and retain
  reachability-dependent warnings without merging unused types.
- Replay generated unification, record sharing, row offsets and literal
  decoding on the private compiler. Check the solved types independently
  and keep malformed-input termination separate from exact decoded values.
  Exercise compatible nested equations and cycles through aliases in
  both unification directions.
- Exercise named Fai compiler tests against deliberate implementation edits
  and verify their failures, repeated reads and repairs. Check shared Boolean
  uses, removed source identities and imported argument counts directly.
  Locate each failed assertion in the original source, including test helpers.
  Check an opaque constructor from both the declaring file and its client
  before and after a rejected client edit.
  Distinguish effects on partial and saturated calls, check error types in
  both operand positions, and verify that a stable calling convention
  preserves the caller's ownership analysis. Check both eligible and
  ineligible reuse across union alternatives of different sizes.
- Account for the final block in the private compiler's ownership analysis
  even when it has no instructions. Check the depth, work, field and
  allocation limits independently at their boundaries.
- Check the private compiler's mutual recursion groups against separately
  compiled members, including their typed transfers and first-class wrappers.
- Replay private bounds, ownership and storage tests against the Fai
  implementation. The comparison checks the reconstructed inputs and
  ordered replies, including generated publication and arithmetic cases.
- Treat a raw Float read as a scalar in the private compiler's ownership
  diagnostics. Publishing the bits leaves the original box local.
- Store declared Float fields of union constructors directly in the
  private compiler, including first-class construction and recursive
  updates. Generic fields keep uniform storage. Compare the field layouts
  and recursive resource checks with the original Rust assertions.
  Exercise the 64-bit scalar bitmap boundary through partial applications,
  task transfer and dictionary lookup.
- Keep callers cached in the private compiler when a helper changes from
  returning a parameter to selecting that same parameter with a literal
  Boolean condition. Both call arguments retain strict evaluation.
- Fuse eligible list and array operations across module boundaries in
  the private compiler. An imported scalar callback stays a direct call;
  only a change to its totality proof affects the caller's fusion decision.
- Compare loop invariants, dictionary reductions and closure placement
  directly with Rust's compiler tests. Preserve the results before and
  after inlining and check large ownership blocks in the test interpreter.
- Forward a caller's released cell through scalar recursion in the private
  compiler when the base case builds a fresh record and the other branch
  rebuilds the recursive result. Check the affected caller objects, cache
  partitioning, retained aliases and allocation costs.
- Keep incomplete bindings, missing field names, and overflowing integers
  visible in the private compiler's document queries. Invalid expressions
  and patterns retain error nodes and cannot produce executable code.
- Check the private compiler's recursive result equations, forwarded effects,
  first-class result reconstruction and list ownership against independent
  tests. Replay the formatter assertions on its actual output.
- Compare self-builds from the pinned seed and the published Fai 0.2.0
  compiler. Exercise callback arguments, task suspension, channel transfers
  and structural keys through the private client.
- Verify more ownership tests with the private compiler, including native
  executables, serialized workers, cross-thread buffer release and bounded
  HTTP header retention. Store constant list-backed text tables and their
  literal pairs in read-only data.
- Keep checked text slices and indexed table results unboxed through an
  immediate match in library code. Preserve full-width integer owners during
  tuple matching and load proven uniform list fields directly. Check the
  private compiler's emitted objects with the original symbol assertions.
- Emit scalar and vector byte membership tables for constant classes in the
  private compiler. Repeated arrays of `Float`, `Bool`, `Char` or `Unit`
  keep their fast final release through updates and worker serialization.
- Infer entry and result bounds for generated collection loops in the private
  compiler. Same-type array maps can preserve a caller's length proof. Check
  fresh-process cache behavior when adding or removing a reuse parameter.
- Check the private compiler with generated expression types and pattern
  coverage, and run the original contract leak guards on its worker images,
  including contracts in authenticated standard modules.
- Preserve intact symbols around a syntax error in the private compiler's
  editor index. Use provisional types in missing-signature suggestions.
  Recovery remains local to the document. Compare dependent errors and
  inferred caller types across edits using both installed compilers.
- Keep the private compiler's opaque type lookup stable when unrelated
  declarations change the shape of the type dictionary. Adding a transparent
  type no longer causes the whole workspace to repeat inference.
- Keep checking callers of a failed inferred definition in the private
  compiler. Report independent argument, result and effect errors without
  repeating the original error at each use. Withhold affected definitions
  from native compilation until the dependency is repaired. Show the whole
  function type on over-application and retain finite callback types after
  an occurs check fails.
- Preserve unrelated query subscriptions in the private compiler when an
  edit introduces a dependency or changes its evaluation order. Recheck
  affected readers on demand, including cycle detection and recovery. The
  development feedback comparison checks dependency visits and retained
  results across edits, type errors and repairs. The pinned seed can run the
  constructor-edit regression with the same assertions as the private compiler.
- Compare 2,304 conditional expressions with both compilers and an independent
  type solver. Verify complete inferred types, occurs checks, diagnostic
  messages and byte ranges across edits.
- Preserve solved components of a mismatched tuple or record in the private
  compiler's diagnostics and editor types. Check a record literal's fields in
  written order before reporting missing labels. A failed function argument
  can still constrain the types of later tuple components.
- Stream the private compiler's editor index one document at a time so
  projects larger than a single 128 MiB reply remain queryable. Validate
  every source key and the final count before replacing the current index.
- Generate opaque HTTP headers through the SDK's ordered text-pair generator
  in the private compiler. Preserve local overrides and report unsupported
  contract expressions before selecting a generator.
- Report operand types before numeric defaulting in the private compiler.
  Locate incompatible arguments, collection elements and record operations,
  and preserve the function equality error on either operand.
- Retain the written interface and method assignment ranges in private
  compiler diagnostics. List missing methods in declaration order and
  check method bodies even after an invalid instance name.
- Check visibility, required capabilities and native argument types independently
  for private compiler foreign declarations. Report the first unsupported type in
  call order, and include repair guidance for inconsistent or-pattern bindings.
- Report each conflicting module header in the current package and target
  scope. A user file with a standard module's name no longer hides that
  module from the private compiler's other standard sources.
- Identify conflicting type and effect parameters by name and point to
  each incorrect argument in the private compiler. Moving an annotation
  refreshes its locations without solving its kinds again.
- Keep record shape errors independent of subpattern literals in the private
  compiler. A rejected constructor or record pattern leaves the match open.
  Distinguish opaque construction from field access, and show both callback
  types when their effects are incompatible.
- Compare complete public check responses for ordinary resolver and inference
  fixtures in both compilers. Retain the original file groups and ordered
  replies for independent verification.
- Check the compiler's own signatures and local environments as structural
  types. Verify each reviewed difference in local generalization by applying
  one substitution across the entire observation.
- Preserve caller-supplied effects when a pure callback shares a bound with
  another argument in the Fai compiler. Keep pending callbacks open inside
  products and exclude a deferred writer's fixed effects from its residual row.
- Inline saturated calls through scalar primitive wrappers across files in
  the private Fai compiler. Executable warnings follow the files still linked
  after inlining and refresh when the wrapper body changes.
- Keep the types resolved before a callback mismatch available to the
  private client's editor and symbol queries. Rejected functions remain
  unavailable to type checking and code generation.
- Use the ordinary ARM64 calling convention for wide direct returns in the
  Fai compiler. This lets the compiler return a tag and seven payload words
  on Linux, macOS and Windows. Reject unsupported result layouts before
  passing a request to Cranelift.
- Shorten repeated test preparation in the private compiler by compiling
  verified functions in parallel and sharing a bounded Cranelift cache across
  isolated named-test workers. Rebind saved machine code in large images
  and omit deferred callbacks from literal suite discovery while retaining
  the original checks, warnings and execution.
- Recycle complete product fields and specialize callback dispatch, option
  layouts, literal data, UTF-8 comparisons, decimal appends and generic array
  operations in the Fai-written backend. Retain the compiler's full working
  set across local edits.
- Compare the private Fai compiler with programs exercised by the Rust
  syntax, inference, lowering, ownership and code generation tests. Keep
  fixture annotations, solved local types, edit histories, native answers
  and storage assertions tied to their original test identities. Recheck
  the recorded assertions and installed-client logs in archived evidence.
  Match a failed replay to its final measured reply and the exact predicate
  in the Rust test source. Report compiler libraries separately from selected
  integration targets and reject duplicate tests across inventories.
- Bound the Rust seed's memory during compiler testing by selecting each
  named suite separately within the same frozen project and verifying
  every reported case against the complete Fai runs. Run the seed checks
  alongside one self-built compiler at a time.
- Compare diagnostic, test and build latency for matching edits to the
  Fai and Rust compiler implementations, verifying failures and repairs.
- Reuse unpacked pairs in the Fai compiler's tail loops. Carry separate
  storage for reconstructed tree nodes across branches, including the
  inner nodes of `Dict` and `Set` rotations.
- Track the operation and parameter order of arithmetic and array wrappers
  across files in the Fai-written compiler, including callbacks inside
  generated folds. Unrelated body edits preserve cached caller code.
- Locate invalid types at their applied names and keep checking independent
  declarations and pattern matches after export errors. Preserve local
  callback effects. Successful package executable builds report warnings
  from the files they link.
- Report repeated internal type uses at each written name in the private
  compiler and preserve the intrinsic-specific message for missing
  `Prim` operations. Compare synthetic source origins in a separate test binary.
- Exercise the Fai compiler's exported functions with the original Rust
  integration tests, including generated inputs, buffer sharing and exact
  allocation checks. Run editor scenarios against a relocated `fai lsp`.
  Compare a returned partial application with a local stack callback and
  check their allocation counts with stack placement disabled. Verify
  borrowing and transfer separately on the same matched cell. Check
  that changing an allocation control selects a different image and
  restoring it selects the original image again. Verify the alignment,
  header and fields of permanent pairs used in allocation comparisons.
- The private compiler now reports every unreachable match arm together
  with missing alternatives, even across nested matches and body errors.
  Its diagnostics name missing constructors in declaration order and
  suggest a `match` for a refutable parameter.
- Fix the private compiler's lookup of values, constructors and operators
  declared in a nested module when an enclosing module uses the same name.
- Keep computed local data at one type in the private compiler so later
  uses establish the record layout of earlier projections. Generalized
  function values and unsaturated calls retain their row offsets.
- Run the compiler's generative Rust tests with repeatable inputs and
  compare their observations with independent Fai checks for syntax, type
  inference, ownership and native execution. Verify every compiler test
  against its source location and require generated counterparts for
  properties involving private compiler state.
- Reuse the selected input cell in a list merge, forward full-width
  integer boxes through destructuring and optional payloads, and share
  a single wrapper for repeated stored results in the private compiler.
  Closed dictionaries and partial applications can use permanent data.
- Specialize calls through local aliases of a captured interface choice
  in the private compiler. Evaluate its condition once at the binding
  and keep escaping instances available to other callers.
- Reduce applied scalar compositions in the Fai-written compiler. Carry
  wrapping integer sums in loops and skip repeated pure floating-point
  transitions when every changing component is bitwise unchanged.
- Allow the private native adapter to return up to eight integer words
  from a generated function, including the tag and fields of a `Result`.
- Exercise an opt-in native client for the Fai-written compiler with package
  graphs, editor overlays, typed queries, test events and JUnit. Verify
  relocated compiler archives independently on each release host. Limit
  native analysis to demanded function groups and locate failures at their
  source definitions. Support a function-valued `main` and report where
  the selected runtime was defined if its type disagrees with `main`.
  Directory builds validate files reached from the program and its
  runtime, so an error in an independent program stays local.
  The private client reports infix string concatenations in references
  and call hierarchies, with the source range of each operator.
  Its CLI and editor outlines show bindings and nested modules, keeping
  foreign declarations available separately through symbol queries.
  Capability queries preserve nested interface names and traversal order
  through repeated calls and compact standard-library documents.
  Programs that call the allocation counters directly can measure their
  own interval without overlapping the launcher's automatic measurement.
  Inferred result types and pure initializers close unused effect tails;
  declared and caller-supplied effects stay visible. Interface names in
  effect rows now display consistently with the Rust client.
  The same source revision can request isolated Linux measurements
  and native comparisons on five CI hosts. Private compiler CI skips Intel
  macOS; explicit local builds and manual compiler releases still support it.
  Native comparisons keep verified copies of the host executables so a
  concurrent Cargo command cannot change the adapter used for a self-build.
- Number inferred type variables in canonical record field order. Reordering
  independent fields or projections keeps the same inferred signature and
  avoids invalidating callers that only read that signature.
- Respect separate discovery, execution and cleanup deadlines in the
  private test client. Keep foreign libraries unloaded during discovery,
  cancel timed-out cases cooperatively and retain fixture failures.
- Let the private native adapter and runtime SDK target Linux, macOS and
  Windows on x86-64 and ARM64. Reject machine batches for other hosts.
- Rebuild the Fai compiler with the pinned Rust seed and two isolated
  Linux x86-64 self-builds. Compare typed and ownership IR, native
  instructions, objects, link inputs and executable bytes. Keep private
  compiler outputs separate from the Rust dependency cache in CI.
- Carry integer cursors and owned state in separate registers in the
  experimental compiler, including across branch joins and direct returns.
  Build mapped integer ranges directly and count filtered, resource-free
  data without a second list.
- Let the private Fai compiler check and emit its own source modules, resolve
  capability instances, and use the native runtime. The standalone adapter
  compiles independent object requests in parallel and runs verified
  instruction batches in an isolated JIT worker. Both JIT hosts use the
  same loader for explicit native libraries.
- Compile tuples, structural records, Floats, arrays and text and byte
  operations in the private Fai compiler. Load verified standard-library
  sources from the runtime SDK and track borrowing per native argument.
- Check effects throughout interface method values, including aliases and
  partially applied functions. Declare any effects used to construct an entry
  on the builder and the stored function's effects on its method. Pooled HTTP
  body readers now account for the scoped concurrency gate.
- Offer each quick fix once per source location when the same diagnostic
  reaches the editor through both name resolution and type checking.
- Preserve every native return register when forwarding reusable storage
  into a helper. Calls returning an integer and state, a pair, or a `Result`
  now reconstruct the complete value at a boxed boundary.
- Report `FAI3010` for repeated field names in a record update. Supply
  each replacement once, using a local binding for any intermediate value.
- Lower integer-spelled literals inferred as `Float` to binary64 constants,
  preventing invalid native operations in expressions such as `Float.sqrt 9`.
- Reserve unused incoming Float component slots when allocating reuse tokens
  and verify ownership of the actual spread parameters in native entries.
- Keep row variables shared between parameter patterns and expression types.
  Multiple open records now select the correct field offsets even when read
  in reverse parameter order or passed through partially applied functions.
- Preserve integer and floating-point comparisons across inlined generic
  helpers. Equality, ordering and hashing read the exact Float bits even
  when an operand still occupies a uniform slot.
- Lower destructuring parameters before computing captures and ownership,
  preventing invalid native reads from unbound fields. Parameters must cover
  every possible input (`FAI4001`); move partial tests into a `match` with
  an explicit fallback.
- Add polymorphic inference, higher-order functions, pattern coverage,
  closure storage, list reuse and interprocedural ownership to the private
  Fai compiler. Compare its local types and ownership with Rust.
- Compile a first subset of Fai directly from source in the experimental
  compiler, including scalar inference, direct register calls, native tail
  loops and incremental object reuse across workspace edits.
- Add revisioned, demand-driven queries, syntax analysis and canonical
  formatting to the experimental Fai compiler. Compare its output with Rust
  across tracked source files, generated malformed inputs and edit sequences.
- Add a private Cranelift adapter for verified, typed instruction batches
  targeting Linux x86-64 relocatable objects. Exercise Fai-owned list reuse
  and cached native emission against the Rust implementation, and bound
  retained query storage over repeated source edits.
- Add a private Fai compiler package and a reproducible Rust seed check for
  self-hosting development.
- Preserve forwarded callback effects in Rust local, pattern and expression
  type queries for functions with explicit effect-polymorphic signatures.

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
