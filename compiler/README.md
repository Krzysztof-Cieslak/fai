# Fai-written compiler

This private package implements the Fai compiler. The published `0.3.0-alpha`
compiler builds the current sources. Start
with [building the installation](../docs/DEVELOPMENT.md#building-the-self-hosted-compiler),
[running one test](../bootstrap/README.md#running-one-compiler-test) and
[qualification criteria](../docs/BOOTSTRAPPING.md).

## Installed tools

`host/bin/installer.fai` is the public launcher entry point. The installer
is a standalone native program built by the self-compiled Fai toolchain.
`host/src` contains shared inventory, process and project-file operations.
`host/installer` implements selection, downloads, archive verification and
recoverable installation. `host/vendor.json` pins the additional Fai packages
used by these tools. The launcher has no runtime dependency on a compiler
checkout, Cargo or an active default compiler. See [Development](../docs/DEVELOPMENT.md)
for the build and named tests.

`host/src/ProjectToml.fai` drives the pinned TOML lexer, scalar readers and
table builder for both tools. One loop walks inline values using explicit
container frames. Reading the resulting tree recurses only through the
bounded nesting depth, so a large lockfile or vendor inventory can contain
many sibling entries on a compiler task's stack.

`host/bin/client.fai` starts the installed `fai` client. It shares modules
under `src/tooling` with the self-built compiler. After checking the
installation, `WorkspacePipe` sends immutable source revisions to private
`fai-compiler` processes. The editor controller uses `ToolWire` to exchange
versioned JSON messages. Children use independent pipes; the client retains
the caller's streams. The [installed regression suites](integration/) drive
these interfaces from isolated projects.

`CliGrammar` is the source of help and valid switches. `CliParse` checks
operands and conflicts. `CliWorkspace` locates the nearest manifest and
chooses standalone, fresh or warm execution. `CliActions` selects the
operation, project policy and output mode. The host executes the typed request
once. Exact compiler dispatch passes the original argument vector to the
selected installation. For package, publication, toolchain and daemon
reports the same Fai client reads one result and `CliOutput` formats both
streams. Program I/O, subscriptions and workspace responses have their
own transports and do not send this final report.

`CliDiagnostics` renders the resolved diagnostics and command results for
`check`, `fmt` and `build`. `Issues` resolves locations against the request's
own snapshot. `ClientOutput` reports errors even when a worker cannot start.
`TestConsole` formats the selection header, live test events, summary and
versioned JSON envelope.
`TestJunit` associates inline contracts by source and ordinal, matches named
failures to their assertion sites and escapes XML output. `TestRun`
freezes source coordinates before execution, checks that streamed results
agree with the final report, and publishes the artifact atomically. A lost
reply after test submission produces `FAI0008` without repeating the suite.

`PackageGraph` defines the dependency model and selector rules shared by
`PackageSearch` and `PackageLocked`. The solver requests candidate batches
as it encounters constraints and keeps a cache scoped to one solution.
`PackagePolicy` selects which recorded graph to restore, which keys an
update targets and which new shared pins replace local preferences. A
target can match a root or transitive alias, a path, or a repository and
subdirectory. Ambiguity is checked by logical identity within one graph.
`PackageProvider` retains source objects and manifest locations. A valid lock
can be checked without any request for new candidates. `ProjectLoad` verifies
the observed manifests and lock before committing metadata.
`PackageCommand` handles one metadata command per session. It requests root
selection, a dependency preview and a name lookup only when required. It
selects inspection, lock preparation or a vendor snapshot and carries the
original target list through to the report. `PackageEdits` derives declarations
from the selected root's preview, generates new package files and checks
version intent. `PackageReport` compares matched
root/target graphs and traverses incoming edges for `deps why`. The host retains
the original manifest documents, source checksums and atomic publication.
An edit keeps its preview's configuration root, lock context and file
observations. A concurrent change to an input, including the appearance
of an absent optional file, invalidates publication.
`PackagePublication` selects members and version intent, the destination,
portability rules, the prior release for each package and public API changes.
`PublishGit` resolves member handles and verifies Git refs. `PublishReceipt`
retains the journal through atomic publication.
`PackageRoots` chooses workspace members, targets and executable identities.
`PackageLayout` filters directory entries before the client descends,
then assigns the complete inventory to library, test and executable scopes.
The host checks every returned path against that inventory and maps failures
to their original manifest fields. A dependency supplies only its library.

`EditorSession` owns each language server's open documents, saved example
results and project restoration generation. `EditorRequest` decodes requests,
asks the host for workspace reads and produces one terminal reply. `EditorText`
indexes line starts and non-ASCII boundaries for the negotiated encoding.
Its checkpoints are ordered by both byte and UTF-16 offset. A position
inside a scalar rounds forward and a long column stops before the line
ending, without a linear scan from the start of the line.
`EditorResults` converts byte spans against their own source identity and
assembles editor responses. `EditorFormat` aligns complete lines with the
pinned `Diff` algorithm, groups adjacent edits, and clips the requested
selection using the document's position encoding. `LanguageServer` multiplexes the LSP transport and
background project updates. Neither source storage nor a pending update grants
permission to publish diagnostics for an older generation.

`DaemonControl` runs once per daemon. It tracks the initialized connections
and outstanding requests, receives monotonic elapsed times, and answers status
and idle-expiration requests. The host serializes only these control messages.
Concurrent snapshot reads, raw program streams and worker supervision run
outside the control lock. A request remains active through its terminal frame;
a tap releases that guard as soon as its subscription is acknowledged.

`ProjectInspection` assembles `IndexView` from per-file `Navigation` queries.
An inspection carries a registry of source ids, paths, package origins,
visibility and selection. The workspace reuses a view only at the same
database revision and with an identical registry. A document depends on its
source bytes as well as its typed symbol data, so an edit inside an
unchanged span can update the text returned by `fai query docs`.
On a repeated inspection `WorkspacePipe` compares the full registration
and import bindings. An unchanged registry permits a `navigate` request
with just the operation and the keys of the edited files. Fai validates
those keys and reads all new bytes before replacing the snapshot. A
different source set, role, binding or intervening compilation requires a
complete request. When documents change, the view removes their old names
before adding any new ones, so simultaneous renames can exchange names.
The workspace publishes new source bytes, membership and navigation data
together. A rejected operation or registry retains the last accepted view.
`IndexQuery` resolves names and one-based Unicode-scalar coordinates, walks
call and dependency graphs and renders the public CLI results.
`IndexEditor` uses the same bindings for hover, definitions, references,
signature help and inlay hints. `IndexTokens` classifies resolved occurrences.
`IndexCompletion` applies package visibility and lexical scope to completions
and fixes. `IndexRename` edits a separate database snapshot, then compares
binding identities in source order. The active snapshot remains available
after successful and rejected renames.

The bootstrap builds use the checked-in source files in `src/vendor`, with
release commits and checksums in `vendor.json`. They are ordinary compiler
sources without standard-library privileges. No package checkout, Git access
or network service is needed to build them. To refresh a pin, review the
release sources, update the commit, version and checksums, then run
`python3 scripts/tests/test_tooling_sources.py --restore` in a checkout
with that commit available. Run the same command without `--restore` to
verify the complete offline inventory.
The import script gives the SemVer comparator the local name
`Semver.compareVersions` to avoid shadowing `Prelude.compare`. Verification
checks both the original bytes and the exact local substitution.

## Query model

`Query.Database inputKey queryKey inputValue result` owns typed inputs, pure
evaluators and the memo table. An evaluator requests inputs and other queries
through `Input` and `Demand`. The continuation receives the answer and may
request a different dependency next time. The engine replaces the previous
edges when the evaluator completes, even if its result stays equivalent.
The equivalence predicate must preserve every fact that consumers can observe.
Keys and inputs must support structural comparison; computations and
continuations are never compared.

Each memo records when its value changed and when it was last verified. Reads
validate dependencies in their original order, stopping at the first changed
edge. A clean read on a verified revision skips dependency traversal. The two
list queue bounds resident entries in insertion order; a zero capacity retains
all results. Persistent ordered dictionaries share unchanged paths between
snapshots. An explicit work stack handles deep dependency chains. A trace
belongs to one request and records executions, hits, cutoffs and edge checks.

Each full program database retains up to 229,376 query results. Storage
grows on demand. The full compiler test suite includes per-file type
environments, layout proofs, generated harnesses and encoded worker units.
It must finish without evicting results. The compiler build has a tighter guard
of 131,072 results with zero evictions across the front end, ownership
and code generation. An unchanged request must execute zero queries,
including when the native object cache is already warm.

One package worker can retain two database snapshots, for selections with
and without test sources. The first switch shares immutable data. On later
switches `ProjectInput` first validates the request against the active
snapshot, including every `keep` key. `Query.syncInputs` then compares all
current input values with the resumed snapshot and applies differences
through its own subscriptions. Input stamps from different histories are
never compared. Rejected snapshots leave the previous selection usable.
The native artifact list and the request counter stay with the worker.

`QuerySession` runs readers on immutable snapshots, rechecks the current input
revision at publication and between chunks of 128 engine transitions, and
restarts obsolete reads. A single evaluator step, including a file parse, can
run to completion between checks. Completed readers of the same revision
merge their results. A cancelled task cannot lose the session's channel token.
`FixedPoint` models bounded monotone groups of recursive facts. Ordinary
cycles return the offending key. The experiments cover both descending borrow
facts and ascending reuse facts. The compiler tracks recursive groups in
the source graph separately from the lowered call graph, which can include
generated functions or lose calls through inlining.

`Query.indexed` adds a reverse index for repeated requests over a resident
workspace. Completion order supplies a topological order. A changed input
enqueues its immediate readers. A changed result enqueues its own readers;
equivalent results stop propagation. A priority queue coalesces changes and
stops at the requested key. A fresh subtree can be evaluated on an explicit
stack while updating an existing reader. Each completed query subscribes
at a priority strictly after its dependencies and before that reader.
If a new dependency breaks the established order,
the index detaches the unfinished query, the pending queue and their transitive
readers. All other subscriptions stay current. The ordinary demand stack
resumes the unfinished query, detects cycles and revalidates detached results
as needed. They subscribe again after their dependencies. The trace counts
both directions of the edges visited while detaching. Eviction and concurrent
publication discard the affected index and retain ordinary memo validation.
Standalone `Query.create` retains the pull-only behavior.

Module lookup observes each name's list of providers, including absence
and duplicates. Resolution uses the upper-case identifiers in the source
to select possible bindings, while navigation retains the full scope.
Package type facts follow these bindings and public aliases transitively.
A file that can reach more than 128 package modules with such facts uses
the full type environment. Every file still sees implicit standard names.
Signature checks follow referenced aliases and effect atoms, and failed
checks retain the full catalog for diagnostic details. The backend first
groups mutually dependent files, then finds precise recursive definitions
within each group.

## Front end

`SyntaxQueries` connects source bytes, positions, tokens, layout, parsing,
item summaries and formatting. A parser consumes both source text and token
ranges, so `1` → `2` reaches the tree even with identical token categories
and byte spans. Item summaries exclude body positions and text; formatting
retains trivia. File-relative spans are half-open UTF-8 byte ranges. Typed
node IDs index per-file arrays built from reversed lists. `Pretty` measures
groups in Unicode scalars and delays line suffixes until punctuation is final.

## Native emission

`NativeBatch` verifies ownership before emitting each definition. The
[list tests](tests/NativeListTests.fai) lower recursive functions from Fai
source, compare generated objects across edits and reject invalid ownership
transfers and recursive destinations. `Machine` and `MachineJson` describe
the [private Cranelift protocol](../bootstrap/PROTOCOL.md). `ObjectStore`
keys an object by its instruction batch and tool identity and verifies the
object when reading it back.

The private executable is named `fai-boot` in the package and installed as
`libexec/fai-compiler`. Its `program` mode provides the full language.
The following narrower modes are useful for testing individual passes.

## Scalar compiler

`fai-boot scalar check FILE...` checks a single local source group. Every file
declares one module. Definitions support explicit public/internal/private
signatures, private inference, local bindings, direct saturated calls,
recursion, `Int`, `Bool`, `Unit`, `if`, unary negation, `not`, arithmetic,
comparison and short-circuit operators. `Runtime` makes the default console
available for `writeLine` of a literal or `Int.toString` expression. Unsupported
syntax produces a located diagnostic. No user file receives intrinsic access.

`ScalarQueries` embeds `SyntaxQueries` in the same database. Positions live
in each file's site table; a definition uses root-relative node IDs. Explicit
signatures cut the type inference graph. `ScalarBackend` computes a separate
decomposition for calls across module and signature boundaries, with a small
query for each definition's outgoing edges. An observed scalar parameter
propagates back through direct forwarding calls. The direct ABI omits only
unobserved parameters; every actual still evaluates in order. `ScalarAbi`
checks this proof and the typed calls. `Flow` computes implicit arguments for
control-flow joins and keeps self-tail arguments in registers. General
recursion uses ordinary calls. The launcher only supports the default runtime
and `main : Runtime -> Unit` with an optional Console effect.

The native driver takes trusted absolute tool paths from the harness:

```text
fai-boot scalar build MODE ADAPTER IDENTITY CACHE WORK CC SDK [FLAGS...] -- ENTRY [FILE...]
fai-boot scalar session MODE ADAPTER IDENTITY CACHE WORK CC SDK [FLAGS...]
```

The first form selects the entry file, checks all files, then links just the
reachable definitions and the launcher. `WORK` must be fresh. `MODE` is
`default`, `no-fold`, `no-borrow` or `no-loops`. A session reads a command
and the complete set of paths on each line, separated by tabs. `check`
checks all files, `objects` demands every definition, and `build` selects
the first path as the executable entry. The private text protocol excludes
tabs and newlines in paths. The tool configuration and cache identity are
fixed during a session. Each response includes a version and explicit success
or failure; failures never return a stale executable.

The measured query work excludes enumerating files, reading their bytes,
rendering all results and invoking external tools. These operations still
cost time proportional to input or output size. The session retains only its
latest successful artifact selection in memory. Its external work directories
and persistent objects are owned by the harness.

## Functional compiler

Use `fai-boot functional check FILE...` or substitute `functional` for
`scalar` in the build and session commands above. The checks report the
inferred types of local binders as well as definition signatures. The
`functional audit MODE FILE...` command reports ownership operations for
independent inspection. Modes are `default`, `no-inline`, `no-constructors`,
`no-loops`, `no-borrow`, `no-tokens`, `no-stack` and `no-reuse`.

`FunctionalFile` gives expression and pattern slots stable identities within
each definition. `Algebra` resolves nominal constructor families and expands
transparent aliases. `Unify` solves shared type graphs with levels, path
compression and an iterative occurs check. Generalization names all the
types within a binding together. Readback checks expansion bounds before a
large inferred type reaches a renderer. `PatternMatrix` specializes the
current column, including alternatives, for coverage and usefulness.
An incomplete match lists absent outer constructors in declaration order.
When all outer constructors occur, the diagnostic suggests covering the
remaining nested patterns or adding a catch-all. An incomplete parameter
instead suggests binding the argument and matching it in the body.
Operand errors use the types known at the failed equation, before defaulting
unresolved numbers to `Int`. The reported context distinguishes function
application, record operations, operators, collection elements and branches.
Structural unification keeps the solutions of completed components for
diagnostics. Tuple fields are checked left to right. A record literal contributes
its common fields in written order before a missing-label error, while field
layout and display keep their canonical order. A failed occurs check never
installs a recursive binding. An expression error can leave a provisional
type for editor queries and for checking other definitions in the same file.
Callers retain argument, result and effect constraints, including the forcing
effect of a private initializer. The original error belongs to its declaration.
A group that depends on a provisional type supplies no checked definition,
native representation or contract entry. Repairing the declaration restores
those results through ordinary query invalidation.
The workspace's opaque type owners are inserted in sorted name order.
Adding a transparent type can rebalance the declaration dictionary while
leaving this shared inference input identical.
After a syntax error, the editor can still inspect intact top-level
declarations. It omits the affected declaration and any signature left
without a binding. The document uses separate query keys for this view,
retaining normal dependency tracking and the original byte ranges. An
ordinary check still reports the syntax errors. Other files and native
queries cannot use the recovered declarations. A missing public signature
can use a provisional type in its suggested edit.
When comparing a function argument, the solver remembers the first error
while checking independent tuple components and both sides of an arrow.
Record comparison stops at its first failing field. These rules also apply
inside nested products. A callback input reverses the effect inequality
while preserving the written order of the argument's fields.
An invalid numeric operand leaves a fresh numeric constraint for the other
operand. An over-applied function reports its full type and the required
arrows before checking the individual arguments. A failed self-application
retains the finite function shape, with a fresh input replacing the cyclic
equation. For a failed recursive group the checker also examines each body
with its peers' defaulted types. A repeated diagnostic at the same site
appears once, while distinct mismatches remain visible.
Interface diagnostics retain the written qualifier and the whole method
assignment separately from the initializer's own range. Missing methods
are listed in declaration order. The order stays in the declaration used
for reporting; inference and native dispatch share the same canonical
method dictionary when those declarations are rearranged.

`FunctionalLower` sequences field and argument evaluation, lifts lambdas,
separates saturated direct calls from partial and indirect applications,
eliminates directly matched constructors, and expands small nonrecursive
helpers within a file. The copy budget is shared across nested helpers.
For an eligible cross-file call the `Wrapper` query returns only a
primitive operation and the permutation of its parameters. This lets
arithmetic, scalar conversions, text, byte and array operations use the
caller's concrete types, including inside a generated fold. An eligible
forwarder to an SDK operation uses its original argument and result layout.
Arguments are evaluated before applying the
permutation. Repeated, missing or computed operands disqualify a wrapper.
Changing a body that remains ineligible leaves callers warm.
`Anf` records native integer and uniform representations. The
control-flow graph has explicit join arguments; backwards liveness determines
the other values needed on each edge. `Ownership` inserts acquire and release
operations, including distinct cleanup on each branch. Borrowing propagates
over recursive call components and respects changing loop arguments. `Reset`
pairs dead projected cells with later constructions and eligible calls.
It can route storage to the reconstruction of a loop argument, releasing
the unused token on a terminating path. A branching builder can reserve
one caller-supplied cell for its result and carry up to two more projected
cells to same-width constructions. A join keeps a slot only when all
predecessors supply the same identity and width. Single and double tree
rotations can therefore recycle all of the old nodes.
`OwnershipVerify` checks ownership counts, loan lifetimes, calling conventions,
token consumers and outgoing transfers before native emission.

`AffineRecursion` recognizes one recursive result used in an integer
product, optionally followed by addition. `FunctionalLower` carries the
pending scale and optional offset through a private join. A zero multiplier
never skips an iteration. `no-affine-recursion` disables just this rule;
an ordinary sum can still loop and `ReturnContexts` can still save list
heads in consumed or copied cells. `BorrowScan` checks the same list cursor
after all accumulator slots on every incoming edge.

`DirectPrefix` looks for adjacent calls that finish applying a known
function. The first call saves one or two words. Only the second call can
use that result, and it must supply exactly the last argument. Once the
calling conventions are known, a consuming direct entry can accept all
these owners together. A direct Int/state result also requires an immediate
decode to the same representation. The analysis counts at most 512 units
of blocks, bindings and operands per entry. `no-direct-prefix` keeps the
ordinary applications without changing lowering or borrow inference.

`NativeBatch` emits a direct register entry, a static closure and uniform
bridge for each named function. Lifted closures are static when capture-free,
stack-resident when used only as saturated callees in their frame, and
heap-allocated otherwise. A recursive list constructor can pass its tail
destination through the loop. Small mutually tail-recursive groups can share
control flow when all rewritten calls return directly and the bodies have
no frame-local addresses. Other calls retain normal native frames. The
launcher uses the runtime's entry shim, including leak checks and optional
RSS reporting.

Direct entries and their imports share the target's register convention.
ARM64 uses Cranelift's default convention for up to eight integer words
or eight floating-point components. `Tail` reserves two integer registers
there. On x86-64, `Tail` supplies the extra registers above the default
budget of two results (one on Windows). Indirect calls retain the ordinary
uniform interface. The adapter checks wide JIT imports against their
definitions in the same image.

An indirect call can use a permanent closure's code address when its
descriptor and arity match. A bounded loop can carry that address as an
extra block parameter if every back-edge passes the unchanged callback
and every use agrees on arity. A zero address selects ordinary application,
including for partial applications and closures with captures. Capture-free
two-argument Int addition and subtraction can keep immediate inputs tagged
through a single overflow-checked operation. The fallback consumes both
original words so full-width boxed inputs retain wrapping arithmetic.

`ValueShape` derives immediate, pointer and field information from physical
parameter types. A complete in-order read of up to eight known uniform fields
followed immediately by release or reset can transfer the parent in one call.
The runtime acquires children before relinquishing a shared parent. Integer
conversions occur after transfer. Mutable recursive links, generic fields
that can store raw Float bits, and incomplete or interleaved reads retain
ordinary projections. A matched input pair can supply storage for a boxed
return even through an expanded constructor helper.

The functional target currently understands explicit local source groups,
the core primitive types, `List`, `Option`, `Result`, user-declared unions
and transparent aliases, and a small set of primitive operations. It
supports pure and Console-using programs plus forwarded callback effects.
The full standard-library source graph, general capability rows, opaque
definitions and package imports still require additional language coverage.

## Data and generated loops

`fai-boot data check SDK FILE...` authenticates nine standard-library sources
against the digests in `Library` and adds them under reserved input identities.
`data audit MODE SDK FILE...` includes those modules and synthesized functions.
`data build` and `data session` take the same arguments as `functional build`
and `functional session`, including the SDK after the linker argument. User
paths cannot name the reserved inputs. A changed standard source requires a
review of the native rules as well as a digest update.

The solver unifies structural record rows with disjoint label constraints.
Closed field positions sort by label; initializers still evaluate in source
order. Integer-spelled expressions use their inferred numeric representation.
The parser rounds decimal Float spellings by exact midpoint comparison when
one hardware operation on exact operands is insufficient.

`Anf` represents a scalar Float as a binary64 register. Fixed tuples and
closed records of up to eight Floats travel as groups of registers through
branches, recursive edges and direct calls. The low-level signature selects
the private Cranelift convention above two results. At a uniform boundary the
group becomes a data cell with raw scalar slots; a generic constructor can
also supply boxed fields. The reader checks that layout before loading
components. Mixed products use the runtime's scalar bitmap.

`NativeRule` specializes saturated numeric and buffer readers. `IndexProof`
tracks signed lower bounds and strict upper bounds for one buffer at a time,
intersecting evidence at joins. Native array writes require a sole local
owner and enough capacity. Shared updates and growth use the runtime. A
same-type map over a materialized numeric array can keep a unique buffer;
fixed Float record elements additionally require the complete expected
header and a sole owner before writing a field.

Generic reads and updates inspect the array descriptor to distinguish
raw Float slots from uniform elements. A straight-line sequence can share
that test. In a multi-buffer copy loop, layout predicates can travel through
the header when every transition keeps the original buffer or performs a
layout-preserving update or private copy. A parameter swap, replacement,
growth or unknown helper result needs a fresh test. Capacity, bounds and
ownership checks continue to refer to the current buffer.

`TextChain` flattens concatenations in operand order. A direct decimal append
can use a raw integer and include the next literal suffix. `NativeText` checks
the visible byte length before comparing a literal of up to 16 UTF-8 bytes;
two overlapping loads can cover an odd width without touching bytes beyond
the window. Appending a short literal in place requires a unique local owner,
inline storage and sufficient capacity. The operation preserves shared strings,
views and the runtime's ASCII length information.

`Pipeline` recognizes direct standard producers, maps, filters and left
folds, sums and lengths. Literal callbacks and known saturated named
functions can run directly. Crossing a stage requires a bounded proof of
totality, purity and scalar element types. A retained source is traversed
in place; unknown callbacks, nested lifted lambdas and unsupported pipelines
keep their library calls. `CollectionLower` emits each loop under its
owner and source site, with independent call, ownership and object queries.
The loop parameters include its captured inputs. A changed helper body can
therefore regenerate a loop without replacing the caller's machine code.

For `List.foldl` on a materialized input, `Pipeline` reserves up to eight
sites per definition. A known binary step can be called directly if its
accumulator or element is `Int`, `Float`, `Bool`, `Char` or `Unit` at that
call site. This limits the extra objects linked after an unrelated edit.
A literal with up to 16 expression nodes can run in the loop even when
both operands are aggregates. A preceding effectful map still finishes
first. The loop forwards captures and row offsets, with the same release
points as the original step. A generic step can pass a numeric box through
the entire loop. The loop materializes a captured pair or `Result` before
evaluating the seed.
A branching literal that might lose a reuse opportunity keeps its lifted
callback. The private `no-ordered-list-fold` control retains the earlier
pure and total list loops, literal expansions, range fusion, chunk folds
and hash scans.

`List.foldl (step k) seed xs` can use a remaining site when `step` takes
exactly three arguments and `k` is an evaluated local with a known
resource-free type. The same scalar accumulator or element test applies.
The loop carries the local from this invocation and calls the existing
entry with its row offsets, `k`, accumulator and element. If a generic
parameter needs a box, the caller supplies it once before the seed.
The private `no-partial-list-fold` control disables just this case.

`ArrayElements` proves integer contents for each array value across a
bounded set of callers. `no-int-array-drop` retains the final slot scan
while keeping proven reads and writes. `no-element-ranges` disables both
uses of the proof. `shadow-bounds` checks the descriptor and initialized
slots before a proven integer buffer's last local release.

Additional controls are `no-native`, `no-spread`, `no-bounds`,
`no-collections`, `no-callbacks`, `no-fusion` and
`no-map-reuse`. Run `fai --no-local --frozen -C compiler test
tests/OptimizationControlTests.fai` for the individual settings. See
[native controls](../bootstrap/README.md#choosing-an-optimization-test)
for instruction and allocation checks.

## Compiler services

`program` uses the full default runtime and a verified selection of standard
sources. A file has one top-level module and can contain nested modules.
Bare values, constructors and operators resolve to local binders first,
then the current module's declarations, the nearest enclosing declarations
and finally the automatic Prelude. Declarations can appear after their uses.
An explicit module path still selects the named provider.
`compiler/src/Main.fai` is the compiler's own entry; the other `src` files
are its library. The file-list commands below take local source groups.
The [workspace service](#workspace-service) also accepts package graphs and
editor buffers from the private distribution's native host.

```text
fai-boot program check SDK FILE...
fai-boot program observe SDK FILE...
fai-boot program audit MODE SDK FILE...
fai-boot program snapshot MODE SDK ENTRY [FILE...]
fai-boot program profile MODE SDK FILE...
fai-boot program build MODE ADAPTER IDENTITY CACHE WORK CC SDK [FLAGS...] -- ENTRY [FILE...]
fai-boot program run MODE ADAPTER WORK SDK [--library PATH]... ENTRY [FILE...] [-- ARG...]
fai-boot program test MODE ADAPTER WORK SDK [--library PATH]... [OPTIONS...] FILE...
fai-boot program session MODE ADAPTER IDENTITY CACHE WORK CC SDK [FLAGS...]
fai-boot program --target TRIPLE workspace MODE ADAPTER IDENTITY CACHE WORK CC SDK [FLAGS...]
```

`check` performs semantic analysis only. `observe` adds the source positions,
binder IDs and instantiated types of local reads. `audit` emits the ownership
projection for independent verification. The verified SDK supplies the
default runtime declarations. `Headers`, `Url`, `Stream` and `TextPairs`
contribute type declarations to this selection. The loader omits the standard
library's inline contracts; user contracts are checked in their own file.
The program entry can supply a custom runtime. The launcher checks the
application and starts the scheduler when construction or execution needs it.
An executable that reaches `fai_benchmark_begin` or `fai_benchmark_end`
owns its allocation measurement interval. Its launcher omits the automatic
whole-program interval, including when only the runtime builder reaches
the marker. Unused foreign declarations leave automatic reporting active.
For `let main = f`, the launcher forces the binding with its offset arguments
and applies the resulting function to the runtime. An incompatible argument
labels the actual runtime declaration, including the standard default.

### Types and representations

Effect argument positions propagate through recursive type declarations
and aliases. During application the solver collects shared effect demands
and honors variance in callbacks. A bound stays open if a supplied argument
forwards it or if a parameter of a returned function can still contribute,
including functions inside products. For example, a pure fold callback can
consume a reader with an arbitrary effect. When forwarding an open callback
into a row with a fixed prefix, the prefix accounts for its own capabilities.
Only additional effects enter the tail. Instances check their complete method sets and
effect bounds. Source declarations retain opaque names outside the provider;
physical signatures use the expanded representations.

Recursive references use their declared monomorphic type when available.
Execution effects follow actual applications and forced values, so constructing
a suspended recursive call keeps the callback effect on its arrow. A contract
can consume a pure stream at the empty effect, while an effect supplied by a
property binder stays open. After checking the group's signatures, inference
closes residual effects that occur only in results, including effects stored
in records and data types. A parameter of a returned function can still supply
an effect. Reading a pure initializer has no forcing effect; an initializer
that executes a capability remains effectful.
Built-in operator values such as `(+)` become
typed, capture-free functions; their generated binders do not appear in
source queries. A local type called `Runtime` shadows the default bundle.

The native call graph groups resolved source references first. Lowering
refines each demanded group with its actual calls and generated loops.
This keeps unreferenced definitions out of an executable's ownership and
calling-convention queries. Whole-program audits still request every body.
Failures in demanded functions preserve the original definition and are
located against the current source revision. Only launcher validation
reports an invalid entry signature.
In a directory workspace, a selected executable checks all declarations in
each file reached by `main` or its runtime. An independent program's
diagnostics remain available to a workspace check without blocking this build.

Open records receive leading integer offsets. The compiler can abstract
the offsets of certain local lambdas, aliases and partial applications. It
evaluates an already supplied argument once and stores it for later uses.
The `RowClosures` fixture exercises multiple record layouts. Computed local
data and destructuring bindings stay monomorphic. A later constraint on the
stored value can establish an earlier projection's layout even when the two
uses are in different match arms.

Direct options use the payload as the `Some` value. `None` is an immediate
when every payload is a pointer; otherwise it is a distinct immortal sentinel.
Crossing between the two conventions replaces only the absence marker.
Concrete Float payloads and nested options that could clash with a marker
keep the ordinary layout. An eligible direct `Result` returns an owned payload
and a raw tag. A bounded, resource-free tuple or record payload can use two
through seven separate uniform words. Resource handles, generic result
payloads and uncertain shapes remain boxed. Fields,
closure environments, first-class calls and comparisons cross explicit
uniform conversions. Bounded same-file dictionary selections can evaluate
the receiver's branches, bind captures, and run a selected scalar method
directly. A local choice between two literal instances can keep just the
Boolean evaluated at its original binding. Up to four direct uses, including
aliases, read that saved result. Effects and traps in the condition still
occur once, before intervening statements or method arguments. Computed
method initializers, escaping aliases and unknown receivers keep ordinary
dispatch. Compare identical
source with `no-options`, `no-results` or `no-dictionaries`.

For an eligible `(Int, state)` pair the direct entry returns the owned
uniform state followed by a raw integer. A first-class return rebuilds the
boxed pair in source order. Branch joins and compatible recursive transfers
keep both lanes together. `no-spread` disables this representation and Float
aggregate spreading. `no-scalar-replacement` additionally disables separate
Result tags and payloads. A `List.map`
directly over `List.range` can build the
output spine without the input spine, evaluating each bound once. A length
consumer can count matches without an intermediate filtered spine when the
element type is known to be free of native resources. `no-fusion` keeps the
intermediate sequences. The compiler itself uses these shapes in its builders
and reports.

`no-static` disables permanent data construction in the `program` compiler.
Closed compact cells can contain immediate values and relocations to other
permanent objects, including full-width integer boxes and capture-free
functions. Both absence markers become the uniform `None` tag in stored fields.
An escaping partial application of a known function can use a permanent
prefix of one to eight such slots. A saturated application still runs.
A mutable link or a pending storage token prevents the substitution.
Each copy of a combined mutual loop carries its own private literal graph.

### Comparing compiler generations

`snapshot` streams JSON lines. On success the first line contains
`schemaVersion`, `ok`, the definition `count` and the SHA-256 digest of the
launcher instructions. The remaining lines enumerate the executable's
definitions in name order. The typed view records local node IDs, literal
bits, binders, resolved targets and the solved types of expressions and
locals. Identical solved types share an index in a per-definition table.
The physical view records any change caused by representation expansion.
Generated loops identify their owner. The owned view includes ordered
operations, acquisition and release, token origin, control-flow edges, block
parameters, register layouts, parameter release classes, call conventions and closure placement. Each
line also identifies the exact encoded native batch. An error response or
a truncated stream invalidates the comparison.
The `storage` array lists `[token, width]` pairs in block-argument order;
`free` lists the tokens released on each of the two outgoing paths.

`profile` checks all definitions, including unreachable functions. It
demands lowering and the call graph, calling conventions, ownership and
verification, native instructions and batch encoding in that order. Each
family gets the database returned by the preceding family. The response
contains work counters, milliseconds and a digest for every instruction
batch. This timing excludes native object construction and linking.
The [qualification commands](../bootstrap/README.md#compiler-self-build)
also measure end-to-end requests and check the emitted objects.

### Requests and isolation

Session commands are tab-separated `check`, `objects`, `build`, `run`
and `test`, with the same file lists and per-request worker options as above.
`begin-check` takes a complete file list and starts the first file's check
on a snapshot. `finish-check` reads the latest file list, discards a superseded
continuation and checks the current revision. A same-revision read merges
with work completed by intervening requests. `cancel` releases the pending
snapshot. The protocol holds at most one suspended read; the separate
`QuerySession` API also supports concurrent readers. A single process
owns the session and its fresh work directory.

Private test inspection uses `inspect SUBJECT FILE...` for a source group
with the SDK, `inspect-bare SUBJECT FILE...` for a group without it, and
`inspect-sdk MODULE SUBJECT` for an already authenticated embedded input.
`SUBJECT` is `-` for a frontend observation or a qualified definition for
typed IR, ownership and machine instructions. Generated definitions have
separate ownership reports and hashes of the actual AOT and JIT encodings.
The same session performs checks, builds and supervised executions.
Inspection accepts no expected answer or native code from the test.

`inspect-revision sdk FILE...` or `inspect-revision bare FILE...` replaces
the entire source group, including removal of the last file. It returns
membership, source and line identities, syntax and item trees, located
dependencies, diagnostics, signatures, shared local types and query work.
`inspect-locality FILE...` runs the local and interprocedural provenance
analyses on verified definitions. It includes sites, reasons, escape paths,
field summaries and convergence information. These facts are diagnostic:
they grant no permission to mutate data or use non-atomic counts.
`inspect-image FILE [DEPENDENCY...]` includes the ordinary launcher, the
first file's exported functions and all definitions they reference in the
same source group. This lets a test worker call an exported closure with
an explicit allocation measurement window.

`run` and `test` use [isolated native workers](../bootstrap/PROTOCOL.md#jit-worker).
Compiler queries and objects stay warm across requests, while worker
results are evaluated afresh. `--library` requires an absolute shared
library path. The AOT driver takes the native objects in its linker flags.
User foreign calls marshal scalar, text and Unit values. Only authenticated
standard declarations use the raw runtime ABI.

For a named test image containing at least 32 units, discovery and case
workers can reuse Cranelift's compiled functions in the session's private
directory. Every worker validates its own image and rebinds symbols before
execution. From 128 units, supported machine relocations can be saved using
unit-local symbol positions. Stencils and native code share one 32 MiB limit.
`no-jit-cache` disables this reuse. One-shot `run` requests keep their
original worker and storage behavior.

Discovery projects the names and source sites of literal `Test.describe`,
`Test.test`, `Test.focus` and `Test.skip` trees into a separate query. Only
an unapplied single-argument function or literal lambda can be omitted from
the discovery image. The compiler still checks and lowers every body and
reports its warnings. Computed trees, names and callback initializers use
ordinary evaluation. The isolated `Test.manifest` worker determines paths,
focus and duplicates in both modes. `full-discovery` keeps the entire suite
available for comparison. File-group test replies include `discoveryUnits`
per suite. Execution always receives the original bodies.

`test` accepts `--seed`, `--trials`, `--size`, `--timeout-ms`, `--discovery-ms`,
`--cleanup-ms`, `--list`, `--filter`, `--deny-focused` and `--examples`. Defaults are seed 1,
100 trials, maximum size 100 and 30 seconds per worker. Discovery runs
separately from named cases. Each leaf gets a private temporary directory.
The discovery limit also bounds compilation of each named worker; it
defaults to the worker timeout. A running named case receives cooperative
cancellation on expiry and up to five seconds of cleanup by default. The
client forwards the public command's discovery, test and cleanup settings.
Pure discovery never loads a project's native libraries.
`example` and `forall` use `Test.checkExample` and `Test.checkForall`.
The compiler first checks whether it can lower the original contract. An
unsupported expression produces `FAI6002` before generator selection. The
lowering query keeps the detailed reason for compiler inspection.
Generator construction resolves Prelude types by identity, honors
module-local overrides, ranks finite cases and splits recursive fuel across
fields and collection elements. In the installed client, `Headers` uses
the authenticated `TextPairs.arbitrary` generator after checking for a user
override. Only the synthesized driver can use that internal binding across the SDK boundary.
It generates, shrinks and displays ordered pairs of strings, including when
the table occurs inside a collection. Tuple combinators support two through
four elements. Expansion is bounded to 128 applied types, 64 alternatives
per union, 32 fields per alternative or record, and 1,024 graph entries
and edges. Unsupported generators, uninhabited types and ambiguous overrides
fail individually. Run `fai --no-local --frozen -C compiler test
tests/ContractTests.fai` for the compiler's contract handling. The
[execution checks](../scripts/compiler_tests.py) also run library contracts,
samples and native programs.

### Workspace service

The [private client](../bootstrap/README.md#native-client-qualification)
uses the ordinary project loader to obtain source ownership, dependency
aliases, selected targets, lock policy and native link inputs. The Fai
service reads the selected texts and constructs the module directory,
including lexical nesting, import aliases and public re-exports. A module's
identity includes its package and source role. Library definitions are
visible to sibling executables and tests, with `internal` access limited
to one package. Development dependencies apply only in test scopes.

The service loads all standard modules from the SDK, verifies each source
digest against `Library.complete`, and keeps the trusted source keys
separate from every user key. `Prim` calls and host-ABI declarations are
available only to these trusted modules. The caller cannot assign a module
name, visibility, type or code-generation rule to supplied text.

`DocumentIndex` joins the current positions with typed bodies.
`FunctionalQueries.Navigation` validates and orders those records for direct
workspace reads. Only `FunctionalQueries.Document` renders JSON and computes
the digest used by the external `describe` protocol. Tests decode the wire
representation independently and compare both views across edits.
The Fai index contains lexical binding identities and ranges, qualified
uses, calls, constructors, inferred types, fields, documentation, contracts,
and module aliases. It keeps display types separate from physical types so a
public opaque alias stays abstract. Effect labels use the same display names
as their interfaces. Distinct interfaces that display alike retain separate
entries. Direct string concatenation retains the `Prelude.++` token range
in this index without adding a call to the native dependency graph.
If an unannotated, independently inferred binding fails at a function
application, the index can display the parameter, result and effect types
that were resolved. Provisional types are confined to the document.
They cannot satisfy another definition's type check or reach code generation.
Compact and detailed documents both carry distinct global references in
first-use order. The capability query follows these edges transitively,
including through standard modules, and retains nested interface names.
`TypeSearch` parses a type pattern and
compares its shape against the visible schemes, including repeated variables
and open records. CLI and editor projections run in the compiler workspace.
The host attaches native URIs and source text to the requested locations.

`fai query memory` resolves a definition from this view and requests its
`MemoryOf` result. `MemoryBodyOf` projects verified ownership operations and
native representation decisions onto a control-flow graph. The projection
keeps expression slots independent of source coordinates. `MemoryGraph`
follows calls with actual callback and storage arguments, accounts for
uniform bridges, and groups recursive calls and loops before combining
path bounds. It retains one level of captured callback identities. Private
list results can flow to a later traversal when all links and the terminator
are accounted for. A body exceeding 8,192 blocks and ownership steps or a graph
exploration reaching 192 call contexts or 32,768 regions, sites and edges
produces an explicit `analysisLimit` at the affected entry. Calls left
unexplored contribute unknown costs. Only the memory query requests these
results. `MemoryQuery` resolves evidence against the current source registry,
including locations in helpers and the owners of generated loops. See the
[public result schema](../docs/CLI.md#fai-query-memory-target---explain).

`MemoryEffects` counts Fai result objects at authenticated native entries.
Include possible error payloads, integer boxes and any wrapper that the
selected calling convention actually constructs. Keep unrecognized calls
unknown. A native operation that invokes a function value, such as cleanup,
needs an explicit callback edge. For byte and text conversions, a borrowed
full-range slice can retain a source buffer, and even an exclusive String
can be a view. The `uniqueInlineString` condition excludes those views.

Run `fai --no-local --frozen -C compiler test tests/StandardMemoryTests.fai`
to check the standard library's zero-allocation guarantees. One named case
loads the authenticated `std/` sources from the checkout, enumerates public
and private bindings, and calls the memory query for each binding in a shared
workspace. The catalogue separates calls, initializers and traversals, with
one-based input positions for ownership conditions. It checks both total
heap objects and data cells. A lost bound, a changed condition or a new
zero result needs review. Inspect the reported symbol with `fai query memory
<target> --explain --message-format=human` before editing the expectations.
The native Perceus tests independently measure `List.reverse` with private
links, a retained list, a retained suffix and shared elements.

Identical requests share an immutable workspace view. A changed callee
can therefore update its caller's inferred types even when that caller's
source bytes stayed identical. Comments can move positions independently of
type and native work. A library build starts at the selected public and
internal definitions and follows their dependencies, including generated
loops. Tests keep their captured source coordinates after releasing the
request's database snapshot.

See [the wire formats](../bootstrap/PROTOCOL.md#workspace-requests) for
request framing, artifact lifetimes and test progress.
