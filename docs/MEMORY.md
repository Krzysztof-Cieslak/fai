# Fai — Design Memory

The durable design rationale for Fai: the **locked decisions** and
the **standing risks** — the "why" behind the code. Read it alongside
`AGENTS.md`, which carries the project conventions and a summary table of the
locked decisions.

- Conventions, repository layout, coding standards: `AGENTS.md`.
- CLI surface and the daemon protocol: `docs/CLI.md`.
- Error-code catalog: `docs/ERROR_CODES.md`.
- The language by example: the `samples/` directory.
- **Remaining and proposed work lives in the issue tracker**, not here.

`SystemHost.childIds` obtains the supervised child IDs in pipeline order
from the open process session. A caller can observe the operating system's
memory accounting while the children are paused, without adding measurement
work to the child program. Close expires the view across aliases; identifiers
can be reused after a child exits.

Runtime layout evidence comes from the exact static archive being exported.
The first compiler generation builds a Fai probe against that archive.
Its versioned raw-word interface exposes layout constants and the actual
assertion and allocation-counter flags. The probe retains ordered linker
arguments and selects import libraries by search order. Raw Cargo inputs
may be reused after a Fai edit; SDK manifests cover the current sources.

The public client is built by the current Fai compiler against the complete
SDK. It authenticates the installed tools and the standard sources before
starting a workspace. The daemon leases one retained worker per configuration
and uses independent workers for overlapping snapshots. A later request owns
the next retained revision. Editor restoration waits for the metadata lock
off the request loop and commits only a current generation after validating
its file observations. Open sources override disk text. Submitted commands
that can write or execute code are never automatically replayed.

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
| R11 | Snapshot protocol changes | Med | Med | Version worker messages and check the installed compiler identity. Keep query definitions independent of the transport. |
| R12 | Incremental-cache correctness (stale results → wrong diagnostics) | Med | High | Incremental-vs-clean **verifier** in CI; content-addressed keys stamped with compiler version + flags; determinism is a locked invariant. |
| R13 | Span/position instability collapses incrementality | Med | High | Position-independent item tree + spans in a side-table; edit-churn test asserts "add a comment → near-zero recompute". |
| R14 | Daemon lifecycle: stale/version-mismatch, spawn races, memory growth | Med | Med | Version handshake + auto-restart; version-stamped socket path + spawn-lock; LRU eviction + idle-timeout shutdown. `stop`/`restart` are synchronous — they block until the prior daemon's endpoint refuses connections, so `restart` spawns a genuinely fresh daemon instead of reattaching to the one still shutting down. The Windows spawn clears inheritance on the client's std handles so the detached daemon no longer holds them open; the daemon e2e suite runs on Windows CI. |
| R15 | JIT'd user code crashes/hangs the toolchain | Med | High | Run in an isolated **worker process** with timeouts/resource limits; the daemon survives worker death. `run` *and* `test` both supervise isolated workers (D63–D65, D103). |
| R16 | Large mutually-recursive SCCs reduce per-def granularity | Low | Med | SCCs computed from actual references (usually small); consider a lint for accidental large cycles. |
| R18 | The editor grammars (TextMate, tree-sitter) re-encode the lexer/parser and drift from the canonical `compiler/src/syntax` | Med | Low | The parser in `compiler/src/syntax` stays the single source of truth; grammars are highlighting/structure aids only, pinned with tests over `samples/` so drift fails CI. The TextMate grammar (in `editors/vscode/`) and its samples tokenization test (no `invalid`/unscoped spans) are realized (D103); the tree-sitter grammar (no `ERROR` nodes) remains a stretch goal to bound the dual-maintenance cost. Tracked in #31, #33 (#32 done). |

---

## Decision log

- **Suspended computations.** A constructor with a single `Unit -> …`
  field has no sibling whose finalizer could run when opening it. A
  private or opaque constructor also has a closed set of readers. A
  per-constructor query checks the resolved file for a capturing unary
  producer and for uses of each projected action. Only calls may read
  the action, including calls inside another suspension. A projection
  returned as a function must keep sharing its original closure: rebuilding
  it at every extraction would allocate in proportion to the number of
  aliases. Uncertain patterns, immediate constructor elimination or an
  exhausted analysis budget preserve the original representation. The
  query returns just the decision. Changing a producer body or its capture
  count within the same decision leaves the reader's instructions valid.

  Store a permanent reference to the lifted entry and one to fourteen
  uniform captures in a compact cell with the declared constructor tag.
  Passing the environment to the existing uniform entry keeps its types,
  row offsets and effects paired with the code. A private binding holds
  the whole state until the call or discard. Its owner can lend the state
  through return. One-field cells still carry ordinary callables; a final
  application can transfer a partial's prefix before entering the body.
  A known local one-field wrapper can still disappear. Whole-arm loop
  unpacking requires fixed widths and excludes these variable-width cells.
  A structural comparison checks tags first, then reaches the function
  diagnostic even when the two environments have different widths.

  A chain of single-capture actions needs only its next child during
  publication or destruction. Queuing the permanent entry at every link
  would make the native worklist grow with the chain. Check a compact
  child for immortality when queuing it would require more storage.
  Publication also needs room for the advancing child. When ordinary
  siblings already use spill storage, check its remaining capacity before
  reading another header. Shared owners still need their individual
  reference-count operations in the original order.

  [First-Order Laziness](https://doi.org/10.1145/3747530) motivates
  representing suspended work as data. Fai retains explicit demand and
  repeats the computation on each invocation. A shared pure stream can
  have several readers. I/O consumers must continue from each returned
  tail; reusing an old position can repeat an effect. The private
  `no-suspensions` control keeps ordinary closures throughout.

- **Storage for changing constructors.** Give a private loop a common
  payload width only when its first operation reads the state tag, the
  remaining uses project one or more fields, and each back-edge supplies
  its own single-use constructor. A tag-only match keeps its original
  release after the entry's unused arguments. `LoopFields` checks the
  represented parameter and every arm, including cases that can arrive
  only from a caller. It requires at least two different boxed widths,
  at most eight alternatives
  and at most eight uniform words. A declared Float needs a different
  layout. A type parameter always uses the uniform representation.

  The calling convention and closure lifetimes are fixed before the rewrite.
  Only the incoming case is unpacked. The new header carries the original
  tag, with Unit in unused positions of the owned product. The ordinary
  ownership pass and verifier account for every word. A combined low-bit
  test can skip a group of immediate releases; one pointer keeps all the
  releases in reverse order. Heap-wide padding would also charge every
  retained version and can displace a compatible reset from another type.
  A local group has neither cost. The heap layout, public surface and
  first-class entry stay unchanged. `no-loop-fields` restores the ordinary
  constructor loop without changing lowering or inference.

- `Dict` and `Set` updates use the zipper technique of [Lorenzen, Leijen
  and Swierstra, §4.1](https://doi.org/10.1145/3607840). They retain the
  weight-balanced rotation rules. The selected child slot stores a parent
  link, and a single-key edit changes every cached path size by the same
  amount. The search, minimum extraction, join descent and reconstructions
  all use tail loops. A padded pivot carries storage for the promoted key.
  Bulk joins recalculate sizes from both children after descending the
  heavier side. Their callers can still use recursion.
  A final direct call without a storage parameter can consume a freshly
  reconstructed argument. For loop arguments rebuilt on different edges,
  every reset yielding that token must have complete compact slot evidence
  before native code can store directly. A sole local owner transfers the
  fields and clears the count, retaining size metadata for a possible free.
  Shared and immortal inputs take the runtime path.

- An ordered difference consumed only by `Set.toList` can use one shared
  standard-library worker. It prepends keys from high to low, preserving the
  left operand's values and ascending output. Equal roots delimit independent
  subtrees. A single exclusion searches one path; a left subtree of at most
  16 nodes can use membership probes. Larger mismatches split the left tree
  and pass the result list between the two ranges. This bounds repeated
  searches and requires no explicit cursor stacks. The typed rule uses the
  existing collection budget and requires scalar keys: comparison paths and
  discarded key lifetimes can differ. A final adjacent binding must have one
  read, including captures. Both arguments keep their original evaluation
  positions. A retained difference still has the ordinary tree shape.

- Ordered key and value projections consume entries from least to greatest,
  then reverse their private list. Hash projections prepend entries from
  low to high slots. Neither needs temporary key/value pairs. Hash folds
  visit high slots first to match `toList`, including after deletions.
  Reading the table across callbacks can retain its contents, so the
  compiler selects that worker only at saturated calls with proven
  resource-free entries. Other folds transfer the individual items
  through the ordinary list, preserving observable last uses.
  For an explicit `List.foldl` over a hash enumeration, the compiler checks
  both private constructor layouts before generating a descending loop.
  The table expression stays at its original site, including at a single-use
  binding before callback and seed evaluation. A destructuring callback
  can take the two entry fields directly. The bucket array and the entry's
  generic payloads have uniform slots, even when the payload is a Float.
  The memory query uses this evidence to rule out projection boxes.
  A whole-value use receives a normal tuple with independent ownership.
  Shared lists retain their original construction.
  The accumulator may need exclusive ownership of the buckets. A seed
  containing the table type can alias the source, even via a different
  binding or a record field. The standard empty seed is independent.
  Between a binding and its fold, another use of the same table type can
  require the original buckets for an update. Retaining an entry can also
  force a copy of an entire list, array, string or byte buffer when a callback
  consumes it. Those entries require a separate check for read-only use.

- An ordered `List.foldl` loop can specialize a known two-argument callback
  without a totality proof when the complete list is already available.
  The producer keeps its own evaluation and fusion rules. The loop owns
  the cursor, reads the two uniform cons fields, releases the link and
  passes the accumulator and head to the step. A Float head is boxed.
  A named step's declared accumulator type determines whether a number
  travels in a scalar register. A generic parameter keeps the existing
  owner, even at a concrete Float or full-width Int call.
  A named reader can borrow an item across an effect that observes a
  sibling resource. Keep its direct call unless the signature is pure
  and scalar. A literal replaces its lifted entry and retains that entry's
  helper budget, including the release point of an inlined projection.
  Split captures are materialized once before the seed. Private cells
  and repeated integer boxes have the same elimination opportunities
  at a loop back-edge as at an ordinary callback return.
  A straight-line pair construction can recycle the incoming cell.
  A branch that returns a constructed value can instead need a reset
  before the branch and a reconstruction in each return arm. Keep the
  shared fold when the lowered callback might lose this reuse.
  Limit new named steps to calls with a scalar accumulator or element.
  Generating a separate object for every uniform pair of operands also
  slows unrelated relinks. A small literal can eliminate its lifted entry
  and remains eligible independently of the scalar test.
  Limit new sites per definition before requesting remote callback facts.
  A remote step can change from total to trapping without invalidating
  this traversal when its convention and primitive wrapper stay the same.
  Give these sites priority over partially applied steps. For `step k`,
  require one local value with a known resource-free type and an arity-three
  target. A known target alone says nothing about which execution created
  the closure. Carry the actual local from this invocation in an invariant
  loop parameter. Adapt it once to the declared parameter representation;
  the seed and list still read the caller's original bindings. Keep the
  existing direct entry and its borrowing convention. Computed prefixes,
  multiple saved arguments and unknown lifetimes retain normal application.

- Complete adjacent applications after computing loans and escape facts.
  For `x |> f k`, lowering a direct call too early can propagate a loan
  through the caller: an argument that should be finalized before the
  next effect then survives until return. Use only a global with one use,
  a partial consumed solely by the next application in that block, and
  an existing direct entry consuming every uniform word. Keep all operand
  evaluations where they were. A matching immediate decode can take an
  Int/state pair directly. Other result conversions, reuse parameters,
  hidden offsets, borrowed arguments and unresolved targets keep their
  original calls. A body edit that changes a callee's loan changes its
  convention and invalidates the caller's ownership decision.

- In a recursive group with at most one group call on each path, invocations
  form a chain. Only its terminal invocation can execute regions that neither
  reach a group call nor follow one. The cost and evidence passes use both
  directions of the region graph. Multiple calls on one path, or a group
  call inside an existing loop, keep the repeated bound for the whole group.
  Recursive stack growth, callbacks and deallocation remain separate.
- Inspecting a field solely for structural comparison or hashing can leave
  the original root available to a subsequent call. The ownership schedule
  must show that no alias remains when control enters a callee. An unaliased
  fresh constructor records the positions of immediate fields for a compatible
  child projection. Other fields can still be shared. This distinction lets
  the memory query follow a singleton through a merge without assuming that
  an arbitrary newly constructed parent owns its entire graph.

- Shape-preserving maps can use tail recursion modulo reusable contexts
  ([Lorenzen, Leijen and Swierstra, §3](https://doi.org/10.1145/3607840)).
  Each supported arm rebuilds its own constructor with recursive results in
  field order. Each cell has up to eight uniform slots. An unchanged integer
  field keeps its original word. An ignored Unit field can provide padding.
  A nested single-constructor product can provide a second linked cell:
  the enclosing node saves the parent link in the product's slot and the
  product remembers that node in the current child's slot. These are separate
  credits, as in Appendix D. A raw Float sibling, a duplicated child,
  a changing callback or an unsupported computation retains ordinary recursion.

  A private descending loop replaces the first child with a parent link.
  On each return, the second loop runs the next callbacks, then moves the
  link to the next child or restores the original constructor. Consecutive
  private tags identify each visit across all participating arms. Code
  growth is limited to 16 visits and 128 total field positions across
  their reconstructions. A raw count of remaining visits and groups of
  callbacks after the last child distinguishes the final application:
  consuming a partial can release saved arguments inside its body.
  The ownership verifier and bootstrap checker trace the sole entrance to
  each tag handler. They check each count adjustment against the remaining
  siblings and any postorder calls, including the decrement before the
  final group tests whether to pass Unit to its continuation.
  Native code can transfer all the slots of a compact local owner and reuse
  its shell within the same block. Shared or immortal inputs take the checked
  runtime path. The memory query follows exclusive input descendants and
  private frames separately. No proof of exclusivity passes to a callback's
  result. This covers both user trees and `Dict.map`.

- Postorder computations can use the general transformation in
  [FP² §3.1 and Appendix D](https://doi.org/10.1145/3607840).
  A backward walk over typed ANF finds the registers live after each
  recursive call. Invariant arguments remain in the loop. A suspension
  needs one link per compact input cell plus room for the remaining values.
  Literal numbers and immediates can be rematerialized. Each resume point
  pairs the actual stored registers with fresh bindings of the same layout.
  The scalar bitmap excludes raw slots from reference counting, so an Int
  can travel by bitcast even outside the tagged range. No user data layout
  changes. Only private, verified links can reach the return dispatcher.
  The compiler and the independent snapshot checker trace the loads back
  to the corresponding stores and the next cursor back to its input field.
  A tail visit inherits the parent directly. An inlined helper can spend
  the last frame's storage on a result in one branch and free it in another.
  The planner bounds each traversal to 16 return points and 128 field
  positions. If one visit fails the proof, the original lowering remains
  available, including any existing partial sum or tail loops.

  A nested pattern can finish reading one inner product while the parent
  still owns it. Borrow inference can then lend that product, and dropping
  an acquired reference could not recover its storage either. `ReturnPaths`
  checks the last read of every ancestor on a recursive path, even one
  that supplies no storage. On resource-free inputs it can group the
  leading field and tag reads by parent, preserving their dependencies.
  It checks the resulting order again. Calls and other operations stay
  in place. A path requiring unsafe movement keeps its original calls.

  A traversal can carry an invariant callback separately. The live set
  at a call says whether the suspended continuation needs that callback.
  A counter tracks exactly those pending uses. Returning from one child
  and starting another can leave the count unchanged. A leaf or a final
  group of applications transfers Unit to the return path when the count
  reaches zero. This lets a partially applied callback release its captured
  owners inside its final call. Escape analysis checks the arity of each
  application, including those reached only on return.
  Other unchanged arguments can keep a loan from the caller. Borrow
  inference combines the read and forwarding requirements of every
  corresponding header slot. A consuming use, even in one return block,
  requires an owner. Both verification paths check the complete alias set.

  A same-file recursive group can use one dispatcher with a separate
  descending header per definition. Selection uses the source reference
  component, including signed calls, then checks that the remaining
  direct visits still connect every member. An immediately returned
  sibling call transfers its existing parent to the target header. Each
  entry retains its signature and has a separate copy of the group, with
  fresh register identities and no lifted environments. The size limit
  charges all copies and permits at most four members. One query decides
  the group before borrowing or native call-graph analysis. A changed body
  invalidates all affected copies. An unchanged rejection cuts off there.

  A complete read of a private return cell can move its owned words and
  scalar bits together. The generated code checks the full header expected
  by that handler, including its one local reference, before any transfer.
  The only producers are private dynamic constructions with a verified
  link. No user input can enter that path. A matching reconstruction can
  replace the tag and bitmap in place. A final scalar pop releases the
  empty storage after the transfer. Sparse reads and incompatible
  reconstructions keep the usual ownership steps.

  A binary reduction whose handlers each move both fields and only
  rebuild private links can reserve 32 rows in the current native frame.
  Each row uses the checked compact layout. A null reset can extend this
  prefix from the empty link or the preceding row. A tagged byte count
  represents the prefix length. The dispatcher checks the offset before
  addressing a row, and only a heap owner is passed to the deallocator.
  No frame address travels in a Fai value. An owned input cell or overflow
  can have a prefix as its parent, but deeper calls then use ordinary
  storage until the prefix is reached again. The unconditional heap bound
  still allows repeated allocations.

  A small integer reader with one sibling return and at most one
  subsequent scalar return can also borrow the input graph. An atomic
  header read must establish at least two local references, excluding
  published and permanent counts. The entry releases its reference and
  reads through the remaining owner. All other arguments and the result
  are raw integers. Only projections, tag tests, scalar operations and
  private rows are allowed, so no code can release the other owner while
  the reader runs. The extra loop is limited to 64 blocks and steps in
  total. Reaching 32 pending rows transfers to the original loop at the
  current cursor. Each row's full header distinguishes a saved sibling
  from raw bits. The cursor and each sibling acquire one owner, including
  repeated references to the same subtree. No visit runs twice.

  `ReturnSum` checks the ordered visits of a binary Int reduction. Each
  recursive branch must add the two results, with only invariant or literal
  Int contributions to the first result. With an incoming total `k`, a
  subtree returns `k + f tree`. The first child inherits `k`; its return
  adds any contributions and passes the new total to the second child in
  tail position. A leaf adds its result to the incoming total. Wrapping
  addition is associative; no operand evaluation moves. The verifier
  checks the zero seed, the extra raw slot on descent, each leaf addition
  and each step into a second child. A repeated result, other arithmetic
  or Float addition keeps the original return contexts.

  A conditional tail visit can follow a single suspension. Its handler
  tests the returned Bool or an Int comparison. One edge returns that
  value or a literal; the other immediately visits the saved sibling.
  Both edges have a single predecessor. The remaining child must come
  from a different path in the input. An early return can release that
  child before the callback, so even an effectful predicate requires
  evidence that all input alternatives are free of resource lifetimes.
  A possible sibling visit counts as a pending callback demand. Both
  taking and skipping it discharge that demand. Only the call path
  forwards the child. Each path retains the enclosing link.

- A fold over a user tree can use the same context technique when it
  threads a uniform accumulator through two children in either order.
  The first child supplies the state for an optional callback, the second
  runs in tail position. A frame stores the parent link in the first
  child's slot and Unit in ignored slots. A verified handoff permits the
  final leaf to consume the last callback owner. Its guarded entry address
  stays live across both loop headers.

  In native code a null reset within the first 32 pending levels can save
  the fields in a fixed block of up to 2 KiB. A private immediate carries
  the nonzero tag, and the checked depth locates the row. The zero tag
  ends the traversal. A heap link still owns its fields. The verifier
  checks the depth updates, tag dispatch, padding, unique field transfers
  and the origin of both child and parent. On deeper shared paths one
  temporary cell per pending branch can be needed. This preserves the
  traversal stack bound for arbitrary skew. Standard balanced readers
  retain their unconditional traversal allocation bounds.

- Both traversal loops forward the original callback in their first slot.
  Escape analysis includes every use of that slot, including the joins
  that can receive Unit after the last call. A caller can keep a closure
  or partial application in its own frame when every invocation supplies
  enough arguments and no path retains the function. A value stored in
  a constructor or transferred through a different slot still escapes.
  A local callback created inside a loop cannot use this forwarding rule:
  its frame slot could be overwritten by the next iteration.

- A direct match that passes every popped field once and in order to the
  opposite deque push or the matching priority-queue insertion can use an
  internal library operation. Each worker runs the same removal and insertion
  in order, including the direction reset at two deque elements and priority
  comparisons on ties. The deque's three-slot `Room` contains only padding.
  It carries the released storage through a carry without extending an element's
  lifetime. Existing ownership checks recycle the cell or copy shared paths.
  No raw reuse token crosses a Fai value boundary. A changed item, a second
  observation, a possible resource or a prefix with effects or traps excludes
  the rewrite.

- A direct pop can deliver a presence tag and the uniform fields of its
  optional pair or triple. The native convention follows the declared
  collection and element types, including for a polymorphic producer.
  Absent lanes contain Unit. A direct consumer can unpack a resource-free
  instantiation when every arm tests presence or reads individual fields.
  Other consumers recover the usual tuple pointer
  on the present path; the first-class bridge also restores `Some`.
  A pair of collections of the same input type can use the existing owned
  pair convention. Repeated references to a named split share one tuple,
  including through captures. A materialized pair of two immediate `1`
  words, such as two empty lists, can reuse one permanent compact value.
  Other pairs transfer both owners into their own cell. A final register
  pack lets the chosen branch use a compatible reset for a returned field.
  Both layouts preserve a matching product parameter's reuse opportunity
  and leave callback and resource observations ordered.

- `List.partition` reverses the spine, then transfers each link into one of
  two accumulators. The callback runs from the last element to the first,
  matching the original recursive evaluation order. The last invocation
  receives the remaining predicate owner, preserving the release point of
  partially applied arguments inside that call. Both output lists are
  stable. Reverse copies the shared part of the spine, leaving the new links
  available for reuse during the second pass.

- Structural operations walk borrowed payloads iteratively. A comparison
  resumes only after an equal child and saves a cursor only for an unfinished
  suffix. This preserves short-circuiting, including the point at which
  polymorphic comparisons reject functions. Hashing keeps the accumulated
  hash of each parent so finalization order and hash-table iteration stay
  identical. Both walks use fixed native stack space and spill deep pending
  work to temporary native storage. Flat list comparison saves no cursors.

- `Vector 'a` is a persistent 32-way radix tree built from ordinary Fai
  values. Each branch stores the element count, child shift, leading gap
  and child array. Complete inner children occupy regular powers of 32.
  Slices trim just the two edges and collapse excess root levels, including
  a short range spanning a large boundary. Reversal exchanges leading and
  trailing gaps. Concatenation walks right-hand leaves and shares those
  that align; other leaves fill a partial buffer before starting another.
  Updating a path first replaces each selected child with `Empty`, then
  descends with the detached owner. An alias keeps the original path alive.
  Pop clears unused branch slots and replaces surplus leaf slots with the
  first surviving item. A write to slot zero refreshes these references,
  so padding never keeps a removed value alive. Callbacks see only the
  logical elements. Shape and padding affect structural equality, so compare
  `toArray` results for content equality. `forall` and `Test.vector` generate
  and shrink through `fromList`.
  A push immediately consumed by pop uses the right edge's physical end,
  including the leading gap. At a full root, shrink and compaction would
  discard the entire new level. Existing spare slots would regain their
  original contents. In either case the worker can return the original
  tree. Otherwise it extends only the first array that needs a new padding
  slot, copying shared paths as usual. An intermediate vector observed
  elsewhere still materializes. Separate direct and piped worker entries
  preserve operand order and the generic calling convention.

- `Deque 'a` adapts the padded finger tree in [Lorenzen, Leijen and
  Swierstra, §4.3](https://doi.org/10.1145/3607840) to both ends. An outer
  digit holds ordinary elements; inner digits hold perfect binary blocks of
  equal height. This keeps the recursive types regular. Two single fingers
  share one node and a saved cell. Otherwise digits of combined length `d`
  need one parent, two digit cells and `d - 3` nearby spares. A carry spends a
  spare on a pair; borrowing reverses the transfer. The middle contains `m`
  pairs in an `m`-item tree, so the tree holds exactly one three-slot cell per
  element. A nonempty wrapper holds length, direction and tree. A cascade
  needs logarithmic stack; an unshared path can recycle cells at every level.
  A retained version shares untouched blocks. Reversal exchanges the logical
  ends, and callbacks observe logical order. Compare `toList` results when
  only contents matter. Property tests draw and shrink logical lists.
  `append` consumes the shorter input, visiting the left input backwards
  on a tie. For a level with digits of lengths `p` and `q` in visit order,
  the first takes its own cell, the parent if `p > 1`, and a spare if
  `p = 3`. The last takes its own cell and the remaining `q - 1` cells.
  Each inner pair splits its incoming storage and its own cell between its
  children. A direct `filter` can perform the same traversal on resource-free
  elements, keeping the predicate with the output tree until the last step.
  Unknown lifetimes keep the original fold and release order.
  A compact reconstruction of up to four immediate constants can select a
  permanent literal when a shared input returns no token. A same-block
  projection proves the input width and header form. The result still needs
  ordinary counting and gives no evidence of uniqueness at later updates.
  Recursive destinations remain writable.

- `PriorityQueue 'p 'a` uses a leftist min-heap. Merge compares root priorities
  and unpacks the chosen root before recursing. A unique root can supply the
  six-slot node on return. Cached rank is one plus the right rank, bounded by
  the left rank plus one. Cached size includes duplicates and saturates at the
  maximum Int for exponentially shared self-merges. `fromList` merges adjacent
  heaps in rounds. Values need no ordering; a tuple priority can encode a
  tie-breaker. As with `Dict`, structural equality observes representation.
  Property generators build and shrink through logical entries. The query
  engine retains its private heap because its first build uses an older SDK.

- The compiler and launcher read checked application arguments. Both JIT
  and AOT expose only program arguments. Invalid native units return an error
  to checked readers and replacement characters to `Env.args`. Source snapshot
  verification reads regular-file permissions before trusting executable modes.

- `LocalHost.Local` exposes Unix-domain sockets and Windows named pipes as
  closeable capabilities. It owns byte transfers, with explicit partial writes,
  bounded reads and one outstanding stdin request. Applications choose framing,
  endpoint names, peer handshakes, retries and shutdown. `SystemHost` measures
  elapsed time relative to a process-local monotonic origin. The unkeyed BLAKE3
  primitive preserves existing workspace and package content identities.

- The public launcher is a standalone Fai executable built after the compiler
  kit. It can install, inspect and repair registrations with no selected
  compiler. The installed JSON inventory, project pins, transaction names and
  release archives retain their existing formats. It reads bounded USTAR and
  ZIP32 release archives in Fai, verifies every executable and SDK member, and
  acquires the shared registry and per-installation locks through `SystemHost`.

The [archived implementation notes](https://github.com/Krzysztof-Cieslak/fai-old/blob/0251d3f4a7010ca4dd35611c7898a506656c0069/docs/MEMORY.md) preserve the original
compiler-specific analysis, measurements and alternatives under the same
decision numbers. The compiler in this repository is maintained in Fai.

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

- An immediately partially applied `Array.map` callback can carry an
  already evaluated scalar local directly into the generated loop. The
  function must have exactly two parameters, with no initializer effect.
  Forward at most eight field offsets using ordinary call evidence.
  The source is evaluated once and remains materialized. Computed arguments,
  captures with resource lifetimes and returned functions keep the existing
  application boundary. A same-type map retains its slot transfer protocol.

- On x86-64 System V and AArch64 a monomorphic direct call may return two
  independently owned uniform tuple fields. Eligible fields are strings, bytes,
  lists, arrays, Prelude options and nested structural aggregates whose contents
  have no observable resource finalization. A matching pair parameter preserves
  the existing boxed return, allowing transfer or in-place reconstruction.
  Scalar conventions are unchanged. Direct callers own each result and release
  unused components. First-class wrappers rebuild a standard tuple. An exactly
  returned self-call can carry both owners through a loop under the scheduler.
  Native emission can transfer distinct final projections immediately before
  a register group's release. Each selected word already owns a reference;
  other words still drop in reverse layout order at that release. An intervening
  instruction, repeated projection or loan keeps its original acquisition.
  The same rule covers private local products and unpacked Result payloads.

- Direct calls may return monomorphic, resource-free `Result` values as a tag
  and uniform payload components. This extends aggregate scalar replacement
  across call boundaries without depending on callee bodies. Tuple and closed
  record payloads of two through seven uniform fields fit the eight-word native
  return budget. An immediately tested conditional can bind the same components
  locally across branches produced by eligible direct calls or constructors.
  A bounded scan checks branch tails. A local merge uses its own Result layout
  even inside a function returning a different shape. A selected result forwarded
  unchanged can instead flow directly into the function's return convention.
  Erased effect variables in arrows and forwarded through interfaces leave
  direct return layouts unchanged. Ordinary type parameters, hidden row offsets
  and resource-bearing payloads retain their existing restrictions.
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
  still have to pass. Incomplete declarations provide no evidence.
  Opaque application unions use their real Fai fields in the return proof;
  the external native ABI cannot provide a nominal union. Embedded opaque
  placeholders are excluded unless explicitly identified as values: URLs,
  calendar data and immutable text pairs. A text-pair table retains only an
  immutable pair list or text and integer offsets. Its native range builder
  validates those offsets and can return the tag and owned table or error
  through the same native Result convention as checked UTF-8 slices.
  Local constructor reduction and recursive cursor borrowing keep their
  separate visibility restrictions. A pure buffer builder with one concrete
  union input, one String or Bytes accumulator and scalar parameters may
  borrow the matched input for the call. The intact-value proof checks
  hidden application fields and nested options. It confers no loan on any
  descendant: ordinary projection and transfer decisions still apply.
  Constructing a wrapper-free `Some` from the borrowed root acquires a
  reference only on that branch. A back-edge, a whole-root call argument or
  an uncertain resource lifetime retains the ordinary calling convention.
  Resource-bearing
  results stay boxed: splitting a tag from its payload could otherwise release a
  resource before a later tag-only use. Generic and direct-Float payloads retain
  their established representation. Native foreign entries keep their original
  return transport, avoiding a redundant unpack/repack around host results.

- The layout query collects the positions of value parameters stored in any
  alternative of a transparent union. A nested application checks each
  required argument once, in the enclosing declaration's scope. A phantom
  argument can name a file. A stored function can own one through a capture,
  even when the function is pure. The standard `Dict` and `HashDict` have
  ordinary Fai storage and can use the same check, including every private
  alternative and occupied slot. Other opaque parameterized unions and
  declarations with effect parameters supply no proof.

  A recursive field of the same declaration with its own parameters in
  order repeats the same obligation. Every other field and alternative
  still needs checking. Changing arguments or crossing a cycle through
  another parameterized declaration stops the proof. A completed declaration
  leaves the active set before checking its arguments, so `Box (Box Int)`
  is finite. Each side gets 256 steps for types, alternatives and parameter
  positions. Physical aliases stay private. Only the decision for a complete
  result type enters the layout cache. Generic signatures still use their
  shared entry. The proof grants neither a loan nor permission to split the union.

  A returned tuple of two through seven scalar or nominal fields can use
  this proof for each intact union. Direct Float fields, nested products
  and containers retain the previous eligibility test. In a newly eligible
  tuple return, a record of four through seven uniform fields on the other
  side travels intact. This lets a parser transfer its value and cursor
  while forwarding errors without unpacking the record at each call.
  Opposite such a record, an intact union alone cannot use the additional
  dictionary evidence: the record reconstruction cost can exceed the
  savings from removing just one wrapper.

  The direct entry returns the union intact. An already boxed input can
  stay boxed for ordinary reads. Multiple stored uses share a single
  reconstruction. A matching Result parameter or callback result preserves
  a potential forwarded owner. A local choice can keep registers if each arm supplies
  them; otherwise it keeps the ordinary Result. Up to sixteen outer `Ok`
  and `Err` arms can test the tag once, retaining source order within each
  group. A saturated standard `Result.map` or `mapError` can pass through
  the original words when the layouts agree and its callback replaces a
  single word. Both operands
  evaluate first. Removing a construction or call preserves consumption
  of projected parameters, since unrelated siblings can have finalizers.
  At an actual tag-and-word return, a final map can also read a boxed
  input whose alternatives have independent resource-free evidence. A
  fresh constructor can supply the word directly, including a boxed Float.
  For a two-arm choice the input alone must create the join and both arms.
  Each arm ends by passing a single new Result to that join and has at most
  32 bindings. Both arms change together. A stored result of an inlined
  call keeps its existing cell until a real return requires separate words.
  `no-parameterized-results` disables the additional return decisions.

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
  build identities. `CHANGELOG.md` covers every compiler/runtime/tooling/std
  change using Keep a Changelog categories plus optional Highlights. Verification
  compares published notes with the changelog at the tagged commit. Source
  packages under `packages/` retain independent histories.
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
  Existence tests and span searches share request checks in the same order.
  An existence test returns a private nullary `Probe` value. The two Boolean
  answers and the fixed request errors map to permanent values in Fai; pattern
  compilation errors retain their dynamic messages and source spans.

- Compression is an optional source package over a minimal embedded native
  bridge, not a new effectful foreign boundary. Snapshots compare/hash by content
  and update only under exclusive ownership. Canonical independent-history 64 KiB
  encoder blocks keep comparable state bounded without replaying prior input;
  caller chunking does not alter encoded output. Synchronous encoding can
  borrow one Sirocco compressor per thread, resetting its history before
  every block. A level change rebuilds the encoder with the same tables and
  output window. A full flush ends each nonfinal block on a byte boundary.
  A bounded output window stays with the compressor; only the initialized
  prefix enters the snapshot's pending buffer. Scratch
  storage is independent of snapshot equality and accounting. Keep compressor
  construction and shared snapshot copies out of line: their large temporaries
  can otherwise force stack probes on every feed, committing pages on each
  connection's coroutine even when the worker reuses a compressor.
  The miniz_oxide decoder retains its fixed DEFLATE history and validates each
  gzip member. Compressed bytes can change across compiler versions.
  Limits are cumulative across members; streaming bytes are provisional until
  successful EOF validation.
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
  Validation checks native units before conversion, retaining the `Bytes`
  owner on success. Absolute-path queries borrow the bytes. Windows uses the
  platform parser for root semantics, including drive-relative spellings.

- A header presence test reads the names from either table representation
  and returns an immediate Boolean. ASCII names compare in place. Non-ASCII
  fields and queries keep full, context-sensitive lowercase mappings with
  native scratch. The byte equality primitive retains its operands through
  the existing constant-time comparison. Display widths travel as raw Ints
  until a uniform boundary requires boxing.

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

- Programs that act as launchers opt into `SystemHost.System`. Forwarding
  transfers the terminal and process arguments; detached children have no
  inherited standard streams. Setting the normal exit code preserves ordinary
  cleanup and leak checks. File locks are shared handles, and file digests
  use bounded memory. Version selection and inventory policy belong in Fai.
  A local `run --no-daemon` keeps its JIT worker in the caller's foreground
  process group. `runForeground` waits for the native exit or signal while
  retaining the parent for cleanup. Daemon workers retain isolated supervision.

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
- **D14 Incremental engine.** The Fai query engine records the dependencies actually
  requested by an evaluator. Distinguish verification of an existing answer from a
  change to that answer. A changed input invalidates only its readers; an equivalent
  result cuts off propagation. Definition and recursive-group keys, plus
  position-independent summaries, keep private edits local.
  When a new dependency needs other new queries, insert them in completion
  order after their dependencies and before the existing reader. If that
  order cannot be established, resume on the ordinary demand stack.
  Resolve files against the module names they can use, retaining the full
  directory for editor completion. Native recursive groups are computed
  within strongly connected components of the resolved module graph.
  Signature queries follow type aliases and effect atoms. Inference and
  native layouts use the package facts reachable through module bindings
  and re-exports, including indirect results and complete cycles. Keep the
  full environment for unscoped or very wide selections. A type change
  rechecks the relevant layout proofs before reprocessing typed bodies.
  A functional source scan projects syntax and upper-case names separately.
  The scan reads the source bytes even for equal-width edits. The parser
  consumes the layout array; editable sources keep their raw tokens for
  formatting and navigation. A request for a standard module's tokens can
  materialize them separately. Token retention has no bearing on source trust.

- **D15 Runtime topology.** Keep a warm compiler workspace behind the thin client.
  Native services provide local byte streams. The Fai tools handle length-prefixed
  MessagePack framing, command policy and editor requests. See [the CLI
  protocol](CLI.md) for the handshake, versioning, lifetimes and request formats.

- **D16 Execution.** Use Cranelift JIT workers for `run`, `test` and contracts.
  Supervision protects the client and daemon from program crashes and timeouts.
  Programs retain their OS authority. `build` emits native objects and invokes the
  host linker.

- **D17 Caching.** The installation identity isolates executable and SDK revisions.
  `ObjectStore` uses the emitted instruction batch and tool identity to index
  immutable native objects. Warm and clean checks must produce equivalent answers.

- **D18 Code intelligence.** Read-only `fai query` and the language server share the
  compiler's document index. Resolve positions against the same source revision that
  supplied the result. See [CLI](CLI.md) for command and JSON contracts.

- **D19 Edition & toolchain:** Rust **edition 2024**, toolchain pinned to
  `1.96.0` (`rust-toolchain.toml`); `resolver = "3"`; `Cargo.lock` committed.
  Canonical formatting pinned via `rustfmt.toml` (`use_small_heuristics = "Max"`).
- **D20 Lints.** Native code follows the checked workspace lints. Keep unsafe
  operations limited to documented runtime, system and code generation boundaries. Fai
  sources must pass canonical formatting and type checking with their frozen package
  graphs.

- **D21 Diagnostic codes.** Codes are stable public identifiers allocated by phase.
  The host reads [the public catalogue](ERROR_CODES.md). Tests check format,
  uniqueness, phase, native descriptions and compiler emissions; retain retired codes
  to prevent reuse.

- **D22 Spans and source authority.** Maintain half-open UTF-8 byte ranges and convert
  positions only at a client boundary. The host registry distinguishes embedded
  sources, project sources and overlays. A filename alone cannot grant a capability or
  primitive access.

- **D23 Diagnostic flow.** Preserve errors and warnings as structured values through
  analysis. Bind them to source locations in the current revision before rendering
  human output, JSON, JUnit or LSP diagnostics. Never reuse an earlier revision's byte
  offsets after a source edit.

- **D24 Database ownership.** A Fai `SourceView` snapshot holds synchronized file
  inputs and package environments. The incremental compiler owns its typed query
  database in Fai. Immutable snapshots allow cancellation and retry while retaining
  the last valid revision for readers.

- **D25 Client boundary.** The Fai client verifies a single installation and
  transfers command facts, streams and project snapshots. Fai owns the command grammar
  and report rendering. Input and execution errors remain distinguishable across the
  transport.

- **D26 Name identity.** Use scoped module, package and definition keys. Preserve
  source spelling for diagnostics and resolve qualified names before comparing their
  identities. Compiler indices are local to the arena and revision that allocated
  them.

- **D27 Syntax and invalidation.** Separate declaration identity and structural
  summaries from source positions. Comments and layout changes can refresh displayed
  ranges while preserving equivalent semantic inputs.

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
- **D30 Parser and syntax trees.** Use recursive descent for declarations and a
  precedence parser for expressions. Track both grammar recursion and syntax tree
  depth, including iterative application, operator and field chains. Recover at the
  next declaration after a nesting error. Syntax nodes use per-file arena indices and
  retain source spans.

- **D31 Comments:** attached **fine-grained to all nodes** via a per-category
  side-table keyed by node id (no node-struct bloat), placed Prettier-style
  (enclosing node → preceding/following sibling → same-line ⇒ trailing, own-line
  ⇒ leading, none ⇒ dangling). In the canonical formatter an **own-line comment
  forces its surrounding group to break**, so a commented construct never
  collapses. Doc is *derived* from leading `///` entries.
- **D32 Formatting.** `compiler/src/format` prints a canonical form from parsed
  syntax, token spellings and trivia. Keep trailing comments next to their constructs
  and preserve meaning on reparse. A file with syntax errors stays unchanged.

- **D33 Front-end queries.** The compiler memoizes syntax, declaration summaries, name
  resolution and inferred groups. Text identity must distinguish edits even when token
  kinds and spans agree. Read source positions from the current file when publishing
  answers.

- **D34 Checking and formatting.** Both commands select a workspace revision through
  the installed compiler. `fmt --check` never writes. `check --no-examples` performs
  analysis only; ordinary `check` also runs closed examples.

- **D35 Executable samples.** Keep the language examples as standalone Fai sources.
  Exercise formatting, checking and contracts in their declared scopes. Dedicated test
  roots use named cases. Fixtures with deliberately invalid inputs stay outside those
  scopes.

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
- **D39 The signature boundary.** Resolve cross-module uses through declared
  signatures. Private body edits leave these signatures unchanged, so callers can
  reuse their inferred types. Check query traces and compare answers with a fresh
  workspace after both private and exported edits.
- **D40 SCC granularity:** within a module, a signature **cuts** a dependency
  edge, so only signature-less bindings can form a cycle; such cycles are always
  intra-module, so SCCs are computed **per file**. An SCC is the
  inference cache unit; recursion inside a signature-less SCC is monomorphic,
  then generalized.
  Cross-file references use only declared signatures. If an export is missing
  its signature, callers receive an error scheme rather than recursively
  inferring its body across files; checking the declaration still emits the
  located `FAI3003`. The same boundary applies to expression-type, local-type,
  effect, and contract inference, preserving recovery for malformed import cycles
  and early cutoff even while signatures are missing.
- **D41 Type representation.** Use a shared graph with typed variable identities, an
  occurs check, path compression and level-based generalization. Record and effect
  rows carry their own constraints. Preserve variable sharing when reading back types
  for diagnostics.

- **D42 Operators:** `++` is **String-only** (lists use the prelude `append`);
  `::` is cons; `|>`/`>>` are pipe/compose; comparison is `Ord`, equality is
  `Eq`, arithmetic is `Num`. The overloaded operators are std interface methods
  (D75) — a monomorphic use lowers to the direct primitive, so concrete-type
  operators pay no dictionary cost.
- **D43 Prelude visibility.** Auto-import the Prelude. Reference other standard
  modules by qualified path. The loader assigns a trusted identity to each standard
  source; user names and disk paths cannot create this identity.

- **D44 Navigation.** Build navigation from typed, resolved definitions in the Fai
  workspace. Definitions, references, type inspection and completion share a revision,
  with an explicit source map for converting client coordinates.

- **D45 Capability declarations.** The standard interfaces and instances define the
  runtime surface. Native host calls are reached through trusted declarations. The
  current public effect rules are recorded in the language guide.

- **D46 Execution worker.** Compile `run` to an image containing the selected
  definitions, runtime initializer, entry, native library inputs and application
  arguments. Pass the image to the verified adapter in a separate process. Compilation
  failure prevents execution.

- **D47 Native objects.** Demand native batches per definition, including generated
  loops and caller-visible layout facts. Check the object format, target and cache key
  before reuse. Equivalent instructions can reuse unchanged objects across revisions.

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
- **D52 Typed core.** `compiler/src/core` lowers source expressions in strict
  evaluation order, with explicit targets and physical representations. A-normal
  bindings and block parameters expose transfers to ownership analysis. The Fai
  emitter constructs low-level operations for the Cranelift adapter.

- **D53 Program entry.** Select the entry from an executable scope or a standalone
  module. Check the runtime builder, main argument and Unit result before emission.
  Reachability includes the launcher, lifted functions and generated definitions.

- **D54 Runtime SDK.** The native SDK exporter packages the runtime archive, ordered
  linker flags, bundled import libraries, ABI layout and standard sources. Verify the
  kit as a unit. A relocated installation can link applications without the compiler's
  Cargo build tree.

- **D55 Backend diagnostics and ABI.** Preserve the `FAI7xxx` range for native
  diagnostics. Verify typed representations, field offsets, calling conventions and
  ownership before emitting instruction batches. Runtime ABI changes require matching
  consumer checks.

- **D56 Persistent object cache.** The cache key includes the compiler, target,
  adapter, SDK and emitted operations. Check payload integrity on reads. Concurrent
  writers publish complete entries and can keep an existing identical object; a
  corrupt entry must be rebuilt. Mutable working files are never the authoritative
  object.

- **D57 Daemon concurrency.** Each request owns a synchronized snapshot and a
  compiler worker. Overlapping reads can complete independently. A generation
  check prevents an older completion from replacing a newer warm workspace.
  Each worker retains at most one additional query database, separating
  package selections with test sources from those without. Retained source
  keys always refer to the last accepted snapshot. On a switch, reconcile
  the complete validated inputs, including package bindings and removals,
  with the other database. Only the active session owns native artifacts.
  Do not replay an effectful operation whose submission outcome is uncertain.

- **D58 Transport.** `LocalHost` uses Unix-domain sockets with mode `0600` or
  Windows named pipes via `interprocess`. Windows reserves a full 64 KiB
  write in each direction. `LocalFrames` and `MessagePack` encode the `u32`
  little-endian length and tagged messages. Endpoint names incorporate the
  canonical workspace root, compiler version and whole-tool build identity.
  An advisory lock serializes endpoint creation and stale socket recovery
  (probe, unlink, rebind). The daemon releases it after retiring the endpoint.
- **D59 Command replies.** The Fai tools render output from coordinates resolved in
  the matching workspace snapshot. The Fai client and daemon exchange rendered byte
  streams and exit status. Program output and test progress have their own streaming
  frames. See [CLI](CLI.md) for framing and schemas.

- **D60 Daemon detachment & lifecycle.** The client starts `__daemon-serve`
  with null standard streams through `SystemHost.detach`. Unix calls `setsid`
  before execution. Windows sets `DETACHED_PROCESS` and `CREATE_NEW_PROCESS_GROUP`.
  It clears inheritance on the parent's standard handles during forwarding and
  detached launch so an extra writer cannot hold a captured output pipe open.
  The daemon shuts down on `Shutdown` or after `FAI_DAEMON_IDLE_TIMEOUT`
  (default 600 seconds). Request admission and the idle decision share a lock.
  Preparation, execution, streaming and the final response count as active
  work. Tap subscribers remain passive after setup.
- **D61 File-state synchronization.** The Fai session registers additions, edits,
  removals and changes to package membership. Warm Fai workspaces can receive only
  changed source contents once the receiving side has the matching registry. A failed
  update must leave the previous snapshot valid.

- **D62 Command routing.** The client selects the owning project and installed
  compiler before contacting a daemon. Commands can use a warm workspace or request a
  fresh one with `--no-daemon`. An unavailable daemon permits local execution before
  submission. If an effectful request may already have run, report `FAI0008` without
  replay.

- **D63 Warm execution.** The daemon can reuse checked and encoded worker units across
  commands. Supervise a fresh adapter process for execution, with explicit program
  arguments and ordered output. Release the compiler snapshot before waiting for the
  program.

- **D64 Run supervision.** The daemon starts a `ProcessHost` session with piped
  standard streams. It sends `Output` frames and grants one input credit at a
  time. A disconnect stops the process even after input EOF. The supervisor
  enforces `FAI_RUN_TIMEOUT_MS` (default 300 seconds, exit `124`).
  `--no-daemon` uses `SystemHost.runForeground` with inherited streams so an
  interactive program retains access to the controlling terminal.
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

- **D66 Algebraic data types.** A union has a nominal identity and constructor tags in
  source order. Instantiate the union parameters together across each constructor's
  payload and result. Nullary alternatives can use immediate values. Keep ordinary
  structural comparison independent of physical layout.

- **D67 Resolution identity.** Resolve a constructor in its declaring package and
  module, including nested qualifications. Preserve its declaring identity when
  imported or re-exported. A local binding can shadow a visible name without changing
  any already resolved references.

- **D68 Record rows.** Sort structural record labels canonically and enforce lacks
  constraints through row unification. Closed annotations require exactly the stated
  fields. An open parameter accepts additional fields and its named tail can preserve
  them in a result. Generalize row variables only at sound binding boundaries.

- **D69 Patterns and records in the core.** Preserve strict evaluation of the
  scrutinee, constructor checks and conditional projections. Precompute field
  positions for closed shapes, and supply offset evidence for open rows. Reuse the
  checked control-flow graph for ownership and native code.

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
  - Collection readers also work without caller fusion. Integer sums keep
    a typed accumulator through the loop, so first-class calls can box only
    the final result. Prefix drops return a live cursor directly. Subset
    checks split ordered trees at matching roots. Where roots differ, an
    in-order walk captures the searched tree so membership calls borrow
    their paths. Hash sets scan occupied slots backwards in `toList` order.
- **D72 Field-access code generation.** A closed record uses canonical sorted labels
  and a known slot offset. Thread row offsets as leading evidence for polymorphic
  uses, including partial applications and forwarding calls. Preserve scalar-slot
  conversion and lifetime rules at uniform boundaries.

- **D73 Standard-library identity.** Use actual Fai modules in `std/`, with one
  auto-imported Prelude and qualified operations elsewhere. The native registry embeds
  the sources. `Library.fai` authenticates the SDK modules before granting access to
  primitive names. Update the checked digests and run the full contract suite whenever
  a standard module changes.

- **D74 Private primitives.** Standard modules can refer to runtime intrinsics as
  `Prim.<name>`. Other files receive `FAI2014`. Publish ordinary wrappers such as
  `Int.toString`. Eliminate the wrapper only for a saturated call to a recognized
  definition, preserving evaluation order and the primitive's argument ownership.
  Integer bit operations, numeric conversions, square roots and byte reads
  use the same raw operations inside the wrapper. The first-class bridge
  still owns its uniform arguments and result. A successful byte load gives
  its result a range of 0 through 255; the index and length retain their
  full-width conversions.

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

- **D76 Precise reference counting.** Insert ownership operations after lowering. Each
  consuming use transfers an owner; later users require an acquisition. Keep a loan's
  root alive through every read and acquire escaping fields before releasing the
  parent. Verify every outgoing edge independently. A release cannot move across an
  observable resource lifetime.

- **D77 Storage reuse.** A reset consumes the last local owner of a projected cell. A
  matching construction may use its storage when the runtime confirms uniqueness and
  layout. Aliases preserve value semantics through ordinary allocation. On each
  reachable path consume, forward or free every reuse token exactly once. Exercise
  this rule with unique and shared inputs and malformed schedules.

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

- **D79 Argument borrowing.** Record inspection and transfer separately at direct
  calls. A loan cannot pay for a transfer or outlive its root. Preserve the ordinary
  owned entry for first-class uses. Compute recursive call facts to a bounded fixed
  point.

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
  For `Test.list` and recursive list fields, each generator call receives
  the previous result's seed. Pass the seed and a reversed list directly
  to the next iteration. The final reversal reuses the private links.
  This bounds stack use independently of list length while preserving
  element order, size budgets, empty draws and the final seed.
  A zero length returns immediately. Even at a positive size, the length
  draw can select an empty list and advance the seed exactly once.
  `Test.string` carries a growing prefix and the next seed. Each character
  is drawn once, in order. Appending into the private prefix avoids both
  a pending frame per character and repeated copying of long suffixes.
  For more than 16 characters the final join sizes the result to the draw,
  so a retained collection does not keep every prefix's growth capacity.
- **D81 `forall` binder types.** Resolve a binder as a local variable and infer
  its type together with the contract body. Default remaining unconstrained type
  variables to `Int` before synthesizing the harness. This gives the generator
  a concrete type that supports structural equality and comparison.
- **D82 Contract synthesis.** Fai's contract modules select how to generate, shrink
  and render each binder and synthesize an executable harness. Resolve Prelude
  families by identity. The trusted `Test` library implements the property runner; the
  host supplies supervision and transport.

- **D83 Contract execution.** Supervise inline examples, properties, suite discovery
  and named cases. Each selected case runs in an isolated worker; repeated programs
  can share verified native code. Discovery and test failures remain distinct, and a
  failing case cannot erase the results of other cases.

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
- **D86 Generation policy.** Deterministic by default (a fixed seed; a
  `--seed` flag overrides), 100 trials, size ramping `0..maxSize` with `Int` drawn
  from `[-size, size]` and `List` length ≤ size — bounded so `abs`/`clamp`-style
  laws hold (no `i64::MIN`/overflow surprises). Generators cover the primitives
  and built-in constructors via the std combinators (which the compiler composes).
  (`Char` was initially omitted while the native backend lacked it; it is now a
  native type with a generator, so a `Char` binder is runnable — see D107.)
- **D87 Per-type `Arbitrary` synthesis for records and ADTs.** A user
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
  (`Test.parenIfSpaced`). Instantiate the constructor's field types with the
  binder's concrete type arguments. The recursion budget and
  user-overridable generators are refined in D109.

Nested modules, qualified-type syntax, advanced code intelligence & the language
server:

- **D88 Nested modules.** A nested module groups declarations and adds a component to
  their qualified path. Resolve bare names lexically from the innermost module
  outwards. A file can see all its own nested members. Other files see public members,
  and internal members with the same origin. Visibility applies to members; a nested
  module takes no visibility marker.

- **D89 As-patterns `p as name`.** The keyword `as` introduces an
  alias pattern that matches `p` and also binds
  the whole matched value to `name`. It binds **looser than every other pattern
  form** (parsed at the top of the pattern grammar), so `(A | B) as w` and
  `(x :: xs) as w` alias the whole alternative/cons. The alias name is keyed by
  the as-pattern node for binding and typing (it has the scrutinee's type); the
  inner pattern is checked/compiled against the same value; exhaustiveness treats
  `p as name` exactly as `p`. As-patterns are allowed wherever a pattern is
  (match arms, `let`, parameters); `forall` binders stay plain variables.
  (Reserving `as` is safe — it appeared only in comments across the corpus.)

- **D90 Code-intelligence queries.** CLI and editor lookups share resolved names and
  typed document facts. Index both incoming references and outgoing calls. Return
  precise spans in the requested coordinate system and keep capability and type
  information attached to the relevant definition.

- **D91 Language server.** The Fai editor service owns request handling and document
  revisions. The native LSP host handles framing, workspace inputs, file identities
  and transport. Keep overlays authoritative during restoration; invalidate outdated
  work, negotiate UTF-8 or UTF-16 positions and publish diagnostics for affected open
  documents. Check rename operations on a speculative snapshot.

- **D92 Solver costs.** Share type graph nodes and avoid repeated traversal of already
  visited representatives. Exercise occurs checks, substitution and generalization
  with generated type laws and deterministic work bounds. Compare incremental answers
  against fresh inference after each edit.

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

- **D94 Borrowing primitive inputs.** Describe ownership per operand, keeping
  inspect-only arguments borrowed. Indexes and lengths can be consumed independently
  of the buffer. An operation returning part of a value must establish the result's
  owner before its borrowed input expires.

- **D95 Parallel native work.** Batch independent native misses in deterministic
  order. Keep compiler query states private to their revisions. The adapter can
  parallelize independent machine-code compilation while preserving the declared order
  of results.

- **D96 JIT code generation.** Build and verify the low-level program before executing
  it. Cache compatible worker code across repeated named tests, rebinding symbols and
  checking the current image in each process. Bound both stencil and machine-code
  storage.

- **D97 Daemon lifetime.** Limit retained work in long-lived sessions. Use the
  complete executable identity for daemon selection and verify a compatible handshake
  before serving requests. Track request counts and uptime without making elapsed time
  a correctness condition.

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

- **D99 Tail recursion and recursive constructors.** Turn eligible self-tail calls
  into simultaneous argument transfers on a loop edge. Preserve non-tail calls and
  evaluation order. A recursive construction can carry an empty destination slot when
  it belongs to a fresh, unpublished cell. Check the slot, ownership of the next
  arguments and the absence of spare tokens on every back-edge. Keep ordinary calls
  where the proof fails.

  For wrapping `Int`, the pending computation `a + b * v` composes with
  `x + k * v` to give `(a + b * x) + (b * k) * v`
  ([Leijen and Lorenzen, §4.6](https://doi.org/10.1017/S0956796825100117)).
  Seed a private join with zero and one, omitting the offset for a product.
  Limit recognition to 64 source nodes, one saturated self-call, evaluated
  coefficients and pure integer or resource-free list inputs. An immediately
  named result may occur once. Arguments and the terminal result remain
  strict even after multiplication by zero. No continuation is copied.
  A borrowed list cursor must follow the entire raw prefix on each jump.
  The usual borrowing summary still determines which callers need rebuilding.

- **D100 Interprocedural borrowing.** Propagate borrowing through direct calls,
  including mutually recursive definitions and module boundaries. An unchanged tail
  parameter may stay borrowed; a changing parameter needs an owner covering the
  next iteration. A changed borrowing summary invalidates affected callers.
  A small non-recursive reader can also expose a direct entry borrowing one
  additional parameter. A retained argument, capture or live ancestor through
  at most four uniform projections can supply that loan. Its availability is
  part of the calling convention. The ordinary entry remains responsible for
  last uses: projecting a field can release a native resource in a sibling
  before a subsequent effect. First-class calls keep that same entry.
  A pure accessor can offer a private entry returning a uniform word
  borrowed from one input. A path of up to four field or array loads
  establishes the origin. A wrapped integer index can be unpacked before
  a single jump. The parameter index determines the private symbol; the
  path remains local to the callee. The caller checks the original release
  schedule through every dependent use, including transfers by other
  operands of a call. Live ancestors can exclude impossible resets, but a
  call does not establish a structural recursion edge. The verifier checks
  the returned word against the promised parameter and the caller's loan
  against its actual argument. Partial and first-class calls return owners.
  For conditional callbacks and tail traversals, require a lowered same-file
  closure that retains the input before emitting a second entry. A captured
  array can own a uniform element and its projected fields. A changing
  parameter in this entry may only advance to its own direct uniform field
  on each self-tail edge. The caller owns the full chain through return.
  The compiler and the independent ownership reader both check the relation
  on every edge. A stored callback acquires an owner on the storing branch.
  When a unary closure forwards its argument and captures to a private
  helper, the additional inlining budget belongs only to that lifted body.
  The same helper may be reached during setup without any retained capture.
  A potentially resource-bearing input requires proof of a single intact
  transfer to a fresh record passed at once to a captured callback. A
  projected sibling requires the original call. Replacing direct calls
  with byte readers also preserves the caller's projection ownership facts
  so that an unrelated last-use resource cannot survive an extra effect.

- **D101 Inline releases.** Use the known storage layout to specialize local release
  paths. Keep tag, immortality and shared-count checks where applicable. The runtime
  owns the final destruction of descendants and resources.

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
- **D103 Supervised tests.** Streaming test events describe each selected case. Run
  the checked program in an isolated worker, distinguish an assertion failure, runtime
  fault and timeout, and resume with the next case. A lost reply after submission must
  not duplicate effects. The CLI and daemon use the same Fai report renderer.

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
  - **The grammar is a highlighting aid, pinned against drift.** `compiler/src/syntax`
    stays the single source of truth (R18). The grammar mirrors the lexer's
    dispatch order (the `'a'` char-literal vs `'a` type-variable rule, the three
    comment forms, `_`-separated/hex/oct/bin/float numerics, maximal-munch
    operators with the reserved `-> :: = | :` carved out, upper-vs-lower idents).
    A Node test tokenizes every `samples/*.fai` and fails on any `invalid` scope
    or any non-whitespace span left with only the root `source.fai` scope, so a
    lexer change that the grammar does not track breaks CI. Stronger golden token
    snapshots were rejected to keep maintenance low.

- **D104 Benchmark evidence.** The Fai suites check deterministic work and storage
  invariants. The [Fai runner](../benchmarks/) builds user programs with the
  selected installed compiler. Its reference answers, protocols and evidence
  checks are independent of the external comparison programs. Each Rust
  comparison uses the reviewed source revision and checksums in
  `benchmarks/peers/rust.json`, compiled in a separate temporary workspace.
  Record exact sources, tool and workload identities for warm AOT, end-to-end and
  process memory reports. An optimized instrumented runtime is reserved for the
  allocation controls. See [Benchmarking](BENCHMARK.md).

- **D105 Daemon traffic tap.** `fai daemon tap` starts the daemon if needed.
  A `Tap` request registers a passive subscriber before the `Ok` acknowledgement.
  `LocalFrames` mirrors requests, responses, `Output` and `TestEvent` frames
  from other connections as `TapFrame { conn, direction, json }`. With no
  subscribers it skips the JSON conversion. Each subscriber queues up to 256
  frames and 4 MiB of decoded JSON text. A slow tap drops excess frames and
  the daemon removes the subscription on disconnect.
- **D106 Checking examples.** After successful type checking, evaluate the selected
  closed examples in supervised workers. An example that returns false produces a
  located `FAI6001`. `fai check --no-examples` skips evaluation. Use `fai test` for
  generated properties, named suites and detailed crash or timeout reports. Editor
  save checks can run examples without invoking them on each keystroke.

- **D107 Native `Char` (supersedes the `Char` omission in D86).** `Char` is a
  first-class native type, not just a lexer distinction. The lexer/parser/types
  already handled it; this makes it compile, run, and generate.
  - **Representation: an immediate, like `Int`/`Bool`.** A `Char` is a tagged
    Unicode scalar value, `(codepoint << 1) | 1`. A code point fits the 63-bit
    immediate payload, so there is no heap descriptor and no boxing (unlike
    `Float`, which is boxed because it needs all 64 bits). Because it is an
    immediate that shares the `Int` encoding, structural equality and ordering
    work through the existing immediate paths with no new `fai_equal`/`fai_compare`
    branch, and reference counting treats it as a no-op.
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

- **D108 Integer and Boolean operations.** Keep native scalar arithmetic and
  comparisons where types justify them. Preserve full-width wrapping, signed division
  and short-circuit evaluation. Uniform boundaries retain tagged immediates and boxed
  full-width integers.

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

- **D110 Runtime accounting.** Development and CI builds include leak checks and
  allocation counters. A release kit keeps them disabled. A separately identified
  optimized runtime with the allocation statistics feature supports controlled
  measurements. Require identical layouts, standard sources and linker settings across
  the two SDKs.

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
    Objects of at least 16 KiB use independent OS page mappings. A fixed
    prefix aligns the common array/string payload to 64 bytes. A busy worker
    can reuse two dead reservations in each of four classes, rounding the
    object plus prefix to 20, 24, 28 or 32 KiB without changing the object's
    visible capacity. Prefer the exact class and allow one step larger;
    the alignment prefix records the complete reservation across reuses.
    This bounds spare mappings at 208 KiB per worker.
    Backing counters include the full reservations until the worker idles
    or all tasks finish. Quiescence synchronizes with any simultaneous
    idle trim. Larger and excess mappings release immediately, as do drops
    outside a scheduled task. Smaller
    blocks retain the existing allocation policy; Miri and unsupported platforms
    use a matching standard-allocator fallback. Ownership and header sizes stay
    unchanged, including cross-thread final release.
    An unfused `Array.range` reserves through `fai_alloc_array_for_fill`.
    The caller still sets the initial length to zero and advances it after
    each store. Like native `Array.repeat`, this builder writes every slot
    without intervening callbacks. On Linux x86-64, these fills request
    `MADV_POPULATE_WRITE` on independent reservations above 32 KiB through
    2 MiB, batching writable faults. Larger reservations use `MADV_HUGEPAGE`
    only on complete, aligned 2 MiB spans beyond the header. Both hints
    are optional. A denied or partially satisfied request leaves ordinary
    writes valid. Capacity hints, growth, filters and callback-driven
    builders retain demand paging: a single write to an advised span could
    otherwise make the whole span resident. The original base and length
    still determine accounting and final release.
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

- **D112 Concurrent workspace reads.** Hold the worker-pool lock only while
  taking or returning a slot. File synchronization, analysis, native compilation
  and worker execution take place outside that lock. Publish results only for
  the matching revision. See the [daemon protocol](CLI.md) for cancellation
  and disconnection behavior.

- **D113 Unboxed monomorphic `Float`.** Carry scalar Floats in `f64` registers
  across direct calls, branches and tail loops. Derive the representation from
  the callee's signature: a generic function instantiated at `Float` still uses
  its uniform calling convention. A first-class wrapper consumes boxed arguments
  and boxes its result. Verify the representation on every block edge so a loop
  returning a Float through a `match` preserves all 64 bits.
  Concrete Float fields can occupy raw slots in a data cell. The scalar bitmap
  tells generic readers and the runtime which slots contain bits. Raw Floats
  require no reference counting. Equality uses exact bits and ordering uses the
  IEEE total order, including both signed zeros and NaN payloads.

- **D114 Opacity.** The declaring file can see an opaque union's constructors or an
  alias's representation. Other files retain the nominal type, including through
  transparent re-exports. They can hold, pass and structurally compare values without
  constructing, destructuring or projecting through the hidden representation. Resolve
  names in their declaring scope and apply opacity from the observer's file. Native
  lowering separately expands the physical representation.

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
    box. Each emitted batch records the calling convention for the entry and
    its callees, so a convention change produces a different native cache key.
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
  - **Borrowing a live callee.** Ownership insertion can replace a temporary
    function owner with a loan from a capture, a later use or a retained
    uniform slot. Both the verifier and the independent snapshot checker
    require the owner to survive every argument transfer. The uniform entry
    still consumes every argument. A borrowed partial lends its target and
    duplicates each saved argument; a new partial acquires its target before
    escaping. Final calls keep the consuming entry, so a saved array can
    become unique before use and an over-applied closure releases before the
    suffix runs. The native TCP reader lends its stored callback while its
    child task owns the reader, including through suspension.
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

- **D117 Integer division and remainder.** Truncate signed division toward zero.
  Remainder retains the dividend's sign and a zero divisor traps. Specialize powers of
  two only under the appropriate sign or equality proof. Preserve the minimum signed
  integer divided by minus one with wrapping arithmetic.

- **D118 Type-level effects.** Each function arrow records the capabilities it uses. A
  bare arrow is pure. Constructing a callback leaves its effects latent until
  application, including when it captures a capability. Calling an interface method
  incurs its declared effects. Eager private initializers also have a forcing effect;
  exported initializers must be pure. Check every exported signature, preserving
  distinct quantified effect tails. At application, combine contributors to a shared
  effect bound and relate callback effects with variance: argument positions reverse
  the relation; results, tuple fields, record fields and list elements preserve it.
  Ordinary branch joins retain strict unification. Keep the special covariant bound
  for lists of test suites. Erase effect rows before emission.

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
  - **Representation.** A built-in type like `List`, available without an import;
    `Array` is a reserved module name. The runtime object is a
    header + `length` + inline element slots; **capacity is derived from the
    allocation size** (not stored), so a unique array grows into its spare capacity.
    Even an empty array has a header. Only slots
    `0..length` are live; the child scan, equality, and ordering touch only those.
    Capacity is invisible to semantics (equal elements ⇒ equal regardless of
    capacity). Equality is length + elementwise; ordering is **lexicographic,
    shorter-prefix-first** (matching `List`/`String`), so arrays sort and serve as
     `Dict`/`Set` keys. A boxed element is one uniform slot word; **`Array Float`
    stores its elements as raw, inline `f64`s** (D133, the array peer of D113/#86 —
    an unboxed `Array Int` is unnecessary, a small `Int` being an inline immediate).
  - **Integer element ranges.** Each array value has its own initialized
    contents. An update can share the input's length proof even when it
    stores a full-width box. Use the complete bounded file caller graph
    to check the input and result facts of private entries, including
    synthesized workers, lifted callers, joins and recursive edges. A
    proven immediate read still has a raw Int result. A reserved append
    checks its value independently of capacity and ownership. The private
    `no-element-ranges` control retains ordinary slot conversions, while
    `shadow-bounds` checks the loaded tag and the encoded value's round trip.
    At the original drop a separate, per-register result can prove all
    initialized elements immediate. Only the exact one-local-owner header
    permits clearing the count and freeing storage directly. Other counts
    and published values use the ordinary runtime drop. Keep the result
    separate from type-based array release: a length-preserving update
    can introduce a box, and a proven append says nothing about earlier
    slots. A caller can own a generated result while lending it to both
    scans. The private `no-int-array-drop` control disables only this
    release choice. `shadow-bounds` verifies the uniform array descriptor
    and each initialized slot before the direct free.
    One nested layer can carry the guarantee for each inner array. The
    enclosing slots still own those arrays. For a single-use literal
    callback passed directly to the standard `Array.foldl`, bind the
    source element to the second argument and transfer the captured
    facts by position. Keep the accumulator general across calls.
    An escaping callback or ambiguous construction loses this evidence.
    In a forward update, let `L = 2^60`, strictly greater than every
    legal array index. The invariant `0 <= a[k] <= L + k` holds for a
    zero-based range and writes bounded by `L`. Reading slot `i - 1`
    and adding one bounds the result by `L + i`. A checked minimum of
    already computed raw Ints preserves that upper bound. Track the
    lower bound and overflow separately: even `2*L + 1` fits an
    immediate. Require the invariant across every incoming edge.
    In-place overwrites skip the previous release only when both values
    are proven immediate. Preserve the ownership guard and shared copy.
    A polymorphic equality can compare tagged words only when both the
    source and needle have integer evidence from all callers. Its shadow
    check also rejects a raw Float descriptor before interpreting the bits.
  - **Immediate slots.** A typed array operation carries its element class
    into generated loops, where the original parameter type may be unavailable.
    For `Bool`, `Char` and `Unit`, the slot is a tagged word with no child
    owner. A read needs no acquisition, and an in-place replacement can omit
    the old load and release. A direct call's physical signature can prove
    that its returned buffer has only immediate slots. At the original
    release point, an atomic check for one local owner permits freeing it
    without scanning the slots. Generic and indirect results keep their
    normal release path. A generic read still checks for raw Float
    storage, and an `Int` slot can still hold a full-width box. Sharing and
    final release of the buffer are independent of the element class.
    A small scalar loop that carries one array through same-buffer updates
    can check for one local owner on entry. Immediate elements, like numeric
    elements, cannot retain a buffer alias or publish it during a write.
    The private loop keeps the original bounds policy. Other owners enter
    the ordinary loop with its per-write copy-on-share checks.
  - **Array storage primitives.** The original `Prim.array{WithCapacity,Length,
    Get,Set,Push}` were the first *polymorphic* builtins, quantified over the
    element type and instantiated per use. `length`/`get` borrow the array, `set`/`push`
    mutate in place when unique and copy when shared (the `fai_record_update`
    model), growing by doubling. Bulk `repeat` and `reverse` operate directly on
    slots. `std/collections/Array.fai` implements combinators including `init`,
    `map`, folds and sorting in Fai, collection-last like `List`.
    Unknown-size combinators (`filter`/`partition`/…)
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
    median-of-three partition groups equal values and skips their entire band.
    Both sorts read the pivot once after placing it in the last slot. The scan
    leaves that slot alone until it places the pivot in the equal band. It
    passes the two boundaries and array directly to the recursive calls.
    After twice the binary logarithm of the input length, an in-place heapsort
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

- **D119 Raw Int representation.** Use untagged 64-bit integers in typed scalar
  locals, parameters and results. At generic calls, closure environments and data
  slots, encode a fitting immediate or box the entire word. Never assume the tagged
  range for an arbitrary Int.

- **D120 Release before recursion.** When a cell dies before a recursive call, release
  its fields at that point. Thread any reset storage through later branches, including
  branches that discard it. This gives a unique tree's recursive call ownership of the
  child it updates.

- **D121 Inlining before ownership insertion.** Resolve primitive wrappers by identity
  and preserve ordered argument bindings. Bounded same-file helper inlining can expose
  construction and reuse opportunities. An ineligible helper exposes only its
  eligibility result to callers. Keep cyclic and escaping functions behind safe call
  boundaries.

- **D122 Release placement.** Release a dead parent before the continuation that
  updates one of its projected fields. A live reference held by the parent would force
  a copy. Keep observable cleanup order, including resource-bearing fields.

- **D123 Interprocedural reuse tokens.** A direct call can take compatible storage
  from its caller. Preserve the declared size, caller ownership and fallback when the
  runtime cannot reuse it. Verify every transfer and account for the convention in
  emitted code.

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
    use the known layout or a structural call. The fallback respects the
    ownership of each operand. Borrowed comparisons keep the caller's owners,
    including for polymorphic arguments. Immediates need no release.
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

- **D124 String construction.** Append in place when the selected inline buffer is
  uniquely owned and fits. Grow geometrically or copy if necessary. Evaluate
  concatenation operands in order, preserving effects and aliasing. Check allocation
  sizes before growth.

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

  The IR carries the chosen representation into the instruction batch and
  object fingerprint. Distinct representations cannot share an object. It is **erased where the value crosses a uniform slot** — a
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
  A saturated `Option.map` or `Option.andThen`, including a pipeline with
  the callback already supplied, can test an input in its native option
  layout and call a known unary definition on the present branch. The
  invocation adapts the payload through the usual direct ABI. The absent
  branch constructs the appropriate empty result. This bounded rewrite
  requires simple, resource-free scalar, String or Bytes payloads and a
  function reference with no forcing work or offset evidence. A nullary
  initializer, a partial callback and an unknown function value retain
  first-class dispatch and the original evaluation order.
  Matching a tuple expression of two through eight simple Prelude options
  can test each component in its native layout. All components evaluate in
  source order before any test. A failed arm reuses those values. Binding
  the tuple or an entire option, or using a payload outside `Int`, `Bool`,
  `Char`, `Unit`, `String` and `Bytes`, keeps the usual materialization.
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
- **D127 Closure placement.** A capture-free function can share permanent storage. A
  captured environment can stay in a frame only if its lifetime is proven to end
  there. Carry heap owners across escaping closures, tail transfers and suspension.
  Test both first-class and fully applied calls.

- **D128 Sequence fusion.** Use resolved standard-library identities to recognize
  nested strict pipelines. A transform may cross stages only when purity and totality
  make the reordering unobservable. Preserve strict input evaluation, short-circuit
  consumers, resource lifetimes and retained intermediates. Generated loops
  participate in ownership, calling-convention, bounds and invalidation checks. Test
  against identical sources compiled with fusion disabled.

- **D129 Array element access.** Compile typed reads and writes to bounded slot
  operations. A write requires unique ownership and a valid layout. Shared buffers
  copy, Float buffers use raw slots, and a generic access respects the runtime
  descriptor. Keep bounds failures and growth checks observable.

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

- **D130 Structural hashing.** Specialize known immediate and numeric representations
  without changing the logical hash. Equal values must hash equally across compact and
  extended cells, views, boxed and unboxed slots and mixed representations.

- **D131 Bounds checks.** Prove each elided access against the corresponding buffer
  length and the actual code path. Track signed lower and upper bounds, checked
  accesses and arithmetic that cannot wrap. A fact for one array cannot justify a read
  of an unrelated buffer. Exercise shadow checks against the ordinary implementation.

- **D132 Composed and partially applied functions.** Reduce known compositions and
  saturated applications before ownership insertion, preserving strict operand order.
  Inlining a top-level initializer must preserve every observable evaluation. Retain
  first-class dispatch for escaping, effectful and uncertain cases.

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
  - **Element access.** A statically-`Float` `unsafeGet` reads
    the slot word *as* the `f64` bits (no box deref); `unsafeSet`/`push` store the raw
    bits in place (push self-tags the buffer), the hot path allocation-free (the cold
    shared/uniqueness-loss fallback re-boxes for the runtime). A **generic
    (type-variable/erased) element** cannot know the representation statically, so it
    branches on the array's (or pushed value's) runtime descriptor: a float array
    re-boxes on read and stores-raw + self-tags on write; any other array keeps the
    uniform-word path (a single hot, header-cache-line load + compare, so non-float
    generic access — the common `Array Int` combinator case — is not regressed). The
    generic boundary still requires a box for an escaping Float or an element
    passed to an arbitrary callback. An immediate equality or inequality
    with an existing uniform operand can borrow the slot through the comparison.
    `Array.member` takes this path. The original bounds check precedes the load;
    raw slots compare to the boxed needle's exact bits. Uniform slots use the
    borrowing structural comparison. A named read or intervening computation
    retains ordinary ownership and evaluation order.
    Generated membership loops carry numeric needles in the same scalar
    representation as the final element after all fused stages. A direct
    scan of an abstract array can compare its slot under the buffer owner.
  - **Reversal.** A reversal permutes the initialized words in a private
    buffer. It uses the same ownership check and shared-copy path as an
    owned map, retaining all child references and exact Float bits. Empty
    and singleton arrays can pass through unchanged, including aliases;
    the returned buffer is therefore not unconditionally private.
  - **Runtime.** `scan_push` treats a float array as a leaf; `fai_array_get`/
    `get_borrowed` re-box a raw slot; `fai_array_set`/`push` store raw bits (freeing
    the transient value box) and self-tag, copying raw slots (no per-element dup) on a
    shared copy and re-stamping a grown/copied buffer; `array_equal`/`array_compare`/
    the hash arm compare/hash by `f64` bits (`total_cmp`, like a boxed `Float` and a
    scalar float field). Arrays are excluded from the reset-reuse token mechanism and
    the pool always rewrites the descriptor, so no stale tag survives recycling.
  - **Verification.** The [array layout tests](../compiler/tests/ArrayLayoutTests.fai)
    check generated instructions. The native runtime tests cover array operations
    and the [ownership suite](../compiler/perceus/README.md) checks allocations.
    `SpectralNorm` and `FloatMatrixMultiply` exercise concrete Float loops.

- **D134 Relational bounds.** Track index relationships across branch joins, calls and
  generated loops. Preserve only facts justified at every relevant entry. Decline the
  optimization when an indirect caller, a changed buffer or a wrapping operation
  invalidates the proof.

- **D135 Float aggregate scalar replacement.** Keep bounded fixed-shape Float products
  in component registers when the representation and call boundary allow it. Follow
  the target's return-register budget and retain ordinary boxed values across uniform
  boundaries. Rebind all components together on an eligible tail edge. Compare
  allocation behavior with the `no-spread` control.

- **D136 Reuse generic array layout tests.** A generic read or write must
  distinguish raw Float slots from uniform words. Multiple reads of one
  unchanged buffer can share the descriptor test. Keep each array's layout
  evidence separate and require a dominating definition at every use.
  A multi-array copy or merge loop may reuse its entry predicates when
  every back-edge preserves those layouts. Growth or a replacement buffer
  requires new evidence. Generic Float reads still box the result at the
  uniform boundary. The [layout cases](../compiler/tests/ArrayLayoutTests.fai)
  check both sharing and invalidation.

- **D137 Foreign declarations.** A private `foreign` declaration supplies a native
  symbol and explicit signature with a nonempty capability effect. Reject public or
  internal declarations, missing effects and unsupported ABI types. User calls marshal
  Int and Bool as 64-bit integers, Float as double and Unit as the empty value. Borrow
  String and Bytes arguments as pointer and byte count. Copy a returned pointer and
  its out-length into a Fai String or Bytes before releasing arguments, including
  when the result aliases an input. A Bytes out-length slot is zeroed before the
  call, so a null pointer, nonpositive length or unwritten length yields empty
  bytes. First-class and partial calls preserve that ABI. Only authenticated
  standard sources use the raw host ABI. See [native inputs](CLI.md) for library and
  object selection.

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
  Updates of a known uniform record up to four slots can test the complete
  header when the replacement is a known compact product. A sole local owner
  permits replacement followed by release of the old field. A matching shared
  layout keeps the original alive through acquisition of every other field.
  An immediately reboxed Int can move its original uniform word, including
  a full-width box, when the scalar has just that use. Consecutive consuming
  appends of two to eight Ints can store into spare array capacity after one
  atomic owner check and a combined tagged-range test. All guards precede
  the first store. Ordinary appends handle sharing, growth and wide integers.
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
  For a closed product of at most eight fields, the zero tag and every possible
  scalar bitmap fit the compact header. A compact constructor match supplies
  the corresponding tag bound for a union. Separate per-projection evidence
  permits a constant offset only for a uniform field. Borrowed reads load the
  word; owned reads acquire it through the normal reference-count operation.
  The typed projection records this fact while its exact alternative is
  known. A wider sibling or an omitted tag test therefore does not prevent
  a direct load. Immediate fields need no count changes. For an Int read
  followed by one unbox and release, emission can perform the conversion
  while the parent is live. Only sibling projections and the parent's own
  release may intervene. The full-width box remains owned by the parent.
  Complete field transfers retain priority over individual loads.
  Once a scan has a borrowed root, an Int field of a borrowed cursor
  can have several conversions feeding comparisons, including a wrapping
  difference followed by a comparison. The first conversion must follow
  the projection and any sibling reads in the same block. Each later read
  needs a unique chain of branch predecessors back to that block. Jumps,
  loop back-edges and ambiguous joins carry no evidence. Sharing the raw
  register before liveness leaves just one word read and lets the usual
  last-use rule handle both immediate and full-width values. A compared
  field also used for storage or transfer keeps its ordinary ownership.
  A search result can use a separate compact Int projection just once,
  in a terminal unbox/box pair feeding the `Some` tag. The borrowed
  cursor still owns the same node on that branch. Moving the projection
  there and forwarding its word gives the result its own reference to a
  wide box. Misses never read the payload. Any additional use, calculation
  or uncertain ownership keeps the original acquisition.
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
  Task registration counts active work before publication. A task awaiting its
  first turn holds only the callbacks and scheduler state. The first worker
  to resume it sets up its coroutine or fiber, even for a pre-cancelled task
  whose body still owns captures and cleanup. The same task lock serializes
  this transition, later resumes and retirement. Failure to reserve a stack
  is a runtime fault, so a lost worker cannot strand pending joins.
  On Unix the active-task count also guards up to 32 spare `corosensei` stacks.
  A completed task detaches its coroutine under the resume lock before returning
  the stack. A stale wake therefore observes a finished task. Reuse keeps the
  guard page and constructs a new coroutine, including new task and yielder
  state. A Linux pool with multiple workers can keep one additional stack
  per worker for connection drivers. These slots are created on first
  return. A driver takes a spare on its current worker, including after
  migration. A full slot returns the excess to the shared pool. No slot
  lock is held when entering the shared pool or running a callback.
  The last completion releases all spares before notifying the host.
  On Linux with `MADV_GUARD_INSTALL`, a task owns an anonymous writable
  reservation with an inaccessible first page. The kernel can merge adjacent
  ranges without losing the per-stack guard. Each mapping is still released
  independently. The usable stack size, page alignment and Valgrind registration
  are unchanged. An unsupported probe or unsuccessful installation keeps the
  default `corosensei` guard mechanism. This reduces pressure on the kernel's
  mapping limit; each touched stack still needs physical pages and page tables.
  A managed plaintext connection can also return its entire coroutine after
  a handler has finished and the next read registers a waiter. A voluntary
  handoff to another runnable task keeps the reader's frames. A task-owned
  driver carries the connection and callback across input waits.
  Returning a coroutine clears its yielder under the same resume lock; even
  a wake arriving before the return can enter only the next step. The task
  keeps its nursery membership and cancellation state throughout. A cancelled
  step retracts its wait and closes the connection before the nursery joins.
  A complete Linux reply handed to the worker queue can also release its
  stack. The task owns its message until the send result is published.
  Only the unaccepted suffix may use the ordinary socket write path.
  On Unix this path requires the exact default receive, sendMany, close and spawn
  methods. A partial request, a suspended handler or an active pipeline
  keeps its frames. TLS uses the ordinary task throughout the session.
  Windows retains its native fiber lifecycle.
  The managed Unix plaintext listener can distribute reference-count
  updates on the small immutable values captured by a shared callback.
  The serving scope owns an ordinary array with at most one entry per
  worker, capped at 64. Slot zero retains the original handler. Each
  additional entry has a 512-word copy budget, including headers and
  repeated paths through aliases. Traversal stops after eight levels.
  It can copy closures, saved arguments, uniform data or arrays of at
  most 16 slots, and inline strings of at most 32 bytes. Native handles,
  raw Float layouts, opaque storage and larger values retain their owners.
  A reader selects a handler from its current worker index at connection
  startup. The callback holds the selected value across all later waits
  and migrations.
  Ordinary task publication and final release govern every copy. A
  captured value returned by the handler can outlive the serving scope.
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
    inside a task. The Fai compiler selects the execution mode for both native
    objects and worker images, including the effects of the runtime initializer.
    Emitted operations participate in native cache identity.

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
  host network surface uses **readiness** I/O through a `mio` registry
  (epoll/kqueue/IOCP). It fits the M:N work-stealing scheduler: workers register
  their own sockets (the registry is `Send + Sync`) and perform the read/write
  syscalls themselves, and the reactor only reports "this socket is readable/
  writable" and wakes the waiting tasks. The worker that owns a task does its
  I/O. Only readiness notifications pass between the poller and the task
  (the decisive reason **`mio` was chosen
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
  close/error notifications wake the affected operations.
  Linux accepted TCP streams start with a token and no poll interest.
  The first blocked read subscribes to input. A blocked write subscribes
  to both directions, preserving pending reads. Both transitions hold
  the socket mutex and the failed probe's direction lock. The token is
  in the table before epoll checks the current state. A registration
  error retracts the new table entry and returns to the caller without
  parking. Other platforms and outbound connections register eagerly.
  Each poll transfers expired timers and detached socket waiters to the
  injector in a batch, then checks for sleeping workers once. The scratch
  vector retains at most 512 waiter slots after dispatch. The sleep count and
  final injector check share the scheduler's idle lock. Idle workers recheck
  for steals while peers run; a fully idle pool waits for external submissions.
  The reactor starts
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
  On Linux, the bound TCP listener requests the kernel's configured maximum
  backlog before registration. This accommodates bursts while a server
  dispatches previously accepted connections. The process never changes
  the network namespace's `somaxconn` setting.
  `Wire.reusePortNet` provides an explicit native `Net` for Linux TCP port
  sharing. Each listener sets `SO_REUSEPORT` before bind, including the
  first. The kernel distributes new connections among the independent
  accept queues for that address and effective user. Process lifetimes,
  worker counts and application state remain under deployment control.
  Ordinary `stdNet` listeners stay exclusive. Unsupported hosts return an
  error from the opt-in listen operation after validating the port.
  The interface, custom capabilities and UDP binding rules are unchanged.
  New accepted streams request `TCP_NODELAY` before registration. A small
  response can then follow a TLS session ticket without waiting for a
  delayed acknowledgement. Separate small sends may use more packets;
  `Net.sendMany` continues to gather related buffers in one operation.
  A failed hint does not discard an accepted connection.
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

- **D144 Effect-kinded data parameters.** Infer parameter kinds across mutually
  recursive declarations and transparent aliases. A parameter used for an effect row
  cannot also be a value type. Preserve an effect parameter when projecting or
  forwarding an effectful suspension. Expansion, instantiation and subsumption use the
  same effect identities as interface parameters. The types protect lazy Stream
  consumers from hidden effects; no additional field is required at runtime.

- **D145 A lazy `Stream` and progressive file/stdio I/O.** A `Stream 'a 'e` is the
  composable abstraction for streaming data — generated sequences and progressive
  file/stdio reading — without materializing it. It is a **pure data type** (an
  effect-carrying ADT, D144), not an interface or a channel: `type Stream 'a 'e =
  MkStream (Unit -> Step 'a 'e / 'e) | Materialized (List 'a) |
  Waiting (Int -> Unit / 'e) Int (List 'a)` with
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
    Field readers select a scalar within that calculation. Local and offset
    date-times share the same day and time kernels, avoiding intermediate
    date and time cells. Instant comparisons normalize each UTC pair before
    comparing the days and then the within-day remainders. Whole-hour
    offsets select permanent cells; the complete table occupies 592 bytes
    of compact cells before code and alignment.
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

- **D147 Internal visibility.** An `internal` binding, type or interface is visible
  across files of one package origin, including that package's tests and executables.
  Legacy directory sessions share a user origin. Embedded modules retain their own
  trusted origin. Apply visibility to values, constructors, types and effects,
  including qualified names. A public signature cannot expose an internal or private
  name, and an internal signature cannot expose a private one. Check visibility before
  opacity; `internal opaque type` can keep its representation private to one file.

- **D148 Timers, cancellation, TLS, and an HTTP stack.** Added in dependency order
  on the existing scheduler/reactor and `Net`:
  - **Timer & cancellation (runtime).** The `mio` reactor orders timers by
    deadline and registration sequence. A new earliest deadline wakes the
    poll. Expiry clears the task's pending bit under the queue lock before
    scheduling it. Normal completion needs no second lookup, while cancellation
    can remove one key in logarithmic time. A pool uses up to 32 queues,
    selected by the worker registering the deadline. The registration remembers
    its queue across migration. A shared index holds just the minimum of each
    nonempty queue. Updates take the queue lock before the index lock; expiry
    releases the index lock before entering a queue and rechecks its deadlines.
    It merges the due tasks by deadline and global sequence before scheduling.
    A single queue operates without the index.
    `Clock.sleep` parks a task (or sleeps the thread when run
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
    receive backpressure. A bounded read can complete a prior partial record
    and one or more following records. If rustls fills its plaintext queue
    partway through a read of at most 16 KiB, the session can set aside one
    16 KiB prefix to make room. Reads drain this prefix first. Larger batches
    retain their consumed counts. An empty feed marks transport EOF. Plaintext reads use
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
  - TCP reads up to 4 KiB use bounded scratch storage, with a small stack
    frame for reads up to 256 bytes. On Unix a worker can serve the other
    reads in that range from one 4 KiB window. Only a single nonblocking
    attempt borrows the window; release it before parking, and reacquire it
    on the worker that resumes the task. The portable implementation keeps
    the window in the coroutine frame. Larger reads keep the heap path;
    returned Bytes never borrow scratch storage or expose unused bytes.
    Up to four chunks need only four vector slots when sending. Longer
    lists use the full gathering limit, preserving grouping and order.
  - A single-worker scheduler drives network readiness and timers at its idle
    point. On Linux, a reactor first used by a scheduled task lets up to two
    workers wait on the registry's epoll descriptor. This limits contention
    inside the kernel while one worker delivers a batch. Each poller has its
    own event array; busy checks share a nonblocking `mio::Poll`.
    Other configurations retain the dedicated thread. Registration, readiness
    locks and task ownership are common to every driver.
    Before blocking, a worker checks both the injector and all stealable
    queues under the same idle mutex that orders submissions. When a batch
    leaves the injector, its new owner announces the remaining tasks after
    they become stealable. This covers an idle worker that checked both
    queues while the batch was in transit. Installing the shared selector
    also wakes workers already asleep on the condition variable.
    Other idle workers wait on the condition variable. The last poller
    leaving its wait wakes a replacement if one is available. A condition
    waiter can itself find work before taking over the poll, so it passes
    on the same responsibility while the poller count remains zero.
    Submissions to the shared pool reserve one outstanding wake, preferring
    a condition waiter. A notified waiter counts as asleep until it regains
    the lock. Before starting a callback, a returning worker checks for
    remaining work in the shared queue and all worker queues. This lets one
    batch engage the full pool without waking every worker for a short burst.
    A busy poll forwards a scheduler wake without consuming its reservation.
    An unreserved blocking poller can take its first ready task directly when
    the shared queue is empty. A worker starting a task after a wait also
    signals remaining pollers to recheck any pending deadline.
    No scheduler lock is held across the OS wait.
    A bounded batch of task resumes also triggers a nonblocking poll, preventing
    a continuously runnable queue from starving sockets or expired timers.
    A successful nonempty TCP write records the socket registration token
    on the current worker for the remainder of the turn. A following
    nonempty read on that socket can give already-runnable work a turn before
    probing, reducing failed reads in request/reply protocols. A worker checks
    its own deque and the global injector. On a handoff the worker moves its
    reference to the tail of the global queue so continuously active connections
    cannot monopolize local turns. No data buffer, readiness lock
    or waiter is held across this handoff. The hint is single-use and clears
    before every resume. The single worker polls on a voluntary handoff after
    sixteen resumes, or after 64 resumes unconditionally. Reads still probe
    before a readiness wait, and check cancellation after the handoff.
  - A task can repeatedly find TCP input without blocking. Before its 64th
    input probe in one turn, it yields to the worker even if no other task
    is runnable yet. The worker releases the task lock, flushes its Linux
    write batch and checks readiness and timers before requeueing the
    reader. This keeps a pending send or deadline from depending on a gap
    in another connection's input. Each resume starts a fresh count.
  - A native plaintext HTTP reader on Unix can wait for input with just
    the shared factory and its connection. The factory constructs the
    per-connection transport, sender and callback, so applying it at
    accept time would retain those closures on every silent connection.
    The reader applies it once after its first nonempty receive, outside
    the readiness lock. Its callback then owns the selected handler for
    the rest of the connection. The reader's normal teardown releases
    whichever value it holds, including an unused factory after early EOF.
  - On Linux the first write after a TCP receive in the same task turn can
    use the handoff to gather nonblocking sends on a busy worker. The hint
    names the registration token, expires on a task switch, and is consumed
    by any attempted send. A private io_uring keeps 32 KiB of packet bytes
    and up to 64 pending sends per participating worker. Pack complete
    messages of up to eight chunks consecutively, flushing the previous
    batch before a new packet would exceed either bound. Ordinary sends
    retain their 512-byte limit. A reader can return its stack while an
    immediate response of up to four chunks and 2 KiB waits for completion.
    A reader also identifies complete responses after a handler suspends.
    Without the original receive hint, the worker can batch up to 512 bytes
    while retaining the stack. This lets the next handler on that connection
    reuse it even when a large group of timers fires together. Ordinary sends
    still require a receive in the current turn.
    Flush at the next 64-resume boundary or before the worker waits.
    `MSG_NOSIGNAL` and `MSG_DONTWAIT` apply to each operation.
    The issuing worker holds each socket and slot until completion. Cancellation
    or an unrelated wake cannot substitute for that result. Partial progress
    advances the normal send loop; backpressure returns to the locked socket
    probe before readiness registration. After a submission failure, reap
    every consumed entry and return only unsubmitted slots to direct I/O.
    Refused operations disable further batching on the worker. Kernel support
    and permission to use a ring are optional.
  - An explicit `Http.delayedBody clock ms bytes` keeps the clock effect on
    the stream. Each first pull invokes that method; no pull means no wait.
    The managed plaintext reader can prepare a complete keep-alive reply
    before a native wait. Linux workers share up to 32 deadline queues, with
    at most 65,536 pending writes in total. Each entry owns a socket, a
    wake-up handle and a copy of at most 512 bytes. The reader retains the
    original chunks through any partial write. An expiry pass can claim up
    to 32 packets; other workers can cover a busy worker. Cancellation removes
    an unclaimed entry or waits for its result, so a late wake cannot replay
    a write. A custom clock, a full queue or an unrepresentable interval
    uses the supplied method directly. Ordinary sleeps and effects following
    them retain their original order.
  - A confirmed timed send leaves its reader ready for the next input.
    The scheduler keeps this work in a second FIFO. When both queues are
    nonempty, their relative sizes guide a worker's next batch. Charge a
    completed timer two ordinary resumes, one for the wait and one for
    the write. Per-worker credit gives both queues an opportunity within
    64 refills. An empty queue reserves no work. Failed and short writes,
    cancellations and ordinary tasks use the main queue. Both queues
    participate in the final check before sleeping.
  - A worker may take a batch from the shared queue and spend a long
    time in its first callback. Peers continually finding shared work
    would never reach their ordinary idle steal. On the shared Linux
    reactor, each worker records its progress at periodic readiness
    checks and rotates through the other workers. If a peer's counter
    stays unchanged for two poll intervals, up to 32 of that peer's
    oldest tasks can return to the shared queue. The counter is a hint;
    the deque transfers ownership, and notification follows publication.
    This check can initialize the per-worker slots before any reader
    returns a stack.
  - URL decoding returns an unescaped component directly. Shared strings remain
    immutable, and escaped/malformed input retains the existing byte decoder.
  - Request field scanning also collects framing, expectation and connection
    values, preserving their wire order. Their interpretation remains after
    complete head validation, so field and framing error precedence is unchanged.
    The last relevant field can stay as offsets into the validated head until
    another directive needs the earlier value. A single decimal length of one
    to eighteen digits fits a signed Int. That length, literal `chunked` and
    literal `close` can be read in place. A bare `keep-alive` cannot request
    closure or override HTTP/1.0. The complete index retains every field,
    including these directives. Repeated lengths, comma lists, expectations
    and ambiguous framing still go through the ordered general parser.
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
    String and Bytes growth stops below the independent-mapping boundary when
    the header and required contents fit there. This includes decimal appends.
    Subsequent growth resumes the normal doubling sequence. Actual large
    allocations retain their final-drop unmapping.
    When appending a local String between two literal delimiters, native code
    can reserve space for all three pieces in one step. The prefix transfers
    to the append. Each source remains borrowed for the entire call, so an
    alias or a retained view excludes in-place writes to its backing buffer.
    In a pure two-String builder, a bounded scan can borrow a checked source
    through both validation and this append. A byte conversion still acquires
    an owner on its own path. A function call or a computed delimiter between
    the appends keeps the original sequence.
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
  - HTTPS handshake and record input use the same 15 KiB TCP receive budget
    as buffered request bodies. This keeps the allocation including its header
    below the independent mapping threshold. A partial record stays in the TLS
    engine. The plaintext write limit and receive backpressure are unchanged.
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
    exit). Reuse resets sharing and visible length. On Unix, a 15 KiB probe
    releases the empty buffer before a readiness wait. A retry obtains a
    buffer on the resuming worker. Only a successful probe transfers the
    buffer and its initialized byte count together. Other large reads keep
    their allocation across retries. On Unix, `recv` initializes only the
    returned prefix of private stack or heap storage. The readiness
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
    `Bytes.toString (Bytes.slice start end source)` can validate the selected
    range directly when pointer-encoded options are enabled. This avoids a
    temporary buffer and leaves invalid windows allocation-free. Empty ranges
    are valid even inside a multibyte scalar. Borrowed and aliased inputs stay
    Bytes; a valid, full-width last use may transfer unique storage. Evaluation
    order and the ordinary option encoding at public boundaries are unchanged.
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
    compute masks on demand. A literal class with one or two inclusive ASCII
    intervals and a uniform high half can check eight bytes per word in a
    window of 8 to 64 bytes. Its first rejected byte remains observable.
    A literal search observed only by comparing with its starting position
    can use a bounded prefix comparison. Negative starts retain the original
    clamping and missing-value semantics. For observable offsets, one to
    four literal bytes can be compared at eight adjacent starts in a short
    in-bounds window. Only the lowest matching lane is consumed. Borrowed
    invariant Strings can carry the visible length and backing address around
    a loop, including for slices. Byte classes remain arbitrary and no request
    data is cached. Empty protocol-metadata lists are handled directly after
    head validation, retaining framing defaults and all nonempty error ordering.
    A whole-String byte-class test borrows the inline text or the exact window
    of a substring and shares that prefix scanner. Four scalar mask arguments
    avoid a tuple and temporary binary copies. HTTP keeps the byte sets and
    empty-input policy in Fai. Token text must be nonempty ASCII `tchar`;
    values accept HTAB, space, visible ASCII and non-ASCII UTF-8 bytes, while
    request targets exclude HTAB and space and must be nonempty.
    For a bounded same-file scan over `Bytes.fromString`, a separate query
    summarizes a total Boolean combination of byte comparisons as four mask
    words. Starting at zero and advancing by one under the exact end test
    proves every read in bounds. A whole-input predicate can use the same
    borrowed String reader, including for a substring view. When the failure
    branch needs the buffer or exact offset it performs the original scan;
    a success branch that uses either value prevents the rewrite. The source
    must already be a local. Dynamic tests, possible traps, other step sizes
    and cross-file calls keep ordinary evaluation.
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
    A reset or abort of a connection pending native accept belongs to that peer.
    Retry with a fresh cancellation check and retain the listener. Other
    listener errors, including descriptor exhaustion, terminate the HTTP
    server after cancellation and join of its connection tasks. Return the
    accept error to the caller. Only `Net`'s distinguished cancellation result
    (`"operation cancelled"`) signals successful shutdown.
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
  The package tests include differential checks through a Fai-built executable.
  The development package requires Fai `^0.3.1` and uses `JsonDocument` for
  all complete-document parsing. It adds scalar line/column locations on
  failure. `Json.fromView` and `Json.fromDocument` build ordinary value trees
  with explicit parent frames. Adjacent objects in an array may share a
  name at the same position, or a whole field if both scalar values also
  compare equal. No sibling containers are compared recursively. Decoders
  select a tree reader or a view reader once at the public entry;
  `value` and `fromFunction` materialize only the selected indexed subtree.
  On a duplicate, a second walk in visible document order reconstructs the
  first failing path, including after array permutations. Tree rendering
  appends exact number tokens directly and delegates string escapes to
  `JsonDocument.encode`. This avoids reparsing arbitrary decimal spellings
  or allocating a second output tree. The bootstrap compiler retains its
  own vendored sources and compiler pin.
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
  workspace and each owns its contracts and integration fixtures.

  For applications that inspect and rearrange arbitrary JSON, the standard
  `JsonDocument` module supplies an owned index. Its immutable storage is an
  ordinary `Array Int` and `Bytes`, with one immediate per value or key, a
  contiguous sibling range per container, and decoded UTF-8 plus exact decimal
  spellings in a separate buffer. Each offset and length fits in 29 bits; the
  input limit is 536,870,911 bytes. The parser validates the entire input and
  owns all key and string bytes. It has no retained input slices. The first
  byte after JSON whitespace stays unconsumed until the next token dispatch.
  Fixed literals and complete four-digit hexadecimal escapes take one input
  window; malformed or short windows count matching bytes to report the
  original error offset. UTF-8 validation still precedes syntax checking. Navigation
  and checked permutations are Fai operations. Copies of a document can share
  the text, and views retain a particular index. Equality, ordering and hashing
  observe that storage and the selected token, so distinct indexes can render
  the same text. Native encoding borrows the output tree once and uses explicit
  cursors for both constructed containers and embedded subtrees. Output objects
  preserve duplicate names, including across groups of included members.
  A bounded filter can rule out duplicate names in a medium-sized object;
  a collision always requires exact comparison. Larger objects use a hash
  set. Included short name/value pairs can use a single output window. Their
  decoded text remains independent of any surrounding JSON punctuation.
  Checked rows hold typed columns and a prefix length. The encoder reads
  integers, strings, booleans or existing object members directly. A nested
  value column suspends its cursor on the same explicit output stack.
  Each column must cover the requested prefix. An empty set of columns
  is valid only for a zero row count.
  `copyMembers` walks a selected object's current index, retaining its decoded
  fields in one independent buffer. Entries identify values, names, container
  boundaries and short spans of scalar data. The encoder generates separators,
  quotes, literals and escapes on each call. Views keep their original index;
  copies compare structurally by their independent data, including field order,
  duplicates and exact numeric spellings. Copying a copy reuses the buffer.
  One byte selects a kind and decoded span length or one of the 34 escaped
  bytes. Codes follow the original order of the kind and argument pairs.
  The little-endian prefix still counts both components of each pair, since
  changing its units would reorder some structural keys. The encoder looks up
  delimiters, escaping and lengths in a shared table. Each bounded output group
  needs at most six syntax bytes per token beyond the remaining scalar data
  and room for a final 24-byte write window.
  Contract generation for the opaque types requires a generator for the
  whole value, since an arbitrary buffer does not establish its index ranges.
  The source package retains its pattern-matchable tree, typed codecs, located
  path errors, configurable nesting and pretty printer.

- **D150 Portable compiler bundles and executable identity.** Compiler builds use
  cached, optimized `ci` or `package-dev` bundles with assertions and runtime leak
  checking. A declared source manifest is hashed identically by the build script
  and Python bootstrap, including newly added compiler files and optional Cargo
  configuration but excluding package sources. The bundle key also includes host,
  target and build settings. The installed compiler's `fai build-info` reports
  the same installation identity in `toolBuildId` and `backendBuildId`. Daemon protocol 7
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
  The Fai client provides pure, typed source identities, explicit full
  version requirements, platform predicates, strict located manifest parsing,
  comment-preserving package-version edits, and deterministic source plans over
  supplied file inventories. Bare requirements are exact; caret ranges retain
  their tighter zero-major bounds, and prereleases need release-specific opt-in.
  Manifest semantic values exclude spans and comments; the document keeps a
  separate field-location map. Malformed fields accumulate diagnostics, including
  overlapping override scopes and potentially duplicate active dependency aliases.
  Source plans isolate executable entries and tests from the shared library and
  reserve inactive platform roots and nested package boundaries. These APIs perform
  no filesystem/network access or compiler queries. `ProjectLoad` supplies the
  observed inputs and publishes the resulting graph.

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
  from reusing a warm session. The published 0.3.0-alpha kit has a Rust host
  for CLI, daemon, editor and package operations. Beginning with stable
  0.3.0, the second generation compiles the Fai client against the current SDK.
  The launcher can select earlier toolchains alongside the stable compiler.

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
  order before returning changes. CLI and LSP coordinates retain their respective units.

- **D178 Installed command reports.** The Fai tools format command results
  from the revision that ran. The Fai host resolves byte and line
  coordinates before releasing that revision. Both local and daemon paths
  use the same Fai rendering functions. Preserve program streams separately
  and diagnose any failure to render the response. A lost
  daemon response after submitting a test run is an uncertain outcome:
  return `FAI0008` and record an unsuccessful JUnit result when requested.
  A named test may already have performed external effects.

- **D179 Package command snapshots.** `PackageCommand` retains the requested
  operation, selectors, aliases and targets while `PackageManager` retains
  the original documents and exact storage identities. A dependency preview
  belongs to one configuration root and lock context, including when both
  lockfiles are absent. Revalidate the preview's inputs and the final
  selection's inputs together before publishing edits. Vendor publication
  uses the same presence and absence checks. Personal metadata is outside
  the read set when `--no-local` is selected.

- **D180 Compiler source boundary.** The compiler, installed tools, SDK
  exporter, benchmark driver and report validator are implemented in Fai.
  Only the runtime and Cranelift adapter contain Rust sources. The native
  dependency check also covers their test targets and optional features.
  Build from the verified published producer. The public archive preserves
  the former compiler, comparison workflows and release sources for recovery.
  Release and package identities stay with the original repository.

To change a locked decision: update this log **and** the table in `AGENTS.md`,
and note the migration in the affected decisions.
