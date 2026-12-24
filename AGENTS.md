# Fai — Agent & Contributor Guide

> **Compiler:** `0.3.0-alpha` uses the self-hosted implementation in `compiler/src/`.
> Work on the Fai implementation and its named tests. The published
> `0.3.0-alpha` installation bootstraps new compiler builds. Fai 0.2.0 is the
> final Rust compiler and remains stable.
> Rust language-phase crate names in historical implementation notes below refer
> to that implementation. Do not rebuild it in CI or change it to match Fai.
> Read `docs/BOOTSTRAPPING.md` and `docs/DEVELOPMENT.md` before compiler work.
> `compiler/src/tooling` owns the client grammar, help, validation and command
> selection, package source ownership, resolution, publication policy,
> code intelligence, the language server and daemon control.
> The native host supplies process, storage, transport and workspace services.
> The runtime and Cranelift adapter
> remain native. Stable 0.3.0 is reserved for the tooling migration.
>
> The Fai compiler owns parsing, formatting, name resolution, types, incremental
> queries, optimization, reference counting, instruction selection and test
> synthesis. `fai build` produces a native executable and `fai run` executes
> through a JIT worker. A per-workspace
> `fai-server` holds the warm query database and serves a thin CLI client over
> MessagePack JSON-RPC, backed by an on-disk content-addressed object cache;
> `--no-daemon` opens a fresh workspace. Read commands are served **concurrently** on
> cloned database snapshots (the lock is held only to sync inputs and clone a
> snapshot, not to run the command), and an input change **cancels** in-flight
> reads, which retry on the new revision. The data layer (M4) is built:
> **discriminated
> unions and transparent type aliases, `match` with exhaustiveness/redundancy
> checking, structural records with row polymorphism, a native `Float`, and
> structural ordering** — all compiling to native code (monomorphic records use
> constant-offset projections; *row-polymorphic* field access and `{ r with … }`
> update compile via **offset-evidence passing** — integer field offsets threaded
> in as leading arguments, like dictionaries). **Opaque types** are built: a
> **`public opaque type`** exports a type's name but not its definition (a union's
> constructors, an alias's representation), **file-scoped** — transparent within
> its declaring file, abstract elsewhere (named, held, passed, and compared
> structurally, but not constructed, deconstructed, or seen through) — so `Dict`
> and `Set` now hide their node constructors (declared `opaque` in their own
> modules, with `Prelude` re-exporting the names via transparent aliases).
> Interfaces & capabilities (M5) are
> built: **`interface` declarations and `{ Name with … }` instances** compile to
> dictionaries with type-directed method dispatch; the overloaded operators
> (`+ - * / %`, `= <>`, `< <= > >=`) are **methods of the std interfaces**
> `Num`/`Eq`/`Ord`, and programs may declare their own **symbolic operators**
> (F#-style precedence); and the host effects — **`Console`, `Clock`, `Random`,
> `FileSystem`, `Env`** — are **capabilities**: interface instances bundled in a
> `Runtime` record that `main` receives, with **row-polymorphic least authority**
> (a function requests `{ console : Console | _ }` and accepts any larger runtime),
> realized by that same offset-evidence passing. The
> standard library is a set of real compiled modules under **`std/`** (embedded
> at build time): an auto-imported `Prelude` (the core types `Option`/`Result`/
> `Dict`/`Set` with their constructors, the free functions
> `identity`/`const`/`not`/`compare`, the `Num`/`Eq`/`Ord` operator interfaces,
> and the capability interfaces with the `Runtime` bundle) and qualified operation
> modules (`List`, `Array`, `Option`, `Result`, `Dict`, `Set`, `String`, `Int`,
> `Float`, `Char` — e.g. `List.map`, `Array.map`, `Int.toString`). The few Rust
> intrinsics are prelude-private, reached only as `Prim.*` inside `std/`; a
> **saturated call to one of these clean re-exports is inlined to its primitive**
> (the intrinsic inliner, run before reference counting), so the wrapper adds no
> call of indirection at a use site. A
> contiguous, growable **`Array 'a`** (Vector-style: O(1) index, in-place update
> when uniquely owned via Perceus, an unstable in-place three-way introsort) complements the
> linked `List`, built on a small set of array intrinsics with the rest pure Fai and written
> with `[| 1, 2, 3 |]` literals. `Array.withCapacity` clamps negative capacities
> to zero; construction and growth check the complete allocation size before
> allocation or pool access, aborting beyond the platform's layout limit.
> **`Array Float` stores its elements as raw, inline
> `f64`s** (the buffer self-tags on the first float `push`, so generic construction
> needs no evidence), so a concrete index loop reads and writes the raw slots with
 > no per-element box and drops in O(1) — a generic (type-variable element) access
> re-boxes at the boundary (the no-monomorphization ceiling). A monomorphic,
> **fixed-shape float aggregate** (a `(Float, Float)` tuple, or a closed record of
> all-`Float` fields up to eight wide, e.g. `Vec2 = { x : Float, y : Float }`) that
> does not escape is **scalar-replaced**: held as its `f64` components in registers
> (a spread parameter occupies several argument registers, spilling to the stack
> past them) and **returned via a multi-result signature when the result fits the
> target's return-register budget** (no heap cell), reassembled into the in-cell
> `f64`-slot layout only where it crosses a uniform/generic/first-class boundary —
> so vector/matrix algebra and `(Float, Float)`-returning helpers compute
> allocation-free, while an escaping or heap-resident aggregate keeps the boxed
> cell. An exactly returned self-call in a spread-result entry can carry its
> aggregate components through a native loop; broader boxed-result and nested
> aggregate shapes remain deferred. The default float return-register budget is AArch64 eight, x86-64 System V
> two, and Windows x64 one. On x86-64, entries already taking spread aggregate
> parameters can use a private eight-Float return ABI; other wider results stay
> boxed. This keeps existing loop eligibility and uniform boundaries intact.
> Reuse & in-place update (M6) are built:
> reference counting is **precise and ownership-based** (A-normal form, drop at
> last use, borrowing projections), a dead data cell is **reset and reused** in
> place for a same-size construction (so `map`/`filter` over a unique list
> allocate zero fresh cells, falling back to copying when shared). The reset is
> placed at the cell's death point — **before** a recursive call bound in a `let`
> when the reconstruction lives in a following branch — so a "recurse, then
> rebalance" function (a balanced-tree `insert`/`remove`) rebuilds a uniquely-owned
> search path in place (an O(n) build, not O(n log n)); the reuse token is threaded
> to each branch's construction and **freed** on a branch that builds nothing. So
> that factored code reuses too, a **general helper inliner** (`helper_inlined`,
> layered on the intrinsic prim inliner) folds **small, non-recursive, intra-file
> helpers** into their callers before reference counting (transitively, binding each
> argument so representation is coerced as at a call boundary; non-recursive callees
> are found via a full intra-file reference-graph SCC analysis, so the inlined graph
> stays a cycle-free DAG) — so `Dict`/`Set` `insert`/`remove`, written through a
> `bin` smart constructor (and `singleton`/all-`bin` `balance`) rather than
> hand-inlined nodes, still recycle a unique tree's cells in place, while the larger
> rotating `balance` stays a shared call. **Inter-procedural reuse-token passing**
> then lets a freed cell cross that call: a function records, per definition, the
> size-classed reuse tokens it can consume (its `reuse_signature`, a monotone
> fixpoint over the call graph with early cutoff, like borrow inference) and gets a
> **token-taking specialized entry** `{base}__reuse`; a caller forwards a cell it
> freed but could not recycle locally into such a call (passing the token in a
> leading register, with a runtime null/wrong-size fallback). So `insert`/`remove`
> hand the matched search-path node they free to `balance`, which recycles it — a
> rotation-heavy unique build now allocates one cell per entry rather than ~3. The
> specialized entry is a separate object linked only where a reachable caller
> forwards to it, so the per-definition primary object (the cache firewall) is
> unchanged. `{ r with … }`
 > updates a unique record in place, and **argument borrowing** lends
> inspect-only parameters at direct calls (with an owned-ABI wrapper for the
> first-class value form). Borrow inference is **inter-procedural**: a parameter
> only forwarded to another function's borrowing parameter is itself borrowed
> (a borrow fixpoint over the call graph, across modules). Direct calls use a
> **register calling convention**: a direct-callable definition
> (non-row-polymorphic, ≥1 parameter) has a register-passing entry
> `fn(env, a0, …, aN)` (a scalar `Float` in an `f64` register), a saturated call
> passes its arguments in registers, an over-application direct-calls the saturated
> prefix and `apply_n`s the rest, and a `let g = f` function alias is
> copy-propagated to a direct call; the first-class form keeps the uniform
> spilled-array ABI via the wrapper, and row-polymorphic/nullary entries stay
> uniform (proper tail calls are future work). **Combinator pipelines are
> deforested**: a maximal chain of *directly-nested* standard combinators — a
> producer (`range`/`Array.init`/`Array.repeat`/a list-or-array literal),
> transformers (`map`/`filter`), and a consumer (`foldl`/`foldr`/`sum`/`length`/
> `all`/`any`/`find`/`member` or a terminal `map`/`filter` builder), for `List`
> and `Array` — is recognized **by resolved symbol identity** (just before
> reference counting, so editing a combinator's body never changes what fuses) and
> rewritten to **one synthesized self-tail-recursive loop** that materializes no
> intermediate sequence (a small literal is **unrolled** to straight-line code
> instead). The loop is reference-counted and tail-flattened by the ordinary back
> end (so a unique producer is still recycled and it runs in constant stack), takes
> the raw-scalar register ABI, and **inlines a literal element lambda** (so
> `Array.sum (Array.map (fun x -> x*2) (Array.range 0 n))` becomes a zero-alloc,
> zero-dispatch register loop); a non-literal element function (e.g. a composed
> `transform`) is still applied via `apply_n` (the residual dispatch is separate
> work). It is **behavior-preserving** — only directly-nested intermediates fuse
> (a shared/`let`-bound sequence stays materialized, walked by the loop) and a
> stage fuses only when its element function is **pure and provably total**
> (effects, possible traps, and unproven termination are barriers). Literal
> elements and producer arguments keep their strict evaluation, so cross-stage
> reordering is unobservable. The synthesized loops are
> emitted like the mutual-recursion combined loop (the driver gathers and
> code-generates them across the AOT/JIT/bundle/contract paths); fusion is skipped
> inside the standard library itself (so the combinators stay tested by their own
> contracts). Fused numeric sources honor each producer's count and wraparound
> rules; reverse cursors never step past the minimum signed integer.
> **Composed and partially-applied closures are confined** by a local
> reduction pass run just before reference counting: a point-free value built from
> `>>`/`|>`/`identity`/`const` and partial application — including one bound at a
> top-level value (a *constant applicative form* like
> `transform = (fun x -> x + 1) >> shift 3`, which, being unmemoized, would
> otherwise be *rebuilt* at every use) — is reduced by inlining the value, reducing
> the compositions (`(f >> g) x → g (f x)`, recognized **by resolved identity**, so
> a body edit or a shadowed operator never changes what reduces), flattening curried
> partial applications into saturated direct calls, and beta-reducing applied
> lambdas. The reordered operands of a composition must be **pure** (so an effectful
> composition is left intact), CAF inlining is intra-file, and the pass is skipped
> in the standard library — so the residual same-file helpers fold via the inliner
> and a now-arithmetic pipeline deforests into a register loop (the
> closure-construction-and-first-class-call workload becomes a zero-allocation
> loop). Contracts (M7) are
> built: **`fai test` runs the first-class `example`/`forall` declarations**, and
> **`fai check` eagerly evaluates the closed `example`s** (reporting a failing one
> as the located `FAI6001` without a separate `fai test`, in the same isolated
> worker; `--no-examples` opts out, and the language server does it on save). The
> property-testing framework is
> **dogfooded in the standard library** (`std/testing/Test.fai`: a pure splitmix64 `Gen`,
> an `Arbitrary 'a` bundle of generator/shrinker/renderer, type-directed
> combinators, and the `checkExample`/`checkForall` driver with shrinking); the
 > compiler synthesizes, per contract, a harness that composes those combinators
> for the binders' (monomorphized) types and **checks it in a supervised isolated
> worker** — the same machinery as `fai run` — so a generated input that drives a
> body into a runtime trap (e.g. division by zero) fails *that* contract as a
> located **`FAI6003`** and the run resumes after it instead of aborting; the
> **daemon serves `fai test`**, streaming per-contract `$/testEvent`s (warm output
> matches `--no-daemon` apart from elapsed time). Human output identifies each
> contract by kind and location, then summarizes passes, failures, crashes,
> timeouts and contracts not run or blocked before execution. A failure is a located **`FAI6001`** with a shrunk
> counterexample (an ungeneratable binder is **`FAI6002`**). User **records and
> ADTs** (including
> recursive ones like `Dict`/`Set`/`Tree`) generate too, via a synthesized
> top-level `Arbitrary` definition per type (a recursive type is a self-reference;
> every synthesized function is capture-free, closing over values by partial
> application). The **size budget is consumed as node fuel** — split across a
> constructor's recursive fields (a recursive list splits again across its
> elements) — so **mutually-recursive types and recursion through a collection
> field** (e.g. `Rose (List Rose)`) generate without blowing up, the base case is
> the **minimal-rank** constructor, a type with no finite value is reported
> **`FAI6005`**, and a user-supplied **`Arbitrary T`** in the contract's module
> **overrides** the synthesized generator for a user record/ADT (an ambiguous
> override is **`FAI6006`**). (Splitmix needs **bitwise `Int`
> intrinsics** — `Int.and/or/xor/complement/shiftLeft/shiftRight/shiftRightLogical`
> — and float bit-reinterpretation needs `Float.fromBits`/`toBits`, both added
> as part of this work. The default `Float` generator is **finite and
> size-bounded** (never NaN/inf); an opt-in `Test.floatAll` covers the full
> IEEE-754 domain.) A standard **language server** (`fai lsp`, the `fai-lsp`
> crate) is built: it reuses the warm Fai compiler workspace to serve
> diagnostics, hover (type, `///` docs, and contracts), go-to-definition,
> completion (whose chosen item resolves its `///` docs and contracts lazily via
> `completionItem/resolve`), signature help, document & workspace symbols,
> find-references,
> rename, quick fixes (apply a diagnostic's suggested edit, add a missing public
> signature, qualify an unbound name), inlay hints (inferred binder types),
> semantic tokens, and document formatting over stdio, backed by offset-addressed
> code-intelligence queries (`hover`/`definition`, context-aware `completion`,
> signature help, the `references` reverse lookup that also drives rename, code
> actions, inlay hints, semantic tokens, and the symbol outline). Editing is
> incremental (range sync + `didSave`), with client position-encoding negotiation
> (UTF-8/UTF-16), range and on-type formatting (a newline reformats the construct
> just completed), and diagnostics re-published for every open file so a
> cross-module edit refreshes its dependents. **Type-level effect rows** over the
> capability model are built: every arrow carries an effect row of the
> host-capability interfaces applying it *uses* (`a -> b / { Console | 'e }`; a
> bare arrow is pure), inferred and **required on every public signature** (a
> binding that performs an undeclared capability — or declares an unused one — is
> **`FAI5001`**), so a function's reach is visible in its type. Effects close the
> closure-laundering hole (a captured capability rides the closure's arrow),
> propagate through the standard combinators (`List.map`, `>>`, …), and are erased
 > at runtime. Effect subsumption is **deep**: at a function application an
> argument is related to its parameter by a directional `⊆` that recurses with
> variance — **covariant** under arrow results, tuples, records, list elements,
> and an interface's effect argument, and **contravariant** under arrow parameters
> — so a less-effectful function is accepted where a more-effectful one is expected
> at any depth, and arguments flowing into one shared effect variable **union**
> their effects (point-free composition of differently-effecting functions,
> `consoleFn >> clockFn : … / { Console, Clock }`). The non-effect structure still
> unifies, and every *non-argument* position unifies strictly (mixed `if`/`match`
> branches are not laundered; an effectful function is still rejected where a pure
> one is required). **Effect-parameterized interfaces** are built: an interface
> parameter used after `/` is an **effect** parameter (`interface Logger 'e = log :
> String -> Unit / 'e`), inferred from use (a parameter used as both a type and an
> effect is **`FAI3019`**); an instance forwards its body's effect into that
> parameter (a console-backed logger has type `Logger { Console }`, written with
> effect-row braces, the polymorphic form `Logger 'e` needing no new syntax),
> dispatch incurs the value's effect argument, and an instance method that
> performs an effect its declaration does not admit is rejected (closing the
> dictionary-laundering hole). **Hash-based associative containers** are built:
> alongside the ordered `Dict`/`Set` BSTs, an unordered **`HashDict`/`HashSet`**
> give O(1)-average lookup/insert/membership over a **structural hash primitive**
> (`Prim.hash` → the runtime's `fai_hash`, the peer of `Prim.compare`, agreeing
> with structural equality so equal values hash equally). They are flat
> **open-addressing** tables (a power-of-two `Array` of slots, linear probing,
> backward-shift deletion) that keep value semantics like `Array` — copy-on-share
> with in-place update when uniquely owned, so a threaded build mutates the backing
> array in place and allocates only the per-entry cell — with unspecified (but
> deterministic) iteration order; the ordered `Dict`/`Set` remain for sorted
> iteration and range use. `Prelude` re-exports the names so signatures use them
> unqualified, and the associative-container benchmarks (`fib_memo`,
> `set_dedup`, `dict_histogram`, `graph_bfs`, `union_find`, `option_path`,
> `game_of_life`) run on them. **Effect-carrying data types and a lazy `Stream`**
> are built: an effect parameter may now ride a user `type`/alias parameter (not
> just an interface's), so a plain data type can store an effectful suspension in
> its type — kind inference is a per-file monotone fixpoint that classifies even
> mutually-recursive types that thread an effect. On that, **`std/io/Stream.fai`** is a
> lazy, pull-based, effect-carrying sequence `Stream 'a 'e` (the strict-ML `Seq`
> shape with an effect row): an opaque sequence of available or deferred elements whose
> transformers (`map`/`filter`/`take`/`flatMap`/`zip`/`scan`/…) are pure and
> compose, while terminal consumers (`fold`/`toList`/`forEach`/…) drive the effects
> and return `Result _ String` (an `Err` on a mid-stream `Fail`). It powers
> **progressive file & stdio reading**: `FileSystem` gains chunked handle ops
> (`openRead`/`openWrite`/`openAppend` → opaque `Reader`/`Writer`, `readChunk`/
> `writeChunk`, `closeReader`/`closeWriter`) and `Console` gains `write`/
> `writeError`/`readLine` (stdin), each blocking call parking on the blocking pool
> under the scheduler (direct style, no awaitable type); lazy sources (`fileLines`/
> `ofReader`/`stdinLines`, with `decodeUtf8Lines` buffering UTF-8 across chunks) and
> sinks (`toFile`/`toStdout`/…) bridge the two, and a handle closes when its stream
> is dropped (reference counting). A **NodaTime-style date & time library** is built
> under **`std/datetime/`**: the opaque, validated, nanosecond-precision value types
> `Instant`/`Duration`/`LocalDate`/`LocalTime`/`LocalDateTime`/`Offset`/
> `OffsetDateTime`/`Period` (each stored as integer day/nanosecond counts, the
> calendar via the standard civil↔days conversion) plus the `DayOfWeek`/`Month`
> enums, with ISO-8601 `toString`/`parse` everywhere and a `DateTimeFormat`
> custom-pattern engine. It is pure but for `Instant.now`/`OffsetDateTime.now`,
> which take the `Clock` capability — now also offering `localOffset` (the system
> UTC offset in seconds, a new `fai_clock_local_offset` runtime primitive) so local
> wall-clock time is available; full IANA time zones / `ZonedDateTime` are deferred
> (the library is offset-based). Later
> milestones (performance tuning at scale, …) define the *intended* interface we
> build toward. The design is locked (see the decision table below).

This document is the orientation guide for anyone — human or AI agent — working
on the Fai compiler. Read it first. For the design rationale (locked decisions
and standing risks) see `docs/MEMORY.md`; remaining and proposed work lives in
the issue tracker; for the language by example see the `samples/` directory.
For work on the Fai-written compiler, read `docs/BOOTSTRAPPING.md`. Each
supported feature includes its incremental behavior, optimization and evidence.

---

## 1. What is Fai

Fai is a small, **strict, pure, statically typed functional language** in the
ML / F# / Elm family, with a native, ahead-of-time compiler written in Fai.

It deliberately has **no object orientation and no .NET/runtime host**: no
classes, no inheritance, no namespaces. The single OO-flavored feature is the
**interface** — a named set of related function signatures — whose only
constructor is an **interface instance**, `{ InterfaceName with <methods> }`
(giving existential, dynamically dispatched values).

`Fai` is a working name; the file extension is `.fai`.

## 2. Design goals (why "AI-first")

Fai is designed so that **AI agents can generate, verify, and iterate on code
with high confidence**. Every design choice serves one of these goals:

1. **Verifiable boundaries.** Full type inference internally, but every
   `public` value carries an explicit signature. Agents can reason about a
   module from its exported signatures alone.
2. **Determinism & purity by default.** No ambient side effects. Clock, random,
   environment, file system, and network are **capabilities** — ordinary values
   threaded in from `main`. A function's reach is visible in its type.
3. **Machine-readable feedback.** The compiler emits structured JSON
   diagnostics (and an LSP) with stable error codes, so agents get precise,
   parseable error locations and fixes.
4. **Low-entropy syntax.** One canonical format (enforced by `fai fmt`) and a
   small, regular grammar, so there is essentially one correct way to write a
   given program.
5. **Intent that is checked.** `///` docs describe intent for humans, while
   first-class `example` and `forall` declarations state checked facts and laws
   that the compiler type-checks and the test runner verifies. Agents write
   intent; the toolchain proves or refutes it.
6. **Fast compiles.** Tight feedback loops matter more for agents than peak
   runtime speed. The architecture favors compile throughput (uniform value
   representation, no monomorphization by default, parallel/incremental builds).

## 3. Locked design decisions

These are settled. Changing one is a deliberate, documented event (update this
table **and** the decision log in `docs/MEMORY.md`).

| Area | Decision |
|---|---|
| Family | Strict, **pure**, statically typed functional (ML/F#/Elm) |
| OOP | None, except **interfaces** (sets of function signatures); **interface instances** `{ Name with ... }` are the only constructor (→ existentials) |
| Modules | One top-level module per file; **nested modules** (`module Name = …`) group declarations and are addressed by a qualified path. Within a file the enclosing module sees *every* nested member (`Inner.name`); across files `public` members are visible everywhere and `internal` members only within the same origin (`Outer.Inner.name`). Bare names resolve outward lexically (inner shadows outer) |
| Qualified names | A cross-module/nested member is reached by a dotted path: a **value/constructor** as `Module.name` / `Outer.Inner.name` (a field-access chain), and a **type/interface** as the same dotted form in type position (`Module.Type`, `Outer.Inner.Type`). Identifiers cannot contain `.`, so a qualified name is one interned dotted symbol |
| External modules | File-level **`import dependency.Module [as Alias]`** binds a direct dependency's library module; **`public import`** re-exports that module under the current module. Imports precede ordinary declarations, bind modules only, and preserve original symbol/type identity. Local/std modules remain automatic; conflicting names require `as`. Imports resolve through loader-supplied package environments. |
| Visibility | Three tiers, `public > internal > private` (default). **`public`** exports a binding/type/interface through its module. **`internal`** exports it only to files of the **same package origin**, including that package's executable and test scopes. Legacy directory sessions share one user origin. Embedded sources retain their separate trusted identity; a disk path, including `<std>/…`, never grants library privileges or replaces an embedded input. A cross-origin `internal` reference is **`FAI2020`**. `internal` is name-level, composes with `opaque`, and is rejected on `foreign`/nested modules (like `public`). Private members retain file-local visibility. |
| Public API | Every **exported** (`public` or `internal`) binding **requires an explicit type signature** (Haskell-style, on its own line above the definition); a missing one is **`FAI3003`**. An exported surface may not name a type, interface, or effect atom of narrower reach (a `public` signature naming an `internal`/`private` type, or an `internal` signature naming a `private` type) — **`FAI2015`**. Names are checked in their declaration's lexical module scope, including qualified nested references. An opaque type may keep a private representation |
| Recursion | Module-level bindings are **mutually recursive** (no `rec` keyword) |
| Layout | **Indentation-significant** (offside rule); `fai fmt` pins exactly one canonical layout (2-space indent, no tabs) |
| Type variables | F#-style leading tick: `'a`, `'k 'v` |
| Equality | `=` (equal) / `<>` (not equal), structural; undefined on function-typed values (→ an `Eq` operator method at M5; see Operators). An operand that is or *may be* an immediate at runtime — an immediate/`Int` type, or a type variable / nullary-bearing union / `List` — compiles to an **inline** word compare guarding the runtime `fai_equal` fallback. A **monomorphic, fixed-shape tuple or closed record of immediate/`Int` fields** (no direct `Float` field) compiles to an **inline, short-circuiting field-wise** compare in layout order, rather than one `fai_equal` over the boxed aggregate (each `Int` field keeps the immediate guard; a boxed/nested field uses the borrowing structural call); only a `Float`-bearing or otherwise-not-fixed-shape always-boxed operand calls unconditionally |
| Ordering | `< <= > >=` are **structural** over any non-function type (a runtime `compare`; constructor tags order by declaration, records by sorted label); undefined on functions. `Float` uses IEEE total order in every context, distinguishing signed zeros and NaN signs/payloads consistently with bitwise equality and hashing. Generalizes like equality (→ an `Ord` operator method at M5; see Operators). Same inline fast paths as equality — a polymorphic comparison whose runtime value is an immediate (e.g. an `Int` key in a generic `Dict`) is an inline compare, and a fixed-shape tuple/record of immediate/`Int` fields is an inline lexicographic field compare, not a call. The structural **hash** (`Prim.hash`, backing the hash containers) has the same inline fast path: an immediate/`Int`/`Float` (or possibly-immediate) operand hashes inline (the splitmix64 finalizer on the payload), so an `Int` key hashes without a call |
| Arithmetic | `+ - * /` **overloaded over `Int`/`Float`** (F#-style); unconstrained numeric type **defaults to `Int`**; **no implicit `Int`/`Float` coercion** (use `Int.toFloat`/`Float.toInt`). Unary `Float` negation flips only the sign bit, preserving zero signs and NaN payloads (→ `Num` operator methods at M5; see Operators) |
| Operators | **Symbolic identifiers** with **F#-style precedence** (derived from the operator's symbols; no fixity declarations); written infix, named as `(op)`. Built-in operators are **std interface methods** — `Num` (`+ - * / %`), `Eq` (`= <>`), `Ord` (`< <= > >=`) — defined in `Prelude`; **user-defined operators** resolve like names (module-local + `Prelude`). `&&`/`\|\|` stay short-circuit sugar; `::` is the built-in `List` constructor. *(Built at M5.)* |
| Comments | `//` line, `(* ... *)` block, `///` doc |
| Misc syntax | `[1, 2, 3]` lists, `::` cons, `List 'a`; `[\| 1, 2, 3 \|]` array literals (`Array 'a`; expression-only, no array patterns); `\|>`, `>>`, `++`; `true`/`false`; `if/then/else`; 64-bit `Int`/`Float` |
| Sequences | Two sequence types: the linked **`List`** (head/tail recursion, pattern matching, `::`/`[…]`) and the contiguous, growable **`Array`** (`Array 'a`, O(1) index, in-place update when unique — Vector-style semantics, an array name per the ML family, contiguous + Perceus rather than Haskell's ST/freeze or Elm's RRB tree). `Array` is a built-in `Con` (global like `List`, no import); its API mirrors `List` (collection-last) with safe total `get`/`set : … -> Option` plus partial `unsafeGet`/`unsafeSet` (out-of-bounds aborts like `/`). Built on a small set of Rust intrinsics (`Prim.array{WithCapacity,Length,Get,Set,Push,Repeat}` and private ownership helpers), the rest pure Fai. A boxed element is one uniform slot word; **`Array Float` stores its elements as raw, inline `f64`s** (self-tagged at runtime, so generic construction needs no evidence) — concrete index loops read/write the raw slots with no per-element box, while a generic (type-variable element) access re-boxes at the boundary (the no-monomorphization ceiling). An unboxed `Array Int` is unnecessary (a small `Int` is already an inline immediate) |
| Algebraic types | Discriminated unions (`type T = \| A \| B 'a`; the leading `\|` is optional — `type T = A \| B` is the same union, and `fai fmt` adds it — but a single nullary variant still needs it, else `type T = A` is an alias); transparent type aliases (`type Id = …`, acyclic). A `public opaque type` exports the name but not the definition (see Opacity) |
| Tuples | **Structural**; values `(a, b)`, type `'a * 'b` (`*` binds tighter than `->`) |
| Parameter patterns | A function, local function, lambda or method parameter can destructure an argument with a pattern that covers its whole type. Each parameter occupies one source argument position. An uncovered alternative is `FAI4001`. Use `match` for refutable cases. |
| Records | **Structural with row polymorphism**; no duplicate labels (lacks constraints); `{ x = 1.0, y = 2.0 }`; dot access; `{ r with ... }` update; field punning in patterns; `type Point = { ... }` is a **transparent alias** (unless `opaque`); **closed by default** `{ x : T }`, anonymous-open `{ x : T \| _ }`, named-open `{ x : T \| 'r }` (named only to thread the tail to the result); **patterns mirror this** — `{ ... }` closed (names all fields), `{ ... \| _ }` open (ignore rest; required for row-poly scrutinees); extension/restriction (incl. binding a pattern tail) is future work (tracked as a proposal) |
| Opacity | A **`public opaque type`** exports the type's name but **not** its definition — a union's constructors / an alias's underlying type. **File-scoped**: transparent within its declaring file (build, match, project freely), abstract everywhere else (named, held, passed, compared structurally, but not constructed, deconstructed, or seen through). `opaque` requires `public`. Cross-file use of a hidden constructor is **`FAI2018`**; of a hidden representation (field access, record construction, `{ r with … }`) is **`FAI3018`**. `Dict`/`Set`/`HashDict`/`HashSet` use this to hide their node constructors |
| Inference | Hindley–Milner + let-generalization + **rows / row unification / lacks constraints** + **effect rows** (a parallel effect-row union-find over arrows). Signature checking uses deep effect subsumption and preserves distinct, arbitrary quantified effect tails; a signature cannot hide a returned callback's effect or erase a forwarded effect variable (**`FAI3004`**). Other unifications remain strict; exhaustiveness checking covers `match`. A parameter's **kind** (type vs effect row) is inferred from use — for interfaces *and* user `type`/alias declarations (a per-file monotone fixpoint, so mutually-recursive effect-threading types like `Stream`/`Step` classify correctly); a parameter used as both is **`FAI3019`** |
| Generics | **Uniform boxed representation + dictionary passing** (no monomorphization by default) |
| Interfaces | Compiled to **dictionaries**; instances (`{ Name with ... }`) are existential values. Parameters are **type or effect** (kind inferred from use): an effect parameter (`Logger 'e`) is supplied with an effect row (`Logger { Console }`) and threads the methods' effects (see Effects) |
| Effects | **Capabilities as explicit values** (interface instances flowing from `main`); **row-polymorphic capability records give least authority**. **Type-level effect rows** layer over this: every arrow carries an effect row of the host-capability **interfaces it uses** (`a -> b / { Console, FileSystem \| 'e }`; a bare arrow is pure), inferred and **required on every public signature** — a binding that performs a capability it does not declare (or declares one it never uses) is **`FAI5001`**, so a function's reach is visible in its type. Effects are **used, not held** (calling a method incurs its interface's effect; holding/forwarding a capability is pure), close the closure-laundering hole (a captured capability rides the closure's arrow), propagate through the standard combinators (`List.map : ('a -> 'b / 'e) -> List 'a -> List 'b / 'e`, …), and are **erased at runtime**. Effect subsumption is **deep**: at a function application an argument is related to its parameter by a directional `⊆` recursing with variance — **covariant** under arrow results, tuples, records, list elements, and an interface's effect argument; **contravariant** under arrow parameters — so a less-effectful function is accepted where a more-effectful one is expected at any depth, and arguments sharing one effect variable **union** their effects (point-free composition, `consoleFn >> clockFn`). The non-effect structure unifies (general ADT arguments and leaves invariant). Signature checking also uses deep subsumption while preserving quantified effect tails; other positions unify strictly (mixed `if`/`match` branches are not laundered; an effectful function is rejected where a pure one is required). **Effect-parameterized interfaces** are built: a parameter used after `/` in a method is an effect parameter (`interface Logger 'e = log : String -> Unit / 'e`, inferred from use; both type and effect is **`FAI3019`**); the effect argument is written with effect-row braces (`Logger { Console }`, `Logger 'e`, `Logger {}`; wrong kind is **`FAI3020`**); an instance forwards its body's effect into the parameter (so a console logger is `Logger { Console }`) and a method body performing an undeclared effect is rejected; dispatch incurs the value's effect argument. **Effect parameters also ride user data types**: a `type`/alias parameter used only in effect position is an effect parameter (`type Stream 'a 'e = MkStream (Unit -> Step 'a 'e / 'e)`), so a plain data type can **store an effectful suspension in its type** (the field's `/ 'e` and the type's `'e` are the *same* variable, so projecting a field yields the scrutinee's effect rather than laundering it to pure); the `Ty::EffectArg`, subsumption, instantiation, and erasure machinery is shared with interfaces, and an alias threading an effect (the `Prelude` re-export of `Stream`) substitutes effect rows in expansion |
| Contracts | **First-class `example` / `forall` declarations** (`example: e` / `forall xs: e`; peers of `let`/`type`), resolved in module scope, type-checked to `Bool`, run by `fai test` (closed `example`s are also evaluated eagerly by `fai check`, reported as `FAI6001`); `///` is human prose only |
| Named tests | Ordinary **`Test.Suite context effects`** values with an explicitly typed private `tests` root in package test sources; `Expect` returns structured checks, fixtures are scoped per leaf, discovery is pure and supervised, and each selected case runs in a fresh worker. `Test.property` uses an explicit `Arbitrary` and a pure Check-returning predicate, runner seed/count/size settings, and shrinking with assertion details. Dedicated tests use named cases/properties; inline `example`/`forall` document nearby library code. `Test.focus`/`Test.skip` are metadata, and CI uses `--deny-focused`. `Test.Suite` lists join their covariant effect bound; ordinary list types remain strict. |
| Backend | **Cranelift** native code generation |
| Channels | Bounded MPMC channels. Capacities <= 0 clamp to 1 before unsigned conversion; positive capacities clamp to the platform's index range, and buffer storage grows lazily. Closing is terminal and idempotent: it wakes senders and receivers; pending and later sends discard their payload and return `Unit`; receivers drain pre-close buffered values, then return `None`. A send may transfer the sole local owner of a compact message root to one receiver or the discard path. Independently unique inline buffers and boxed numbers can move directly or as fields of such a root. Views, nested graphs and retained aliases undergo shared publication, and already-shared counts remain atomic. |
| Memory | **Perceus-style reference counting** (pure + strict ⇒ acyclic heaps ⇒ no cycle collector); reuse analysis enables in-place updates incl. `{ r with ... }`, and resets a matched cell before a `let`-bound recursion so a "recurse-then-rebalance" `insert`/`remove` rebuilds a unique search path in place (O(n), freeing the reuse token on branches that build nothing). **Closure escape analysis** picks each `fun`-literal's cell: a non-capturing lambda shares one immortal **static** closure, a capturing lambda that provably does not outlive its frame is **stack**-allocated (its captures still released by reference counting, the cell never freed), and one that may escape stays a **heap** cell. **Biased** when a program uses concurrency: a value shared across tasks is marked (with its reachable subgraph) so its count is then manipulated **atomically**, immortal counts are reference-counting no-ops, and an exclusively-owned shared cell still reuses in place; single-threaded programs keep the plain non-atomic counts (D138) |
| Representation | Uniform 64-bit boxed/immediate values, **except a monomorphic scalar `Float`, which is an unboxed `f64`, and a monomorphic scalar `Int`, which is a raw untagged `i64`** (both in registers/locals, in direct-call parameters and results, and across tail loops) — tagged/boxed only where the value crosses a uniform slot (a data field, a closure environment, an `apply_n`/first-class argument or result, a generic position); the first-class form bridges via a wrapper. A raw `Int` lets the hot integer ops compile to bare native instructions (no tag guard, fit check, or boxing) and carries the full 64 bits without per-step boxing; raw-ness (both `i64`) is tracked by codegen, not the Cranelift type, and is part of the object-cache key. A concrete `Float` **field** of a record/tuple/constructor is an unboxed raw `f64` **slot** in its heap cell (a per-shape scalar bitmap; generic readers consult it), and a **fixed-shape float aggregate** that does not escape — a tuple of all-`Float`, or a closed record of all-`Float`, with up to eight fields — is **scalar-replaced**: held as its component `f64`s in registers (a spread parameter occupies several argument registers, spilling to the stack past them) and returned via a Cranelift multi-result signature **when the result fits the host target's float return-register budget** (AArch64 eight, x86-64 System V two, Windows x64 one — a wider result is returned as the boxed scalar-slot cell instead, since arguments spill to the stack but a multi-value return must fit entirely in registers), reassembled into the slot layout only where it crosses a uniform/boxed boundary (a generic/`apply_n`/first-class position, a field of a larger cell, a structural `=`/`compare`/`hash`), with that ABI signature-derived (register entries only). An exactly returned self-call in a spread-result entry can carry its component locals through a native loop; post-call work and frame-dependent arguments retain ordinary calls. Scalarizing `Int` inside aggregates, nested float aggregates, and broader boxed-result aggregate loops remain future work (an **`Array Float`**'s elements are already unboxed — see below; an unboxed `Array Int` is unnecessary, a small `Int` being an inline immediate). An **`Array`** is a contiguous heap buffer (header + length + inline element slots; capacity derived from the allocation size), always boxed; `set`/`push` mutate in place when the array is uniquely owned and copy when shared (the `{ r with … }` model), so values stay immutable. The element-access operations compile **inline** rather than as runtime calls: `length` is a field load, `unsafeGet` an inline bounds-checked slot load (a raw `i64` for an `Int` element, and — since **`Array Float` stores raw inline `f64`s** — the slot word reinterpreted as an `f64` for a `Float`, both with no per-access dup/drop or box; any other concrete element is the slot word with an inline tag-checked dup), and `unsafeSet`/`push` an inline in-place store on a uniquely-owned array (a raw `f64` for a `Float`, self-tagging the buffer's descriptor; releasing the overwritten boxed element inline), with a runtime fallback for the shared-copy case; an out-of-bounds index still aborts (a located fault, like `/`). This holds for a monomorphic *and* a generic (type-variable) element — so the std combinators (`Array.foldl`/`map`/`sort`) inline too; a generic element additionally branches on the array's runtime self-tag (a float array re-boxes on read, stores raw on write — the no-monomorphization ceiling for generic float-array traversal) — and the access ops are part of the object-cache key. Array **construction** (`withCapacity`, and the builders that bottom out in it — `empty`/`singleton`/`init`/`map`/`fromList`/`repeat`/…, plus the array literals and the deforested builder loops) and the `push` **grow** path likewise inline the allocator's **pooled fast path** rather than calling it: the cell's size class is computed (a constant for a literal/known capacity), its thread-local free list is popped (load the head, store the next-free pointer back) and the object header written inline, and for the grow path the elements are moved into a fresh, larger pooled buffer (a plain word move — ownership transfers) and the old buffer is pushed back onto its free list inline; the thread's free-list base is fetched once per function (via `fai_pool_heads`, loop-invariant since execution is single-threaded), and the runtime allocator (`fai_alloc_array`) is the fallback for an unpooled (large) size or an empty free list. The inlined alloc/free keep the debug leak/allocation counters balanced (a debug-only counter bump; a release build's fast path is call-free past the once-per-function base fetch). A **`String`** is likewise a contiguous heap buffer (header + byte length + inline bytes; capacity derived from the allocation size); `++` **appends into a uniquely-owned left operand in place** — extending its spare capacity, growing by doubling when full, and forking a fresh copy only when the operand is shared — so building a string by repeated concatenation is amortized O(total length) rather than O(n²), and a (right-associative) `++` chain is **left-reassociated** before reference counting so the chain feeds that in-place append (a behavior-preserving rewrite — concatenation is pure and associative and operands still evaluate left to right). A `String` is also, transparently, either that inline buffer or a **borrowing slice view** (a separate heap kind: base pointer + byte offset + length, sharing the base's bytes): char-indexed `take`/`drop`/`substring`/`split` return a view for a large piece and an owned copy for a small one (a view iff `len ≥ 32 && len*4 ≥ base`, bounding retention; small pieces of a big base copy), so slicing large regions avoids the per-piece byte copy. The two representations are indistinguishable to user code (uniform length offset, one byte reader, equality/ordering compare by content across both, the drop scan releases a slice's base — so `String` is not a child-free leaf at drop). Canonical record field layout (sorted by label text); monomorphic field access is a **constant offset**; *row-polymorphic* field access and `{ r with … }` update use **offset-evidence passing** — per row lacks-constraint, an integer offset threaded in as a leading argument (like a dictionary), composing through call chains and baked into partial applications for first-class use; dictionaries for interfaces/generics. A **monomorphic `Option` is "niche"-encoded without a `Some` cell**: when the payload is always boxed, `None` is an immediate and `Some x` is the payload pointer (a boxed payload is never an immediate, so the two never collide); when the payload may itself be an immediate (`Int`, `Bool`, `List`, a nullary-bearing union, …), `Some x` is `x` unchanged and `None` is a single immortal shared sentinel object. So `map`/`filter`-style code over a monomorphic `Option` allocates no wrapper, and a niche `Option` parameter is passed **owned** (no borrowing conversion at a call). The scheme is decided at lowering and carried on the IR's data nodes (so it survives the object cache's wire form), and is **erased where the value crosses a uniform slot** (a generic position, a closure environment, an `apply_n`/first-class boundary); equality and ordering convert to the standard form first. Nesting is not niche-encoded (an `Option (Option …)` payload uses the standard representation), and `Result` keeps its standard two-cell representation (with fused get-or-default accessors instead) |
| Calling convention | A **direct-callable** definition (non-row-polymorphic, ≥1 parameter) has a **register-passing entry** `fn(env, a0, …, aN) -> ret` — a saturated direct call passes its value arguments in registers (a scalar `Float` as an `f64` register, a monomorphic `Int` as a raw untagged `i64`), an over-application direct-calls the saturated prefix and `apply_n`s the rest. Row-polymorphic and nullary entries keep the uniform spilled-array `fn(env, args) -> i64` and keep ints tagged; the first-class value form always uses the uniform ABI, bridged by a wrapper (the static closure's code). **Wide-return exception to the default platform budget:** on x86-64, an entry already taking spread aggregate parameters can return up to eight Float components using the private Cranelift `Tail` convention. An eligible `(Int, uniform state)` tuple result uses two integer return registers on x86-64 System V and AArch64, transferring its state ownership; tuple parameters and first-class results stay boxed. Other entries and native/first-class boundaries keep their existing conventions. Proper tail calls (`return_call`) are future work. |
| Owned aggregate returns | On x86-64 System V and AArch64, direct calls can transfer two independently owned uniform tuple fields in registers. A parameter of the same pair type preserves the boxed result for reuse. Monomorphic, resource-free `Result` returns can use a raw tag plus uniform payload words at direct calls. Eligible tuples and closed records of two through seven non-Float fields are split into those words; other resource-free aggregates remain intact. The native return occupies at most eight integer registers, using the private x86-64 convention when needed. Generic, resource-bearing, unverified opaque and direct-Float payloads keep the ordinary representation. Parameters and first-class results stay boxed. Eligibility is signature-derived; the data-slot representation of `Result` is unchanged. |
| Determinism | Clock / random / env / IO are reachable only via capabilities |
| Data-cell headers | Common constructors, records, and tuples use an **8-byte combined RC/metadata header**: up to 15 fields, constructor tags 0..2047, and an eight-bit scalar-slot bitmap. Wider shapes retain the descriptor-based header. Values remain uniform 64-bit boxed/immediate words. Metadata occupies the high 24 header bits; count/state occupies the low 40, with overflow checked before exceeding 2^37 ordinary references. Metadata reads sharing the count word are atomic. Generic field access, structural operations, reuse, and row updates support both layouts; a header-size-changing update copies. |
| Standard library | Real compiled `.fai` modules under **`std/`**, embedded at build time. One **auto-imported** module, `Prelude`, owns the core types `Option`/`Result` (with their constructors), re-exports the opaque `Dict`/`Set`/`HashDict`/`HashSet` type names, and provides the free functions `identity`/`const`/`not`/`compare`; all other operations are **qualified** under per-type modules (`List.map`, `Array.map`, `Option.withDefault`, `Int.toString`, …). `Prelude`/`List`/`Array`/`Option`/`Result`/`Dict`/`Set`/`HashDict`/`HashSet`/`String`/`Bytes`/`Int`/`Float`/`Char`/`Concurrency`/`Net`/`Async`/`Stream`/`Io`/`Headers`/`Url`/`Http`/`Tls` — plus the date & time modules `Instant`/`Duration`/`LocalDate`/`LocalTime`/`LocalDateTime`/`Offset`/`OffsetDateTime`/`Period`/`DayOfWeek`/`Month`/`DateTimeFormat` — are reserved module names. **`Bytes`** is a built-in `Con` (global like `String`/`Array`, no import): an immutable contiguous **binary byte buffer**, distinct from the UTF-8 `String`, whose elements are read/written as `Int`s (0–255). It shares the inline `String` buffer representation at runtime but carries a distinct kind (so a binary buffer never compares equal to a `String`); its `Bytes` module offers `fromList`/`toList`, `fromString`/`toString` (the latter `Option String`, guarded by a UTF-8 check), `length`/`get`/`unsafeGet`, `concat`, and `slice`, built on the `Prim.bytes*` intrinsics. It is the payload type for the network capability. **Concurrency** is a capability (in the default `Runtime`): `scope`/`spawn`/`await` for structured tasks (a `scope` opens a `Nursery` and joins every task spawned into it) and bounded `Channel`s (`channel`/`send`/`recv`/`close`); `scope`/`spawn` are effect-polymorphic, forwarding the spawned body's own effect. The opaque `Task`/`Channel`/`Nursery` handle types live in the `Concurrency` module and are re-exported by `Prelude`. **`Async`** is an ordinary library module (not a capability) of high-level combinators over those primitives — `parallel`/`parallel2`/`parallel3` (fan a set of thunks out and join their results), `mapConcurrent`/`iterConcurrent` (a concurrent `List.map`/iteration), and the channel helpers `collect`/`sendAll`/`produceList`/`pipe` — each taking the `Concurrency` capability and opening its own structured scope, so the common patterns are one call rather than a hand-written nursery with manual `spawn`/`await`. It is direct-style (a unit of deferred work is an ordinary thunk `Unit -> 'a`, and a blocking step parks transparently), so it needs no monadic `Async` value or block syntax. **`Net`** is a capability (also in the default `Runtime`): TCP `listen`/`localPort`/`accept`/`connect`/`send`/`recv`/`close` and connectionless UDP `udpBind`/`udpLocalPort`/`udpSend`/`udpRecv`/`udpClose` (each datagram addressed by host/port; `udpRecv` reports the sender) over an async I/O reactor (`mio`, readiness-driven epoll/kqueue/IOCP), with `Bytes` payloads and `Result _ String` results; the opaque `Listener`/`Connection`/`UdpSocket` handle types live in the `Net` module and are re-exported by `Prelude`. Each operation runs on its task and parks on the reactor while it would block (hostname resolution for `connect` runs on the blocking pool), so a server multiplexes many connections onto the worker pool. A program that uses `Net` runs on the scheduler exactly as a concurrent one does (the execution gate triggers on `Concurrency` **or** `Net`). The few Rust **intrinsics** are prelude-private, reached only as `Prim.*` from inside `std/` (`FAI2014` elsewhere) and re-exported under clean names; a **saturated call to such a re-export is inlined to its primitive** (the intrinsic inliner), so the wrapper adds no indirection at a use site. **Two associative-container families:** the ordered `Dict`/`Set` (weight-balanced BSTs, O(log n), sorted iteration/range use) and the unordered `HashDict`/`HashSet` (flat open-addressing hash tables over `Array`, O(1) average, unspecified-but-deterministic iteration), all **`opaque`** types declared in their own modules with their node constructors hidden and re-exported by `Prelude` via transparent aliases. The hash containers build on a structural-hash primitive (`Prim.hash`, the peer of `Prim.compare`) that agrees with structural equality; they keep value semantics like `Array` (copy-on-share, in-place update when uniquely owned). The collection and `Option`/`Result` lookups offer **fused get-or-default accessors** (`Dict.getOr`/`getOrElse`, `Dict.member`, `HashDict.getOr`/`getOrElse`/`member`, `Option.getOrElse`, `Result.withDefault`/`getOrElse`/`toOption`) that return the contained value (or a default) directly, never materializing the intermediate `Option`. **`std/io/Stream.fai`** is a lazy, pull-based, effect-carrying sequence `Stream 'a 'e` (an opaque effect-carrying ADT — see Inference): pure transformers (`map`/`filter`/`take`/`drop`/`flatMap`/`zip`/`scan`/`enumerate`/…) compose, a construction kit (`empty`/`cons`/`defer`/`failed`/`unfold`) and producers (`fromList`/`range`/`iterate`/…) build streams, and terminal consumers (`fold`/`toList`/`forEach`/`find`/…) return `Result _ String` (`Err` on a mid-stream `Fail`). Progressive **file/stdio I/O** layers on it: `FileSystem` grows chunked handle ops (`openRead`/`openWrite`/`openAppend` → the opaque `Reader`/`Writer` handle types in the dependency-free **`Io`** module, re-exported by `Prelude`; `readChunk`/`writeChunk`, an empty `Bytes` is EOF; `closeReader`/`closeWriter`), and `Console` grows `write`/`writeError`/`readLine` (stdin) — each blocking call parks on the blocking pool inside a task and runs inline otherwise (the `readFile` dispatch), so streaming I/O is transparently async with no awaitable type. Lazy sources (`fileLines`/`ofReader`/`fileBytes`/`stdinLines`, `decodeUtf8Lines` buffering UTF-8 across chunks) and sinks (`toWriter`/`toFile`/`appendToFile`/`toFileText`/`writeLinesToFile`/`toStdout`/`toStdoutLines`/`toStderr`) bridge streams and I/O; a handle closes when its stream is dropped (reference counting). A `KIND_FILE` runtime cell owns the `BufReader`/`BufWriter` like the `Net` handles. A **NodaTime-style date & time library** lives under **`std/datetime/`** (each type its own module, the names re-exported by `Prelude`): the **opaque, validated value types** `Instant` and `Duration` (a UTC timeline point and a fixed elapsed length, each nanosecond-precision and stored as a whole-day count plus a nanosecond-of-day, so the range is vast), `LocalDate` (an epoch-day count, with the civil↔days calendar conversion), `LocalTime` (a nanosecond-of-day), `LocalDateTime`, `Offset` (whole seconds from UTC, ±18h), `OffsetDateTime` (a local date-time plus an offset, compared by instant), and the calendar-aware `Period` (independent year…nanosecond components, applied with `addToDate`/`addToDateTime`), plus the `DayOfWeek`/`Month` enums (constructors reached qualified). Each type renders and reads ISO-8601 (`toString`/`parse`), and **`DateTimeFormat`** adds a custom pattern mini-language (`yyyy`/`MM`/`MMMM`/`dd`/`HH`/`hh`/`mm`/`ss`/`fff`/`tt`/`EEEE`, quoted literals). It is pure but for `Instant.now`/`OffsetDateTime.now`, which take the `Clock` capability — extended with `localOffset : Unit -> Int / { Clock }` (the system UTC offset in seconds, backed by the `fai_clock_local_offset` runtime primitive) so local wall-clock time is available. Full IANA time zones / `ZonedDateTime` (with daylight-saving rules) are deferred; the library is offset-based. The concurrency surface is rounded out with a **scheduler timer** and **task cancellation**: `Clock` gains `sleep` (parks a task on the reactor timer, or sleeps the thread when run inline), `Concurrency` gains `cancel` (cooperative, sticky cancellation that propagates down the task tree — a cancelled task's next blocking call returns a cancellation `Err` so it unwinds), and `Async` gains `timeout`/`race` built on them. A **`Tls`** capability (in the default `Runtime`) wraps a sans-I/O **rustls** engine (the `ring` provider): `client`/`clientWithRoots`/`server` start a session and `feedIncoming`/`takeOutgoing`/`readPlaintext`/`writePlaintext`/`state` step it over in-memory buffers, so Fai drives the handshake and shuttles ciphertext over the existing `Net` transport (the opaque `TlsSession` handle lives in the `Tls` module, re-exported by `Prelude`). On these, **`std/networking/Http.fai`** is a pure-Fai HTTP/1.1 client and server (over `Net`, with HTTPS over `Tls`): a `Request`/`Response` carry a parsed **`Url`** (opaque, `std/networking/Url.fai`: scheme/userinfo/host/port/path/query/fragment, parse/resolve/`toString`, percent-encoding), case-insensitive **`Headers`** (opaque, `std/networking/Headers.fai`, order- and duplicate-preserving), and a streaming `Stream Bytes` body; framing is written against an abstract `Transport` (recv/send/close), with a **`plainTransport`** over a TCP `Connection` and a **`tlsTransport`** that drives the TLS handshake and shuttles ciphertext over the same `Connection`. The client (`get`/`getWith`/`post`/`postForm`/`request`/`requestWith`/`requestOnce`, connection-per-request) picks plain-vs-TLS by the URL scheme at runtime, so its surface is uniformly `/ { Net, Tls }` (`plainTransport` over-declares the `Tls` effect it never performs so the two transports unify in the scheme branch); `getWith`/`requestWith` take extra trusted roots (a private CA or a self-signed server). It **follows redirects** automatically (up to a hop limit): a 301/302/303 becomes a `GET`, a 307/308 is followed only for a bodyless method (the consumed body cannot be replayed), a relative `Location` is resolved against the request URL, and `Authorization` is dropped on a cross-origin hop (along with the hop-specific `Host`/`Content-Length`/`Transfer-Encoding`); each redirect response is dropped (closing its connection) before re-requesting, and `requestOnce` is the single-shot, no-follow escape hatch. **Authorization and form helpers** round out the request side — `basicAuth`/`bearer` build an `Authorization` header value (over a `base64Encode`), `formBody`/`postForm` build an `application/x-www-form-urlencoded` body, and `field`/`filePart`/`multipartBody`/`postMultipart` build a `multipart/form-data` body (each `Part` carrying an optional filename and content type, framed with a `randomBoundary`). The server (`serve`/`serveListener` for HTTP, `serveTls`/`serveListenerTls` presenting a PEM cert+key for HTTPS) runs a task per connection with graceful shutdown via cancellation. A **received** body is a **lazy `Stream Bytes`** decoded on demand per its framing — **chunked** transfer-encoding, `Content-Length`, or read-to-EOF — so a client streams a large response without buffering it whole (the body owns the connection, which closes when the body is dropped); a server request body is read in full so the transport is free for the response. A **sent** body is framed with `Content-Length` (the stream is drained first) by default, or streamed **chunked** without buffering when its headers select `Transfer-Encoding: chunked` (`chunkedResponse`, or the header on a request) — driven a piece at a time by `Stream.uncons`, which unions the body's own effect with the transport's `{ Net, Tls }` (a `fold`/`forEach` consumer cannot, as it ties the element action and the stream to one effect). A **connection-pooling client** layers on the same machinery: `withClient` opens a structured scope holding a pool actor (a task that owns the idle keep-alive connections, reached over one command channel) and hands the callback an opaque `Client`; `getOn`/`requestOn`/`postOn` reuse an idle connection to the request's origin (scheme/host/port) when one is available and open a fresh one otherwise (a pooled request is sent keep-alive rather than `Connection: close`), and a pooled response body returns its connection to the pool when fully read — closing it instead on an early drop or a read error. A reused connection that fails before any response byte is retried once on a fresh connection, and every connection is closed when the scope exits. HTTP/2 and a cross-`withClient` shared pool are noted as follow-up work. |
| Compilation model | **Demand-driven Fai query engine**; per-workspace **daemon** retains the compiler database; **content-addressed on-disk cache**; **JIT** for `run`/`test`, **AOT** for `build`; incremental at definition/SCC granularity |
| Compiler distribution | Bootstrap from the complete, verified Fai 0.3.0-alpha release for the host, pinned by `bootstrap/producer.json`. Install the second generation and require a matching third generation for releases. Preserve `bin/`, `libexec/`, `candidate.json` and `sdk/` together. Native Cargo builds use only the default members and exclude `rust-reference`. |
| Prereleases | An absent `fai-version` permits a selected prerelease. Authored constraints, including `*`, follow SemVer prerelease rules. The repository packages explicitly admit `0.3.0-alpha`; published tags keep their original constraints. |
| Tooling | `fai build/run/check/fmt/test/lsp` + read-only `fai query …`; CLI and editor code intelligence share a Fai workspace view tied to the database revision and source registry. Rename checks a speculative snapshot. Per-workspace daemon (MessagePack JSON-RPC); global `--message-format=json`; stable error codes `FAInnnn`. Full reference: **`docs/CLI.md`** |
| Command reports | Fai renders workspace and test reports from resolved snapshot coordinates. The native host owns streams and atomic artifact publication. Lost replies after submission of `run`, `test`, `build` or writing `fmt` produce `FAI0008` without automatic replay. |
| Dependency resolution | One selected source per logical package in each root/platform graph. Root normal and development constraints resolve together; consumed dependencies contribute only normal edges. Conservative solving first retains pins; targeted updates prioritize requested keys, and full updates prefer root dependencies before transitive keys. Providers supply immutable metadata and explicit branch bindings; retrieval failures never become silent version fallback. |
| Package storage | Versioned lock records validate graph-local references, aliases, reachability and normal cycles. `fai-package-store` uses installed Git for exact raw source snapshots, canonical tree checksums and immutable observed release mappings. Metadata publication is journaled and compare-and-replace; recovery retains conflicting user edits. Dependency edits retain the preview's configuration root, lock context and input observations. Vendoring also checks the absence of optional metadata before publication. |
| Vendoring | `fai vendor` records exact locked Git sources and checksums under the configured root. Required entries are verified and never silently replaced from the network; `--no-vendor` explicitly bypasses them. Refresh preserves unrelated files and rejects outside-project mutable paths in self-contained snapshots. |
| Publishing | Explicit version intent prepares a candidate Git tree from clean committed code. Normal-consumer and development validation are independent, batches advertise planned tags in an isolated provider, and authored ranges stay intact. API differences are advisory. A journal retains the validated commit/tree/edits/tags for atomic push and exact resume; release tags are never force-moved. |
| Project entry and compiler | Standalone file selections load only that file and std; owning manifests define project scope, and explicit directory roots retain migration compatibility. Package builds warm libraries and emit selected executables under target/profile/package-specific paths. Exact root compiler pins dispatch only to verified, explicitly registered installed executables; there are no automatic compiler downloads. |
| Editor package restoration | `compiler/src/tooling/EditorSession.fai` coalesces manifest and lock changes during background preparation. Editor requests remain available, source overlays remain authoritative, and superseded generations cannot publish over newer metadata. Unsaved manifests receive syntax feedback without writing locks. `$/fai/projectStatus` exposes restoration state. |
| Package model | **`docs/PACKAGES.md`** specifies Git repository + subdirectory identities, path-scoped release tags, explicit module imports, and per-root/platform locked graphs. **`compiler/src/tooling/PackageSearch.fai`** and **`PackageLocked.fai`** select and check dependency graphs. **`fai-package`** holds metadata, source and lock models; **`fai-driver`** supplies native project snapshots across clients and dependency commands. Library/executable/test sources have explicit ownership, native symbols include package/scope identity, and shared/personal configurations retain independent warm contexts. Valid pins are retained; Git restoration and metadata edits obey locked/offline policy and compare-and-replace publication. |
| Database access | The reserved standard module **`SqliteHost`** exposes an explicit SQLite capability over the bundled native engine. Optional **`sql`** and **`sqlite`** source packages provide common values, typed row decoding, scoped cursors and pinned transaction sessions. Database operations carry their capability effect; the default Runtime is extended explicitly by applications that need it. |

## 4. Language at a glance

Package graph fingerprints include only replacements relevant to that graph.
Unused overrides do not require their checkout or invalidate unrelated frozen
roots. Conservative resolve/fetch retains a valid graph and restores its exact
sources; branch pins belong to their actual repository/subdirectory. Prepared
snapshots verify the lock they read and the absence of optional metadata before
publication, including a newly created personal override file.

Ordered `Dict`/`Set` bulk operations join arbitrarily shrunken subtrees with the
general weight-balanced join. Ordering, cached sizes, and balance hold at every
node; the internal tree shape can change while logical contents remain identical.

Structural `Array.sort` detects ascending, descending, and equal runs in linear
work, returning or reversing the same unique buffer. General input retains the
three-way introsort and heap fallback, with insertion sort for small partitions.
Shared inputs keep their original contents; `sortBy` retains its effectful
comparator order.

Large `List.sortBy` calls use two private contiguous merge buffers; lists of at
most 32 elements keep the linked merge path. The second buffer is initialized by
one bulk copy through the standard-library-private array ownership gate.
Both paths merge adjacent runs in the same order and choose the left element on
equality, preserving stability and the exact
comparator call schedule. Input/result values remain immutable linked lists.
Buffered merging retains the unchosen run head, loading a new element only from
the advancing run. Comparisons, shared values and resource lifetimes are preserved.

`HashDict.updateOr fallback f key dict` applies its pure updater once to the
existing value or fallback and stores the result. It hashes once and follows one
probe chain without an `Option`; replacement never resizes. An absent key may
grow the table and is then placed using the saved hash. It preserves shared
tables and values, and recycles a unique table wrapper at the final update.

Growing a `HashDict` or `HashSet` reuses its existing entry cells in the new
bucket array. Rehashing allocates no replacement entry for an unchanged key/value;
shared snapshots keep their contents through ordinary reference counting.
`HashDict` grows its bucket count fourfold at the 75% load threshold, reducing
rehash work at the cost of additional spare capacity. `HashSet` grows twofold.

String concatenation prefers appending into a fitting unique left buffer. When
that cannot fit, a unique inline right buffer with enough capacity can absorb the
prefix in place. Shared operands and borrowing slices retain their contents.
In a `++` chain, appending an `Int.toString` result can also include the next
literal. Decimal digits go directly into the destination, and all computed
operands keep their original evaluation order.
Both decimal appends and standalone conversions format the unsigned magnitude
two digits at a time, including the minimum signed integer.
An integer formatted for an immediate, non-retaining primitive reader can use
a single 96-byte frame slot. Literal text on both sides may total 44 UTF-8 bytes.
The reader and final release must be adjacent apart from literal operands and
cleanup. Returned, shared, sliced or captured text keeps ordinary storage.
A bounded scalar-only literal-append loop can check its incoming String's unique,
nonempty inline form once. Its fast body retains capacity checks and normal
growth; every carried String must derive from that owner through short literals.
If every transition appends a nonempty literal, ordinary startup can recheck the
new state and enter the fast loop after obtaining a unique buffer. Initially empty,
shared or sliced inputs need at most two such appends. Captured or uncertain
loops retain ordinary appends.
`String.join` and `String.joinArray` size their result with checked arithmetic,
then copy into one final buffer without an intermediate growable string.
Equality with a String literal of at most 16 UTF-8 bytes checks byte length
before loading at most two native words. The loads stay inside the string or
its visible substring window. Longer and dynamic comparisons use the runtime.
Known-ASCII Strings carry descriptor evidence without adding per-value fields.
Their lengths and character-to-byte boundaries use the byte count directly;
views inherit the evidence from their retained base. Construction and joins
establish the fact, concatenation propagates it, and Unicode appends clear it.
Other strings retain Unicode-scalar indexing and all indices stay clamped.
String slicing releases owned full-width index/count boxes after decoding them,
including negative and oversized arguments that are clamped to the string.
Native `String.take`, `drop`, `substring` and `Bytes.slice` accept raw indices.
Substring lengths count from the original requested start before clamping;
the end lookup resumes at the established UTF-8 boundary. Long non-ASCII
prefixes count chunks of complete Unicode scalars before the final short walk.
`String.splitOnce separator text` returns the two pieces around the first match,
or None; an empty separator splits at the start. HTTP and URL parsing use this
without building full split lists. `Int.fromString` scans ASCII bytes directly,
retaining optional-minus syntax and wrapping decimal overflow.
Unchanged ASCII lowercasing, trimming and full-width split pieces reuse their
input String. Unicode casing and whitespace rules remain intact. Empty Bytes
share an immortal buffer; appending preserves its empty value. Decimal integer
formatting uses bounded stack scratch before constructing its final String.

```fai
module Hello

// `main` declares the capability it uses; a bare arrow would be pure.
public main : Runtime -> Unit / { Console }
let main runtime =
  runtime.console.writeLine "Hello, Fai!"
```

```fai
module Collections

/// Apply f to every element. The effect variable `'e` forwards whatever effect
/// `f` performs, so `map` is pure on a pure function and effectful on an
/// effectful one.
public map : ('a -> 'b / 'e) -> List 'a -> List 'b / 'e
let map f xs =
  match xs with
  | [] -> []
  | x :: rest -> f x :: map f rest
example: map (fun x -> x + 1) [1, 2, 3] = [2, 3, 4]
forall xs: map (fun x -> x) xs = xs
```

See the `samples/` directory for the full tour (ADTs, structural/row-polymorphic
records, interfaces + instances, capabilities, contracts, nested modules). Each
`.fai` file there is one self-contained module, verified by the test suite.

`Stream.empty`, `singleton` and `fromList` need no suspensions. `cons` shares
a materialized tail, and `toList` returns an existing list in constant time.
`fold` delegates an available suffix to `List.foldl`. `map` and `filter`
retain the list cursor in a suspension. Each pull maps one element or checks
predicates only through the next match, including after a deferred prefix.
Deferred tails and transformations remain lazy. HTTP bodies use the same
representation for empty requests, buffered chunks and single-buffer replies.

`Stream.iterate f seed` yields its seed without running `f`; each later pull
computes one successor. Consuming `n` elements invokes `f` at most `max(0, n - 1)`
times, so dropping the tail never performs look-ahead effects or traps.

Ordinary self-tail calls become loop back-edges even when the function also has
non-tail recursive calls. Those calls retain the normal stack and evaluation
order; constructor-modulo recursion keeps its stricter reordering checks.
Mutually tail-recursive functions share uniform loop slots. Each selected
member binds its parameters to fresh locals, keeping its layout and ownership
assumptions separate from other members and unused padding. Entry wrappers
respect the caller's loans and pass owned values into the loop.
Any remaining evidence-fused row-polymorphic self-call keeps the uniform slot
ABI, including raw Float bits and the callee's argument-borrowing convention.
An owned self-call result immediately combined with an evaluated `Int` by `+`
can use an internal loop accumulator. Wrapping integer addition makes this exact;
argument and effect order stay intact, and Float sums do not use this rewrite.
Small scalar-ABI recursive definitions can peel bounded levels of non-tail
self-calls before ownership insertion. Tiny branching definitions may use up to
three layers within the same shared copy budget. Mixed tail/non-tail functions
retain their loop lowering; the expansion keeps argument and effect order and
does not change data ownership or generic code sharing.
Small private same-file integer functions can specialize a literal leading
control parameter when recursive calls preserve it or decrease it by a constant.
At most eight variants are generated; exact constant folding exposes ordinary
loop lowering. Dynamic arguments retain evaluation order, and generic, exported,
effectful or unsupported functions keep their shared entry.
Spread-result entries can loop an exactly returned self-call by rebinding their
scalar and aggregate-component locals simultaneously. Post-call work and temporary
borrow conversions keep ordinary calls. A locally created callback or partial
application passed to a self-call owns storage that survives the next iteration.
Other temporary callbacks can stay on the stack, including in a terminating
branch, without preventing loop lowering. A carried Float
record therefore needs neither a recursive frame nor an intermediate cell on the
eligible path; broader boxed-result and nested aggregate loops remain deferred.
Native function entries use at least 64-byte alignment in both AOT and JIT code.
An immediately matched conditional can carry a resource-free `Result` through
the branch merge as a tag and owned fields. Only the selected branch runs;
an existing boxed owner or an indirect producer keeps its usual representation.
Returning a selected `Result` directly uses the enclosing function's result
layout, independently of any nested local match.
On x86-64 System V and AArch64, an eligible `(Int, state)` tuple result can use
two return registers: a raw integer and an owned uniform state value. Tuple
parameters and first-class results remain boxed; unused state results are dropped.
Scalar Float, scalar Int, and unknown type-variable second fields retain the
ordinary tuple result, as do platforms without this return convention.
The same targets can transfer two uniform owners for monomorphic pairs of
strings, bytes, collections, Prelude options and nested tuples or closed records
with no native resource lifetimes. A matching pair parameter keeps the return
boxed so it can reuse the input. Unused returned fields are released separately.
Eligible direct `Result` returns carry a raw tag and uniform payload words;
small resource-free tuples and closed records can lose both their aggregate
and Result cells. Records keep canonical label order. Prelude `Option` is
recognized by declaration identity and its payload must also be resource-free.
Unused words are initialized to Unit and released through ordinary ownership.
Each typed interpretation of a uniform payload has separate layout evidence.
Calls that return several values in registers keep temporary argument owners
through the call, including values forced by reading top-level initializers.
Concrete nonparameterized unions can travel as owned uniform words in direct
`Result` returns. A bounded type walk checks every constructor, including
alternatives outside a recursive cycle. Opaque application unions and audited
standard values (URLs, calendar values and text pairs) can transfer intact
after the same checks. Functions, handles and unknown payloads keep their
original ownership and release positions.
First-class boundaries reconstruct the normal values. Resource-bearing results
stay boxed so later tag-only observations retain the original resource lifetime.
Reconstruction passes the `Result` header and its owned payload directly to
the compact constructor. A split tuple or record uses the same convention
when its fields fit; larger payloads keep the ordinary field array.
The signature-derived layout preserves the cross-module body-edit firewall.
Opted-in native primitives can likewise return a raw Result tag and write one
owned uniform payload to a caller-provided slot. Their payload contract must be
resource-free. Checked UTF-8 slicing and construction of indexed text pairs
use this boundary without a Result cell;
ordinary value boundaries reconstruct the usual representation.
Native executable linking removes unused code/data sections with the platform
linker's dead-section elimination; referenced foreign symbols and native
initialization sections remain live.
For a small projection-only native `main`, the launcher can bind just the used
default-runtime fields, each once and in field order. Every default field must be
a proven finite data/closure construction; the actual capability values are kept.
Projection starts from the final transformed main, retaining its synthesized loops.
Custom builders, whole-runtime uses and uncertain entry shapes use the ordinary
typed launcher.

Standalone `Array.range`/`init` and single Array maps, folds, filters,
and searches lower to typed sequential loops. Their operands are evaluated once
in source order and callbacks retain their order, effects, and short-circuiting.
This single-operation lowering keeps sources and shared results materialized;
cross-stage deforestation still requires pure, total callbacks. Literal callbacks
with nested lifted closures retain their first-class call path.
A counted loop that repeatedly maps one independent numeric state can instead
iterate each element in registers, with Float states up to four components
processed in pairs. The callback must be small, capture-free, total and scalar;
the counter must advance without wrapping toward an invariant bound. Effects,
traps, resource-bearing values and cross-element dependencies keep their original
order. Shared inputs are copied once; empty and zero-iteration inputs stay valid.
The standard `Array.repeat` entry uses a checked bulk-fill primitive, so library
and first-class calls avoid per-element generator and push bookkeeping.
Nonpositive counts stay empty, values are evaluated once and shared immutably,
and Float arrays retain raw slots. Repeat producers remain eligible for fusion.
A bounded, scalar-only loop updating one numeric array can test its ownership
once and use an in-place loop version. Shared inputs keep the ordinary
copy-on-share path; retained aliases, other arrays, callbacks and growth prevent
this specialization. Bounds checks and full-width element behavior are preserved.
After a checked array access succeeds, its index bounds can justify later
accesses to the same array. The first check remains in place; another array or
wrapping index arithmetic needs its own proof. A write proven both unique and
in bounds emits the direct store without an unreachable fallback branch.
Bounds inference includes the generated loops in its file-local caller graph,
including their first-class function references. A callback moved into a loop
therefore cannot disappear from a private helper's bounds-check proof.
Generated loops retain these entry and result facts in AOT objects and in run
and contract worker bundles, matching direct JIT compilation. Their existing
ownership signatures and release points remain the same.
Helpers referenced by contracts keep conservative entry assumptions: generated
contract inputs are independent of the module's ordinary call sites.

A fold over `List.concat` can walk the existing chunks without copying a flat
list spine. A single-use concatenation binding gets the same treatment.
Materialized `List.concat` walks chunks directly in one constant-stack loop,
reusing unique prefix cells and transferring the final chunk intact. Shared
prefixes are copied. `concatMap` still evaluates every producer before flattening.
Small directly consumed literal Lists can also be folded without their spine,
including results of bounded non-recursive same-file producers. Callback and
initial-accumulator evaluation precede every strict element initializer; fold
calls then retain their original left/right order, even with effects or traps.
Resource-bearing elements, shared sources and dynamic tails stay materialized;
resource-bearing producer arguments retain their original call lifetime.
`concatMap` still materializes all producer results before the fold starts, so
producer effects/traps precede every consumer callback. Shared flat lists remain
ordinary materialized values.
The standard `append (reverse (take n xs)) (drop n xs)` prefix-reversal idiom
lowers to one ownership-aware pass when the repeated operands are the same
already-evaluated values. It reuses unique cons cells, copies shared prefixes and
retains the untouched suffix, with constant auxiliary storage.

A direct same-element-type `Array.map` over a materialized source owns one
buffer, copying it once if shared. Each slot moves into its callback and is
restored before advancing, so uniquely owned records can update in place too.
Callback order, captured source aliases, generic/Float slots, and value semantics
are preserved; this ownership protocol adds no mutable source-level operation.
An owned map over fixed-shape Float records can use one guarded unique/raw-layout
path for a bounded callback body. Sharing or calls invalidate uniqueness evidence;
boxed fields and shared records retain the generic path and value semantics.
Synthesized sequence loops inline exactly saturated, small, non-recursive
same-file callbacks under the ordinary helper-inlining budget, so a named helper
can retain the same element reuse as a literal lambda.
Saturated intrinsic-wrapper calls exposed by fusion are folded before ownership
insertion, both in generated loops and unrolled continuations. The same wrapper
recognizer preserves operand order and keeps partial/first-class calls uniform.
Bounded data-cell resets and same-size reconstructions have inline native fast
paths. They preserve scalar-slot descriptors and release descendants iteratively;
shared cells, incompatible tokens, and concurrent execution use runtime fallbacks.
Small fresh data constructions also pop pooled cells and write their headers and
fields inline. Tail loops cache the pool base once; branch-only recursive
allocations fetch it at the construction, keeping leaf calls free of that work.
Concurrent code passes the initial header and owned slots of compact uniform
cells with one through four fields directly to the runtime after evaluating
every field, provided all arguments fit the native integer registers. Windows
x64 fits three fresh fields or two with a reuse token; x86-64 System V and
AArch64 fit all four in either case.
Fresh and reuse entries share the same size check and allocation accounting
as ordinary constructors. Scalar slots and extended headers keep the array ABI.
Reconstruction with a null reuse token also takes the inline pool path; its pool
lookup stays on that fallback when the function otherwise needs no fresh cells.
Reuse selection includes typed parameters and follows local aliases. A projected
cell whose parent remains live is skipped, letting the actual consumed cell feed
the reconstruction; merging unique lists therefore recycles their consumed nodes.
Known local field counts also guide reuse selection. A bounded search can skip
an incompatible construction for a nearby matching one, without extending the
token across a new call. The runtime still checks the complete storage layout.
Native list tag tests use the immediate bit directly, and list projections use
the known uniform head/tail layout, including boxed Float heads.
Allocation-free scalar-result scans over primitive-element lists, and searches
returning scalars or niche scalar options over proven resource-free data, may
retain one root owner and borrow descendant cursors. Full scans and early exits
release that owner once. The wire form retains primitive list-element classes and
the conservative resource-free type fact; opaque/native handles, unknown generic
payloads, calls, construction and escaping cursors keep ordinary ownership.
A bounded scalar-only tail scan over a primitive-element list can borrow its
root directly from the caller. Its tail projections remain borrowed throughout
the loop; scalar field conversions retain their normal owned boundaries.
Representation-preserving data aliases are coalesced before ownership insertion,
after borrow signatures are fixed. The surviving local retains its type metadata;
generic/scalar or niche conversion bindings remain explicit.
Same-representation generic and buffer aliases are coalesced as well. Different
generic variable names still denote uniform slots; scalar or niche conversions
and conflicting concrete type observations retain their explicit boundaries.
Repeated Int values crossing uniform slots in a small straight-line region can
share one boxed peer while arithmetic retains the raw scalar. Pure duplicate Int
expressions are coalesced first; ownership insertion balances the shared peer.
Branch-only uses, closures and row-offset references keep their ordinary paths.
An Int operand proven to fit the tagged range crosses a uniform slot without an
overflow branch. The proof includes array length limits; unbounded values retain
their full-width boxing path, and shadow execution checks the range evidence.
An Int field with only uniform consumers in a straight-line continuation can keep
its original tagged or boxed word instead of unboxing and reboxing. It acquires a
reference before the original parent releases; arithmetic consumers stay raw.
Distinct consecutive uniform-field extractions immediately followed by their
owner's release can move fields out of a unique cell. Cleared slots prevent the
owner from releasing the transferred references. In concurrent code, complete
in-order extraction of a compact cell with up to eight uniform fields can
consume the parent in one runtime call. A sole local owner transfers the fields
and frees or resets the cell without scanning them. Shared and multiply owned
cells acquire the children before releasing the parent. Integer slots convert
to raw locals after transfer, consuming full-width boxes exactly once. A group
of only raw Int reads and immediates leaves all boxes with the parent. Borrowed
fields, raw Float slots and uncertain projections retain ordinary ownership.
Mutually exclusive branches may each transfer the same fields when every read
belongs to such a death-point group. A read outside a group keeps that field's
ordinary projection, so earlier inspections and surviving owners remain intact.
After ownership insertion, a field projection immediately followed by discarding
its result is removed while its parent stays live. Parent releases and intervening
operations retain their original order.

Local function shorthand (`let log message = body`) has the same latent effects
as `let log = fun message -> body`: constructing it is pure, and calling its
saturating arrow performs the body's effects. A parameterless local value binding
is evaluated immediately.
Lowering takes the local function's complete arrow type from its binder. A
second closure can capture it as a function even if its result is a raw scalar.

Private top-level values retain a separate **forcing effect**: reading one runs
its initializer each time, and incurs that effect even when the value is a
function or record. These effects propagate through recursive definition groups
and into callers' arrows. Exported (`public`/`internal`) value initializers must
be pure; expose effectful initialization through a `Unit -> … / { … }` function.
A private custom `runtime` builder may have forcing effects, and the launcher
starts the scheduler when those effects require it.
Reading a zero-argument initializer is an evaluation step in left-to-right
operand order, including when the initializer supplies the callee. Binding
its result to a local evaluates it once, even for a function-valued result.
Known zero-argument initializers use a direct call with an empty slot vector.
Each read retains its original timing. Float results travel as raw bits; a
returned function still uses the ordinary first-class calling convention.

Small, monomorphic, same-file literal values are expanded before reference
counting, including inside the standard library. Scalar constants therefore
avoid repeated uniform calls and boxing, and literal aggregates reach scalar
replacement. The bounded rule also relocates capture-free dictionary methods;
effectful, recursive, potentially trapping, generic, and cross-file initializers
retain their forcing boundary. A separate eligibility query preserves early
cutoff for values that cannot be expanded.
Scheduled code can place compact uniform data with only constant immediate or
immortal fields in static storage, including full-width integer literal boxes.
Whole-cell field transfers skip count changes on such graphs and return no
reusable storage, so rebuilding a list leaves its permanent input untouched.
An escaping partial application of a known function can use the same permanent
storage in scheduled code when its one to eight saved arguments are immediate
or immortal. Its target remains a uniform closure. Dynamic arguments keep their
ordinary lifetime and reference counts.
Field evaluation stays strict. Reuse tokens, writable recursive links and dynamic
fields retain ordinary construction. Serial code retains its existing inline
count assumptions.

Known interface constructions and bounded same-file choices can be reduced to
their resolved field values and branch-selected method bodies before reference
counting. Receiver and argument evaluation order, captured environments, and
resource lifetimes are preserved. Unknown, polymorphic, or escaping dictionaries
retain their representation; cross-file factory bodies remain behind the normal
signature firewall.
Resource-free local constructor values used only through matching projections
and tag tests can lose their temporary cells. Bounded constructor-producing
branches may receive small duplicated continuations with fresh local binders.
An immediately deconstructed optional tuple may expose one layer of a small,
monomorphic, same-file recursive helper. Its inputs must be resource-free and
its body effect-free; fixed copy budgets bound growth, residual recursion keeps
the ordinary call boundary, and other result shapes keep their existing path.
Field initializers remain strict and ordered, including unused effects and traps;
escaping values, unknown representations and resource-bearing fields stay boxed.
A later ownership pass can remove a private, fixed-shape container while keeping
explicit owners for every field. It preserves each projection's acquisition and
the original reverse-order field release, including native resources. Same-shape
constructor branches merge their components directly with one shared continuation.
Escaping containers, differing tags, niche-field conversions and wider shapes
retain their ordinary representation; function return ABI eligibility is unchanged.
Resource-free projected values can also finish within their
owner's consecutive cleanup chain, while native-resource finalization stays ordered.

A runtime function value that is an immortal closure and is exactly saturated
can use a guarded indirect call to its uniform entry, avoiding `apply_n` dispatch.
Arguments and results still use the same boxed ABI. Capturing, partial and
over-applied cases retain the runtime path.
A bounded loop whose callback parameter never changes can test that entry once
and reuse it, including in concurrent programs with an atomic header check.
The proven immortal branch also skips duplicate-count work; changing callbacks,
inconsistent application arities and other concurrent calls keep ordinary dispatch.
Noncapturing uniform callbacks that perform one Int addition or subtraction can
keep their once-used inputs tagged. One combined immediate check and a checked
tagged operation replace separate unbox/rebox steps; full-width values retain
the ordinary wrapping runtime path.
A capture-free two-argument `fun a b -> a - b` over Int uses a canonical immortal
closure. An invariant callback loop can recognize it once and inline subtraction
without argument spills or an indirect call, retaining full-width wrapping and
the ordinary uniform closure ABI elsewhere.
Scheduled dynamic calls with one argument pass its owned word to the runtime
in a register. The closure still sees the ordinary argument array. Partial
applications retain the argument and captured environments stay live through
return, including when the callback suspends.
A single-use `<= 0` test of that canonical subtraction can compare immediate
operands directly, avoiding a temporary comparator result and redundant count
checks. Full-width integers preserve wrapping subtraction; other callbacks keep
their ordinary call, effects and owned-result conversion.
Float comparisons against literal constants use equivalent signed or reversed
unsigned bit comparisons, preserving total order for NaNs and signed zeros.
Multiplication by the literal `2.0` uses one exact doubling addition; its operand
is evaluated once, with the same overflow, subnormal and NaN behavior.
An eligible pure scalar loop can skip identical remaining transitions after its
entire changing state reaches a bitwise fixed point. The proof requires an
invariant parameter or literal bound, a non-wrapping ascending or descending
unit-step counter, and counter-independent state
and internal control. The original terminal branch still runs at the exact final
counter; effects, calls, and counter-dependent traps prevent the shortcut.
Equality-only differences against a uniformly stepping Int loop counter can use
auxiliary affine counters. An unchanged operand is combined with the counter at
entry, then advanced by the same wrapping step. Comparisons retain their order
and full-width modular arithmetic; varying steps or invariants keep ordinary code.
Testing a raw Int remainder by a positive power of two for zero can inspect the
original dividend's low bits directly. Negative dividends obey the same test;
other remainder observations retain signed truncation and zero divisors still trap.
Small total raw-Int value alternatives can compile to a native conditional move.
The condition is evaluated once; calls, effects, possible traps, data projections,
unknown representations and larger alternatives retain ordinary branches.
Immediately tested, single-use Boolean bindings can pass control directly through
their decision tree. Shared values keep the normal tagged Bool representation;
effects, traps and ownership releases retain their original conditional order.
Known Boolean predicates also survive branch joins for reuse by local tests.
Their uniform tag is rebuilt once at the join; opaque call results retain the
ordinary value merge, and stored or first-class values keep their usual encoding.
The same bounded selection applies to two self-loop back-edges whose differing
arguments are raw Ints. Other carried owners must be the same evaluated local;
all state is rebound together, and conditional releases retain their branches.
For a raw Int proven nonnegative by current bounds, division or remainder by a
positive power of two uses a direct shift or mask. Negative or unknown dividends
retain signed truncation; possibly wrapping expressions need their own proof.
Raw integer multiples by 3, 5 and 9 expose a shift-and-add shape for native scaled
addition. Operands evaluate once and full-width wrapping is preserved; Float and
uniform arithmetic keep their existing operations.

Opaque aliases retain their nominal type in cross-file value, constructor, and
interface-method signatures, including through transparent re-exports. Names
resolve in their declaring scope while opacity follows the observing file.
Native lowering separately expands the hidden representation, so scalar,
aggregate, generic, and first-class calls agree on layout without exposing it to
source-level type checking.

Interface instances accept qualified names (`{ Library.Inner.Service with … }`).
Bare instance names resolve from the innermost module outward, matching type
annotations and preserving public/internal/private visibility across files.
An instance entry written `method = expression` evaluates the expression at
construction. The stored value's complete type must satisfy the method's
effect bounds, including aliases, partial applications and nested callbacks.
Pooled HTTP readers accept the `Concurrency` effect of a scoped read gate.

`Offset` constructors validate before arithmetic: seconds stay within ±64800,
hours within ±18, and `ofHoursMinutes` requires minutes within ±59 and matching
signs for nonzero components. ISO parsing requires two unsigned ASCII digits per
field, with minutes/seconds in 00..59 and the same overall ±18-hour bound.

`Clock.sleep` returns `Unit` early on task cancellation, including subsequent
teardown sleeps. Other wakes do not shorten its deadline; nonpositive delays
return immediately and oversized delays use representable clock intervals.

Task-context and yielder reads load their values through out-of-line accessors.
Optimized runtime retry loops must not retain a worker's thread-local cell address
across a suspension: a resumed task may be on another worker. Cancellation and
waiter registration therefore observe the resuming worker's task context.

Cancellation tracks children through weak references. Registration prunes in
batches proportional to the number of surviving children; cancellation takes a
fresh snapshot of all live children in registration order.

`Async.pipe` cancels its producer and closes its channel when the consumer
returns, then joins the producer. Consumers may stop early without leaving a
finite producer parked on a full channel; cancellation remains cooperative.

A task parks on one channel at a time. Notification claims its wait while
holding that channel's lock, including during close. A cancellation or
spurious wake retracts the registration before the next wait. Scheduling
the detached tasks takes place after unlocking.

Time-unit arithmetic splits whole days from bounded nanosecond remainders before
multiplying or adding. `Duration.multiply` supports every `Int` factor with an
exact fractional-day result. A genuinely out-of-range final day count wraps with
`Int` arithmetic; `LocalTime` wraps modulo one day.

`LocalDate` decomposes epoch days into Gregorian eras before adding the epoch
offset, and reduces days modulo seven before weekday adjustment. Calendar fields,
weekdays, and ISO round trips therefore support every signed `Int` epoch day.

Native resource handles (tasks, channels, nurseries, sockets, file handles, and
TLS sessions) compare and hash by their underlying resource identity. Aliases
of one resource are equal; distinct live resources remain distinct, including
inside aggregates and hash containers.

Small runtime allocations are backed by demand-filled slabs beneath the existing
thread-local size-class lists. Only issued batches touch pages: each fresh slab
starts with eight cells, then uses batches of up to 64 as demand continues.
Cached allocation lookups inline into runtime callers; slab refill stays out of
line so a cache hit avoids the refill path's call frame and register saves.
Slab ownership outlives allocating threads when cells cross task boundaries; the
last cell or unfinished cursor releases the mapping. Object layouts and Perceus ownership are
unchanged by this allocator policy.
Objects of at least 16 KiB use independent page mappings, released at final drop.
Common array/string payloads are cache-line aligned. Smaller blocks retain the
slab/system allocator paths, and fixed-state space guards cover repeated large
buffer allocation as well as in-place reuse.
Compact data headers reduce a two-field cell from 48 to 24 bytes. Non-data buffer
and handle layouts remain descriptor-based, and compact/extended data values
interoperate through the same structural and ownership operations.
Small native results with known tags and uniform fields use the same compact
constructor as generated code. Their payloads transfer exactly once.
Reference-count operations select local, shared and immortal behavior directly
from the two header flags. A local decrement tests the updated count for zero
without disturbing the compact metadata. Shared decrements retain release
ordering and acquire on the final reference.
Iterative destruction processes compact fields in reverse order. Surviving
children need no worklist entries. When a child dies, only earlier unprocessed
siblings need to be queued; the dead child is visited directly. Compact chains
remain iterative and shared children keep their contents.
Inline strings, Bytes, boxed numbers, arrays and closures without boxed
children bypass the destruction worklist. String views still release their
base; cached TCP buffers and native handles keep their own cleanup paths.
Compact resets retain the parent and drop uniform children in reverse order.
Dead arrays skip trailing immediates and release their elements in bounded
suffix batches, keeping the remaining prefix as an internal continuation.
The destruction worklist therefore
depends on nesting depth rather than array width; shared arrays retain their
contents until the last owner releases them, and raw Float arrays remain leaves.
Structural equality, ordering and hashing likewise share one shape snapshot per
data operand when walking its fields, including mixed raw/boxed Float layouts.
Compact tag-zero pairs of immediate fields have guarded runtime equality and
hash fast paths. Boxed fields, raw Float slots and other shapes retain the general
traversal; hash values stay bit-identical across both paths and header forms.
Aggregate hashes fold fields in order with one final avalanche per aggregate;
numeric leaves contribute their logical words within that fold. Standalone scalar
hashing is unchanged. Hash-container iteration stays deterministic but its
unspecified order can differ between compiler versions.
Generic local drops test the uniform immediate tag before calling the runtime,
so discarding an immediate value in shared generic code needs no call.
Concurrent local and slot reference-count operations skip tagged immediates and
check for immortality with an atomic header load when the type permits it.
Shared counts still change only in the runtime. Niche Option payload projections
retain a separate identity from their wrapper-free source.
Proven permanent String literals and capture-free closures skip native dup/drop
operations entirely. Dynamic values, unknown merges and loop parameters retain
their normal ownership paths.
Read-only Array length and element access can use native loads under concurrency.
Boxed results acquire references through the concurrency-aware runtime. Scheduled
writes atomically check for one local owner before updating a live slot or
appending within capacity. Growth and shared buffers use the runtime without
cached worker-local pointers.
Structural comparisons and hashes also borrow polymorphic operands. Borrow
inference follows these readers and permits unchanged inspect-only self-tail
parameters to remain borrowed; changing or newly constructed arguments stay
owned so loop lowering retains constant stack. Read-and-rebuilt arrays stay owned.
Uniform descendants of a borrowed parameter may remain borrowed until an actual
consuming use acquires its own reference. Known borrowing call arguments retain
those loans only while their owner survives the complete call. Wrapper-free
Option construction does not count as reusable-cell reconstruction.
Concrete Float array reads, including owned-map slot transfers, load directly
into floating-point registers. Generic reads still inspect the buffer's layout
and re-box at their uniform boundary; every Float bit pattern is preserved.
Lengths of already-borrowed array parameters carry read-only memory evidence,
allowing invariant loads to move out of loops without retaining an extra owner.
Growing or otherwise consumed arrays keep ordinary memory dependencies.
A bounded multi-array copy/merge loop can reuse entry layout predicates when
every back-edge preserves those parameters through aliases, set/put or unique-copy
operations. Single-buffer scans keep their shorter predicate lifetimes. Growth,
replacement and nested loops keep ordinary layout reads; all reference-count
operations and owner release positions remain in place.
Known `Array Bool`, `Array Char`, `Array Unit` and raw `Array Float` values
release their final buffer without scanning element slots. Their element class
survives the worker wire form. Int arrays, unknown elements and nested arrays
retain child release; shared buffers still wait for their final owner.
Counted Array producers and fresh Array map/filter outputs can append directly
within their proven reservation. The output buffer stays private to the builder;
each completed element extends its initialized prefix. Debug/shadow execution
checks capacity and uniqueness. Concurrent builders use the ordinary guarded
append, including its atomic count check and runtime fallback.
Bulk `Array.repeat` preserves its clamped result-length evidence: length is at
least the requested count, and equals a proven nonnegative count. Negative
counts remain empty and never justify an element access.
Typed Int field and array loads keep their full-width boxed fallback out of the
immediate scan's hot path while supporting the same complete 64-bit value range.
Typed locals carry conservative constructor-tag, field-count and scalar-slot
bounds through the native cache and run bundles. Proven compact data uses direct
tag extraction and constant field offsets; unknown/open shapes decode at runtime.
When a type has a single boxed constructor, that branch's tag is known without
reading a header. A single immediate alternative as well makes the complete tag
a calculation on the value's immediate bit, independent of constructor order.
A match requiring constructor-header decoding observes its root tag once,
preserving the scrutinee's type. Cached shape evidence distinguishes a wholly
boxed constructor domain from one with immediate alternatives, removing
unnecessary immediate tests. The tag
local is scalar and does not retain its owner. Native match branches reuse
established tag equalities. Rejecting one alternative
identifies the other only when type evidence proves exactly one immediate and
one boxed constructor; facts stay local to the branch and current loop iteration.
Constructor equality predicates can test the original SSA value's immediate bit
directly, avoiding a materialized numeric tag. The saved SSA word, rather than a
later loop binding, supplies the bit and needs no owner dereference.
Structural hash results remain raw native integers across inline/runtime merges.
The runtime's nonnegative 62-bit result needs only untagging, with no result-box
check; ordinary uniform boundaries still tag it.
Generic `Option 'a` values can also use the wrapper-free sentinel encoding:
their payload is standardized at the type-variable boundary, so it cannot collide
with the internal None sentinel. Concrete Float and nested-Option inspections
retain their standard layout, and first-class/data-slot boundaries still convert.
An array data slot used only for tag/field inspection can be borrowed while its
source array remains live. The bounded ownership proof keeps escaping slots and
uncertain lifetimes owned. A statically uniform projected field can likewise be
borrowed for structural comparisons and other borrowing reads while its ultimate
owner remains live. Scalar and niche-Option conversions, escaping fields and
uncertain lifetimes retain owned projections, including across array updates.
Thread-pool cleanup batches consecutive cells from one slab into one ownership
release. Generated native `main` destroys live values and checks leaks normally,
then leaves its dead recycling-cache mappings for process teardown by the OS;
reusable JIT entry points and worker-thread exits retain ordinary pool cleanup.

Contract generation recognizes Prelude `Option`/`Result` by declaration identity.
Same-spelled user types use their own constructors and support custom `Arbitrary`
overrides like other user ADTs.
Examples and properties support exhaustive `match` expressions directly, including
inside lambdas. Lowering distinguishes their unreachable fallthroughs from actual
unsupported constructs.
When a pattern can reject its input at multiple points, the compiler can test
the pattern with short-circuit Boolean branches and keep one copy of later
arms. It projects bindings only after success. Singleton list matches therefore
grow linearly with the number of arms, including literal command names.
Or-pattern alternatives bind the same names exactly once (`FAI2025`), with
one type per name (`FAI3001`). The first matching alternative supplies the
values to a single arm body. Coverage checks keep independent alternatives
in their own columns until specialization.
Contracts also require a closed, empty execution-effect row: an honest effectful
helper or an effect-carrying stream cannot hide its effects from `FAI6004`.
Holding an unused effectful function does not invoke its latent effect.

`Tls.writePlaintext` returns `Result Int String`: the accepted byte count, which
can be zero when the output buffer is full. Callers drain `takeOutgoing` and retry
only the unaccepted suffix. `Http` does this with bounded 16 KiB pieces, flushing
between writes so large HTTPS payloads keep bounded TLS buffering.

TCP and UDP port arguments must be in `0..65535`; invalid signed or full-width
Ints return `Err` before network activity. Port zero still requests an ephemeral
port for listen/bind operations.

`Net.connect` retains all resolved addresses and tries them in resolver order,
releasing each failed socket/registration before the next attempt. Cancellation
stops the entire sequence; if all attempts fail, it returns the last error.
Numeric IP literals bypass DNS. One-shot and pooled HTTP use this same path.

`Tls.feedIncoming` returns the consumed ciphertext count; on partial or zero
progress, drain plaintext and retry only the remaining suffix. An empty input
records transport EOF. `Tls.readPlaintext` returns `Result (Option Bytes) String`:
`None` is pending, `Some Bytes.empty` is authenticated `close_notify`, and raw TCP
EOF without that notification is an error after buffered plaintext is drained.

`Url.queryValue name url` and `Web.query name ctx` select the first pair with
the exact decoded key. Bare keys have empty values, and a missing query
differs from a present empty query. Only literal `&` and `=` delimit fields.

`Url.decodeComponent` preserves unescaped Unicode and malformed percent escapes.
Components without percent escapes pass through without replacement buffers.
Decoding leaves `+` literal. If the decoded bytes are not valid UTF-8, it returns the
original component unchanged; valid Unicode percent-encoding round-trips exactly.
`Url.encodeComponent` scans UTF-8 bytes in order, retaining unchanged unreserved
components and emitting uppercase escapes for every other byte. A private
borrowed byte reader covers inline text and substring views. `Int.fromString`
uses that reader for optional-minus ASCII decimal parsing, with wrapping
64-bit accumulation. Public String slicing and length remain scalar-indexed.

`Period.between` chooses whole years, then months, in the requested direction,
applying each with calendar clamping before computing residual days. Applying
the result to the start date reaches the end date; reverse differences need not
be component-wise negations because clamping is not reversible.

`DateTimeFormat.parse` validates field widths, 12-hour ranges, weekday agreement,
and repeated-field consistency. Single-letter numeric fields accept one or two
digits; padded fields and fractional seconds require the specified width.
Unsupported widths and unterminated literals return `None`.

`Url.resolve` accepts empty, query/fragment-only, network-path, and relative
references, normalizing literal dot segments while preserving escaped separators.
URLs without an authority or fragment store the path, query and scheme directly.
Parsing, HTTP origin-form construction and resolution choose the same layout,
preserving equality, hash lookup and component order.
An empty path inherits the base query unless replaced. URL authorities require
nonempty hosts, balanced bracket syntax, and unsigned decimal ports in 0..65535.
`Url.parse` locates query and fragment delimiters in the original string and
builds one complete component record. The first `#` ends any query, and empty
components remain distinct from absent ones. Single-byte `String.splitOnce`
searches scan for the ASCII byte and still report Unicode-scalar coordinates.
HTTP keeps IPv6 brackets in URLs and Host headers, but passes the unbracketed
address to TCP connection and TLS server-name construction, including pooled requests.

## 5. Repository layout

The Fai compiler package and the native Cargo workspace share a repository.
The Rust compiler phase crates remain available for historical comparison.

```
fai/
├── AGENTS.md            # this file
├── compiler/            # self-hosted compiler: src/, tests/, bench/ and native perceus/ tests
├── bootstrap/           # producer manifest, fixtures and comparative evidence
├── samples/             # language by example (canonical, tested .fai tour)
├── std/                 # standard library: real .fai modules (grouped into subfolders), embedded at build time
│   ├── core/            # auto-imported core: Prelude, Option, Result
│   ├── collections/     # List, Array, Dict, Set, HashDict, HashSet
│   ├── primitives/      # Int, Float, Char, String, Bytes
│   ├── networking/      # Net, Http, Tls, Url, Headers
│   ├── concurrency/     # Concurrency, Async
│   ├── io/              # Io, Stream
│   ├── database/        # SqliteHost native database capability
│   ├── testing/         # Test contracts/named suites and Expect assertions
│   └── datetime/        # NodaTime-style date & time modules (Instant, LocalDate, …)
├── editors/
│   └── vscode/          # VS Code extension: thin `fai lsp` client + TextMate grammar (TypeScript/JSON; own npm tooling + CI, outside the Cargo workspace)
├── docs/
│   ├── MEMORY.md        # design memory: standing risks + locked decisions
│   ├── CLI.md           # CLI + daemon-protocol reference
│   └── BENCHMARK.md     # benchmarking: perf guards, suites, Fai-vs-Rust-and-OCaml comparison
├── Cargo.toml           # workspace manifest + shared deps/lints      (M0)
├── Cargo.lock           # committed (reproducible builds)             (M0)
├── rust-toolchain.toml  # pinned toolchain (edition 2024)            (M0)
├── rustfmt.toml         # canonical Rust formatting                   (M0)
├── scripts/check.sh     # local mirror of the CI gates               (M0)
├── .github/workflows/   # CI: build, clippy -D, fmt --check, test     (M0)
├── crates/
│   ├── fai-cli/         # thin client binary `fai`: build/run/check/fmt/test/lsp + query (M0)
│   ├── fai-toolchain/   # shared installed-compiler inventory, pins, and release metadata
│   ├── fai-installer/   # native public `fai` launcher, installation, and upgrades
│   ├── fai-span/        # source ids, byte spans, line index, span resolver (M0)
│   ├── fai-diagnostics/ # diagnostic model + human & JSON renderers  (M0)
│   ├── fai-package/     # pure package identities, requirements, manifests, and source plans
│   ├── fai-db/          # salsa database: inputs, interning, queries, durability (M0)
│   ├── fai-driver/      # command orchestration (cache + link land in M3) (M0)
│   ├── fai-tests/       # end-to-end & golden/snapshot tests + incremental verifier (M0)
│   ├── fai-corpus/      # synthetic workspace generator + real-world bench fixtures
│   ├── fai-syntax/      # lexer, parser (recursive descent + Pratt), item tree + AST (M1)
│   ├── fai-fmt/         # canonical formatter (AST → pretty)         (M1)
│   ├── fai-resolve/     # module graph, name resolution, visibility  (M1/M2)
│   ├── fai-types/       # HM inference, rows, dictionaries, exhaustiveness; embeds std/ (build.rs) (M2/M4)
│   ├── fai-ide/         # historical Rust code-intelligence implementation
│   ├── fai-core/        # typed, desugared Core IR                   (M3)
│   ├── fai-rc/          # Perceus dup/drop + reuse analysis on Core  (M3/M6)
│   ├── fai-codegen/     # Core IR → Cranelift IR → objects (AOT) + JIT (M3)
│   ├── fai-runtime/     # Rust lib: RC (biased), allocator, builtins, capability hosts, M:N scheduler (M3). Cargo-built archive (has native deps)
│   ├── fai-contracts/   # example/forall checking + generators       (M7)
│   ├── fai-server/      # per-workspace daemon (MessagePack JSON-RPC) (M3+)
│   └── fai-lsp/         # native editor transport, workspace and URI services
```

The native client in `fai-cli` selects the verified installation. `fai-driver`
owns the bridge to Fai, `fai-db` retains source inputs, and `fai-clif-adapter`
translates low-level instructions to machine code. CLI and language-server
reads share `ProjectInspection` and the per-document `Navigation` query in
Fai. `fai-ide` is available only for historical comparisons.

`Http.withClientWith` fixes additional trusted PEM roots for one pool's lifetime.
`Http.withResponseOn` consumes a single response in a callback: completion permits
reuse only after the callback returns, while early return or cancellation closes
the connection. A closed read gate prevents retained body closures from accessing
a connection reused by another request. It neither follows redirects nor retries.

The optional `packages/web` library preserves middleware headers when a terminal
`Web` responder supplies the status/body. `Web.setHeader` replaces same-name fields
case-insensitively; `Web.addHeader` preserves duplicates such as `Set-Cookie`.

The optional `packages/json` library is written in Fai. `Json.parse`/`parseBytes`
read strict UTF-8 JSON into an ordered, duplicate-preserving value tree;
`toString`/`toPrettyString` render it with exact number spellings. Parse errors
carry byte offsets and Unicode-scalar line/column locations. Explicit traversal
frames keep native stack use bounded; the default container-depth limit is 256.
Opaque `JsonNumber.Number` values validate arbitrary decimal text, convert exactly
to in-range `Int`s, and round to finite binary64 with ties to even. Non-finite
Float encoding and numeric overflow return errors. Applications declare source
package dependencies in `fai.toml`; package modules are not embedded in std.
Source packages own named Fai tests and inline contracts: run `fai test -C packages --package json` or
`fai test -C packages --package web` directly, retaining the warm daemon. Each
package's `fai.toml` also supplies dependency-aware CI selection; optional `ci.json`
files declare native integration programs and pinned fixtures. Package
JIT/AOT, transport and differential checks live under `packages/ci/`.
Compiler-specific fixtures live under `scripts/tests/`.
`JsonDecode` adds pure composable typed decoders, with field/index error paths,
checked numeric conversion, explicit missing-versus-null handling, alternatives
and recursive decoders. Its entry points reject duplicate names throughout the
tree before decoding, including unknown fields. `JsonEncode` composes ordinary
`'a -> Result Json.Value Error` functions, locates failures, rejects duplicate
object builder fields and non-finite Floats, and sorts dictionary keys.
The web package depends on this source library. `Web.json`/`jsonWith` and
`respondJson`/`respondJsonWith` render raw/typed JSON responses; `readJson` and
`bindJson` decode request bodies while forwarding effects. The binding helper
maps unsupported Content-Type to 415 and syntax/schema errors to 400; transport
and encoding errors become `Fail`. JSON responders retain middleware headers.
Use the shared `packages/` root for contract tests. The compiler's web execution
fixtures additionally verify effect forwarding and JIT/AOT loopback examples.

The optional `packages/cli` library exposes `Args`, a pure typed argv parser.
Value readers and flag/option/positional declarations compose into application
records, with generated help/version outcomes and structured errors carrying
command paths and original argv positions. Checked decimal Int readers reject
overflow. Single-valued options reject duplicates; flags are idempotent, counters
and repeated options preserve occurrences. `--` ends option parsing, while an
option's following value is consumed literally. Definition validation precedes
scanning, and typed decoding follows declaration order. Test it directly with
`fai test -C packages cli`; it depends only on the standard library.
`Args.command`/`commands` support nested typed subcommands. Parent options are
inherited before and after child selection; aliases must be unique along a path
but may repeat in siblings. Command-bearing levels have options and one command
group, with positionals declared in children. The option terminator remains in
effect across command selection. Help follows the active command, and `helpFor`
renders any declared path directly; all branches are validated before scanning.

The optional `packages/http-client` library exposes `HttpClient`, with immutable
request builders, typed JSON/text/byte responses, origin-scoped default headers,
and scoped connection pools. Encoding and validation precede I/O. Response errors
retain status/headers and bounded byte previews, while JSON failures retain their
source locations or field paths. One cooperative deadline covers complete body
consumption; caller cancellation has a distinct error. Buffered bodies have a
configurable size limit. Pure `prepare`, `decodeResponse`, and `decodeStream`
entry points support native Fai contracts (`fai test -C packages http-client`).
Redirects have bounded hops and method-aware body replay; cross-origin hops strip
default and configured sensitive headers. Opt-in GET/HEAD retries use selected
status codes, bounded backoff and Retry-After, sharing the operation's deadline.
Discarded responses are released before another attempt, and consumers see only the
final response. `HttpClientPolicy` exposes the pure decision function for tests.
`HttpClient.withResponse` consumes a final byte stream in a callback, forwarding
the consumer's effects and retaining the overall deadline. It applies status
expectations before invoking the consumer, runs the consumer once, and releases
the response before returning. Streaming bypasses the buffered-body limit.

The optional `packages/sse` library supplies the shared `Sse` event-stream codec.
It implements UTF-8 replacement decoding, all SSE line endings, ordered event/
checkpoint/retry observations, and validated outbound frames. Its incremental
decoder stops at one observation, preserving consumption order within a chunk;
partial events are discarded at EOF. Line/event byte limits are configurable.
Run its native contracts with `fai test -C packages sse`.

`Http.ServerResponse` supports ordinary `Ready` responses and scoped `Produced`
responses. Managed HTTP/HTTPS listeners send validated headers before starting a
`BodyProducer`, serialize its chunk writes through a lifetime gate, and close the
writer before completing the response. HEAD and bodyless statuses skip production.
Producer failures and cancellation close unfinished responses.
`Web.sse` streams shared SSE frames with middleware headers preserved.
`Web.sseWith` uses a managed producer and the configurable
`SseServer.Options.heartbeatIntervalMs` (disabled by default) for automatic idle
comments. A bounded acknowledged queue keeps one producer and one timer alive
through the send, then cancels and joins both. Timer ticks never cancel source
reads. `Produce` is a terminal Web outcome; `Web.lastEventId` reads the resume
header, with replay owned by the application.
`HttpClient.withEvents` reads a single SSE connection, including POST responses,
and calls a sequential event consumer until EOF, 204, explicit stop, or failure.
SSE-specific connect/read-idle/overall durations are all configurable and override
the ordinary request timeout only for that operation. Callback time is excluded
from read-idle time; ID-only blocks and retry hints update returned progress.
`subscribeEvents` adds bodyless-GET reconnection, with optional sequential
lifecycle notices through `subscribeEventsWith`. EOF and transport/connect/idle
failures reconnect; 204 and explicit stop finish, and callback/codec/media/status
errors terminate. Last-Event-ID follows committed observations and origin-aware
redirects. Initial delay, optional delay bounds, every timeout, and reconnect
count are configuration; no fixed subscription or heartbeat deadline is imposed.

The optional `packages/sql` library supplies `Sql` and `SqlDecode`: explicit SQL
values, immutable row snapshots, effect-parameterized sessions, scoped cursors and
transactions, and composable pure row decoders. Names match exactly and ambiguous
column names fail; ordinals remain available. Operation and cleanup errors are
both retained. SQL syntax and placeholder conventions belong to each driver.
SQL scalars include booleans, exact decimals, UUIDs, temporal values with explicit
infinities/end-of-day, and JSON text. SQLite maps these richer values to integers
or text; explicit decoders retain type intent without converting decimals to Float.
`packages/sqlite` implements this API over the embedded `SqliteHost` capability.
Applications pass it explicitly in their runtime. SQLite sessions serialize native
operations, offload scheduled work to the blocking pool, and observe cancellation
through busy/progress callbacks. Transaction child sessions are exclusive leases;
parent aliases cannot join them, nested scopes use savepoints, and expired leases
or cursors fail. Connections and transaction ends finalize outstanding statements.
Bindings preserve NULL, full-width integers, text and blobs; row snapshots own their
data. Busy timeouts and outer transaction modes are configurable.

`Crypto` supplies audited SHA-256, HMAC, PBKDF2, constant-time comparison and
PostgreSQL SCRAM password normalization. OS entropy is a separate explicit
`Crypto.Entropy` capability. `Wire.peer` reports a TCP connection's actual peer;
`Wire.serverEndPoint` supplies TLS certificate channel binding. `Wire.cleanup`
masks sticky cancellation for bounded cleanup, restoring it afterwards and
cancelling children that outlive the cleanup boundary.

The optional `packages/postgres` package implements PostgreSQL v3 framing,
checked common scalar codecs, verified TLS and SCRAM authentication in Fai.
It shares SQL values with SQLite; exact decimals never pass through Float,
timestamp precision is checked at microseconds, and TLS channel binding can be
required. Pure protocol contracts run with `fai test -C packages postgres`.
`Postgres.withConnection` supplies the shared `Sql.Session`, using extended-query
parameter descriptions and named, bounded portals. Transactions pin child sessions
and nest through savepoints; cancelled operations target the original backend and
discard the connection. SQL is never automatically replayed.
`Postgres.withPool`/`withSession` add bounded FIFO acquisition, generation-checked
leases, idle validation, rollback/`DISCARD ALL` reset, configurable expiry and
minimum-capacity maintenance. Lifetime expiry retires a connection on return,
and scoped shutdown closes active connections and wakes waiters.

`TerminalHost` exposes an explicit full-screen `Terminal` capability: exclusive
scoped sessions own raw mode and the alternate screen, poll typed keyboard,
paste, mouse, focus and resize events, and restore terminal state on close/drop.
Polling takes a caller-configured positive timeout (at most 2147483647 ms) and
runs on the blocking pool. Unix polling preserves co-ready resize and input events.
`TextCells` supplies pure Unicode grapheme segmentation and display-cell widths
with an explicit East Asian ambiguous-width policy.
The optional `packages/tui` package builds a pure grapheme-aware cell renderer on
these primitives. Display text is sanitized, wide-cell overwrites preserve whole
glyph ownership, and frame differences preserve terminal style and cursor state.
`Ui` constructs typed attribute-list trees with stable hierarchical IDs. The pure
`TuiLayout`/`TuiInput` engine handles sizing, clipping, focus, modal restoration,
grapheme editing and virtualized lists/tables/transcripts. Domain values stay in
the application model; `TuiState` retains mounted interaction state. Key mapping
is configurable by widget kind, and visible-range messages support paged sources.
`Tui.run` owns the full-screen MVU lifecycle. Pure init/update/view functions use
effect-carrying commands and keyed/revisioned subscriptions. A bounded batched
mailbox supplies backpressure; replaced work cannot deliver stale messages, and
cancelled jobs keep their concurrency slot until completion. Shutdown restores
the terminal before joining cooperative background work. Runtime-reported faults
also restore an active native terminal before process termination.
`Form` supplies typed field composition, exact integer decoding, accumulated
validation, draft/touched/dirty state, configurable error visibility and
revision-checked async errors. Submit commands reveal the first invalid field.
`TuiMarkdown` caches completed display lines and reparses only the unfinished
line on append, providing an indexed source for virtualized agent transcripts.

`ProcessHost` supplies an explicit native `Process` capability. A supervised
session owns one child or a connected pipeline, with bounded tagged stdout/stderr,
chunked stdin writes, structured exit statuses and configurable monotonic deadlines.
Unix process groups retain their unreaped leader identity through teardown;
Windows children enter kill-on-close Jobs before their primary thread resumes.
One supervisor per session multiplexes nonblocking pipes; blocked child I/O never
occupies the general blocking pool. Closing expires aliases, stops the groups and
reaps direct children. External programs execute with their OS permissions; the
`ProcessHost.Process` effect represents that native authority.

The optional `packages/process` package adds pure command/environment builders,
concurrent finite-input capture, typed failures with partial output, explicit exit
checking and an effect-carrying `Runner` record for scripted application tests.
Native contracts run with `fai test -C packages process`. Native supervision owns
monotonic deadlines; execution carries `{ Concurrency, ProcessHost.Process }`.
`Process.withOutput` forwards sequential consumer effects and retains a bounded
preview; `communicate` unions producer and consumer effects. `withChild` exposes
manual full-duplex operations inside an expiring scope. `ProcessText` incrementally
decodes bounded UTF-8 LF/CRLF lines independently for each output pipe.
`Process.pipeline` connects commands through native pipes; `runPipeline` and
`withPipelineOutput` retain ordered stage exits and tagged stderr. Every stage is
validated before launch, partial startup closes the started stages, and explicit
all-stage or last-stage success policies interpret nonzero exits.
Process stdio can be piped, inherited or discarded. Intermediate pipeline links
stay piped. Startup failures retain statuses of already-started stages; explicit
stop also observes an expired operation deadline before beginning cleanup.

The optional `packages/llm` library defines pure model requests, ordered content
and provider-tagged continuation items. `LlmSchema` pairs portable JSON schemas
with typed decoders and explicit local refinements; object fields are required,
unknown fields fail, and nullable values remain distinct from missing fields.
Tool-result continuation checks IDs and preserves native item order.
`LlmOpenAI` implements the native Responses protocol with pure encoding and event
reduction. Scoped `Llm.generate`/`withStream` use existing networking capabilities,
preserve request IDs and native continuation items, and reject premature EOF.
`LlmAnthropic` accumulates indexed Messages blocks and cumulative usage, retaining
thinking signatures and grouping adjacent tool results. Truncated argument JSON
remains partial data. `LlmReplay` exercises both codecs with pure transport chunks.
`LlmTool` separates serializable definitions from effect-carrying handlers, checks
arguments before invocation, and preserves call IDs in results. Structured-output
helpers retain the original response alongside the decoded application value.
Model retries are opt-in and limited to rejected HTTP requests before generation
events are exposed. One deadline covers attempts, callbacks and backoff; failures
retain partial state, provider metadata and attempt/event counts.
The LLM examples include an application-controlled coding assistant with typed
file and command tools, a streaming TUI, and versioned SQLite conversation state.
Interrupted tools are recorded without automatic replay. Native contracts and
local-provider JIT/AOT fixtures cover both protocols without external credentials.

`HttpClient.foldEvents` threads application state through scoped SSE callbacks,
retaining typed callback errors, response metadata and bounded error bodies.
Cancellation and deadlines retain the final committed state after worker cleanup;
read-idle time excludes callback execution.

## 6. Compiler pipeline

The optional `packages/diff` library provides deterministic Myers/patience
sequence alignment, snapshot-backed line diffs, Unicode-aware review options,
source-mapped inline detail and exact unified patches. Work-limited coarse
fallback is explicit and marked; review equivalence never erases exported
changes. Strict patch application supports opt-in bounded exact relocation and
pure all-or-error batches, with paths mapped explicitly by callers. It depends
only on `unicode`; CLI/TUI examples and Git interoperability fixtures live in
the separate `packages/diff/examples` package.

The optional `packages/unicode` library supplies pure Unicode 18.0 extended
grapheme and default word segmentation, full default case folding, and all four
normalization forms. Its own checksum-pinned data makes behavior independent of
the compiler's Unicode version. Byte-addressed cursors retain immutable inputs;
mapped transforms retain exact contributing source ranges through expansion,
canonical reordering and composition. Explicit limits bound work, intermediate
scalars, combining runs, output and provenance. Complete official conformance
fixtures run in JIT and AOT alongside package contracts.

The optional `packages/compression` library supplies pure gzip, zlib and raw
DEFLATE codecs over the embedded `CompressionEngine` bridge. Immutable native
snapshots have content-based equality/hashing and copy-on-share transitions.
Canonical 64 KiB compression blocks bound encoder state independently of input
chunking; decoders retain a fixed history window. Explicit limits cover total
input/output, chunk size, gzip headers and members. Gzip validates concatenated
members; strict whole-buffer decoding rejects trailing bytes. Typed streaming
readers preserve source/callback errors and committed state; emitted bytes remain
provisional until successful EOF validation. File/HTTP policy remains outside the
codec package.

The optional `packages/decimal` library provides pure exact-first arithmetic
over normalized arbitrary-precision coefficients, checked decimal exponents,
canonical NaN and signed infinities. Numeric equality ignores presentation scale;
`Decimal.compare` gives numerical total order. Rounding/division explicitly select
scale or precision and a rounding mode, returning the value and an inexact flag;
invalid arithmetic returns typed errors. Exact-binary and shortest-spelling Float
construction are distinct, and conversion back uses exact midpoint comparisons.
Resource budgets bound coefficients, alignment, output and arithmetic work.
The independent `packages/decimal-codecs` package adapts JSON, YAML and SQL without
changing their existing transport types or adding dependencies to arithmetic.

The optional `packages/yaml` library supplies whole-input YAML 1.2 parsing with
UTF-8/16/32 detection and original-byte locations. Its finite document arena
retains tags, complex mapping keys and alias edges, including cycles; Core-schema
application projection instead enforces string keys, unique explicit fields and
bounded acyclic expansion. Numbers retain exact values before checked native
conversion. Merge keys and pure custom tag handlers are explicit options. Typed
codecs and JSON conversion preserve located failures; normalized rendering keeps
mapping order and graph alias semantics. Native JIT/AOT fixtures account for all
402 cases in the pinned YAML test-suite data release and exercise parser, render,
numeric and expansion limits.

The optional `packages/semver` library provides pure SemVer 2.0 values with
unbounded decimal core components, strict parsing and an explicit lowercase-v
tag parser. Equality preserves build metadata; `Semver.compare` implements
metadata-independent precedence. Core bumps and `release` clear both metadata
sections. `SemverRange` uses Fai's full-version requirement syntax, with prerelease
eligibility scoped to the matching alternative and stable first-input selection
on precedence ties. `SemverFai` validates the compiler's unsigned-64 core and
no-build-metadata constraints. Native contracts and JIT/AOT fixtures cover input
locations, large values, canonical requirements, and version selection.

The optional `packages/glob` library provides pure byte-oriented `Glob`,
`GlobSet` and Git-compatible `Ignore` matching, plus capability-based `GlobWalk`
discovery. Compiled immutable automata avoid recursive backtracking; recursive
stars and brace alternatives retain bounded state. Native relative paths use
lossless matching bytes (Unix bytes, Windows UTF-8/WTF-8), with explicit ASCII
case policy. Ignore decisions retain source locations and excluded-parent reasons.
Discovery defaults to sorted depth-first traversal, ordinary dotfiles included,
`.git` skipped, scoped `.gitignore` loading and no symlink following. It preserves
callback state and cleanup failures under early exit and cancellation. Native
fixtures compare Git decisions and exercise traversal through JIT/AOT; the coding
assistant's `find_files` tool uses the package.

The optional `packages/encoding` source library supplies pure RFC 4648 `Hex`,
`Base64`, `Base64Url`, `Base32` and `Base32Hex` codecs. Standard Base64 and both
Base32 variants default to padded output; URL-safe Base64 defaults to unpadded.
Decoders validate alphabets, exact padding and zero unused bits, with explicit
padding/case policies and typed byte-located errors. Shared immutable incremental
states retain at most one group, emit validated prefixes and preserve errors and
offsets across arbitrary chunk boundaries. Whole-buffer decoding is all-or-error;
finalization observes a snapshot and returns its tail. Native Fai contracts and
JIT/AOT fixtures cover binary data, size arithmetic, large buffers and chunked
processing. Its `fai.toml` owns the library, tests and runnable examples;
PostgreSQL, LLM image payloads and TUI clipboard output use manifest dependencies
and explicit imports such as `import encoding.Base64`.

The optional `packages/uuid` library stores UUIDs as opaque 16-byte network-order
values. Canonical, compact and URN codecs are pure; syntax validation accepts all
bit patterns while version/variant inspection remains explicit. Pure v4/v7
constructors preserve random payload bits and check the v7 timestamp's 48-bit range.
UUIDv4 generation requests 16 bytes from an explicit `Crypto.Entropy`; UUIDv7
requests ten bytes and optionally reads `Clock` once. Generation is stateless,
preserving actual clock rollback, with typed provider/length errors and timestamp
validation before entropy requests. Native Fai fixtures exercise both JIT and AOT.
`SqlUuid.Uuid` is a transparent compatibility alias to `Uuid.Uuid`; its existing
canonical-only parser and String error remain available. SQL values accept the
shared type directly. SQLite keeps canonical text storage, while PostgreSQL UUID
results decode directly from 16 network-order bytes.

The optional `packages/csv` source package uses a pure incremental byte parser
for text and arbitrary-byte records. It retains byte-addressed source spans,
validates text UTF-8 across chunks, and emits at most one record per feed step.
Strict width, doubled quotes and preserved field whitespace are the defaults;
record/field/input limits and BOM/newline policies are explicit.
`Csv` and `CsvBytes` expose distinct records/parsers, bounded collection and
explicit header modes. Header normalization detects collisions and retains the
original field metadata. Supplied headers establish strict width; flexible mode
preserves ragged records. Parsed records own their contents, not the whole input.
`CsvDecode` and `CsvBytesDecode` separate field readers from row composition.
Checked scalar readers preserve missing/empty/invalid distinctions; independent
errors accumulate with field indexes, header bytes and source spans. Extra
columns are accepted unless `exactColumns` is explicitly requested.
CSV writers validate and encode a complete record before exposing it to a sink.
Quoting, record endings, BOMs and total/buffered output limits are explicit.
Typed encoders validate named column schemas and preserve conversion errors;
text output protects a leading literal BOM from default-reader stripping.
CSV streaming keeps typed source errors and committed fold/write progress.
Explicit pull steps forward source and callback effects; file adapters preserve
native errors and close under cancellation-masked cleanup, retaining close errors
alongside results. Native Fai JIT/AOT fixtures cover files, expired aliases,
mixed effects, chunk boundaries and long streams without whole-file retention.
Incremental CSV fields accumulate in reversed lists before one materialization,
so parser snapshots do not cause repeated copying of a growing field buffer.

The optional `packages/toml` source library supplies pure TOML scalar and string
parsing. Integer conversion checks signed 64-bit bounds; temporal values retain
their spelling and fractional precision before checked standard-type conversion.
Multiline strings normalize line endings while locations retain input byte spans.
TOML documents track implicit, dotted, declared and sealed tables and arrays of
tables. Parsing, tree reconstruction and value extraction use explicit frames.
Normalized rendering sorts keys; `TomlDecode` provides strict typed combinators.
The Fai conformance executable checks the pinned upstream TOML 1.1 corpus.
The independent `packages/dotenv` parser retains ordered names, literal values
and source locations. Quoted multiline values normalize CRLF, unknown escapes
and duplicate names fail, and interpolation/environment mutation never occurs.
The optional `packages/config` library overlays explicitly ordered sourced trees:
tables merge, arrays/scalars replace, and missing environment names do not override.
Bindings use literal path segments; textual values retain their origin until
decoding. File loading requires an explicit base and skips only optional NotFound.
`ConfigDecode` distinguishes native TOML scalars from textual overrides, accumulates
bounded independent errors, and rejects unknown object fields by default. Optional
values/defaults apply only to absence. Path resolution uses an explicit base or
the winning file's directory, and errors retain the winning origin.
Configuration's native Fai integration fixture covers real files, environment
lookups and presence-aware CLI overrides through both JIT and AOT. TOML conformance
pins its external corpus and requires complete case coverage. Dotenv carries a
line/column checkpoint between entries rather than rescanning prior input.

`RegexEngine` supplies typed pure native regex primitives. Compiled programs use
description-based equality, ordering and hashing, independent of their bounded
scratch caches. Text search reports UTF-8 ranges and scalar offsets relative to
an explicit byte checkpoint; binary search supports arbitrary bytes. Whole-input
mode anchors parsed HIR, preserving alternatives and verbose pattern comments.
The optional `packages/regex` package provides distinct text and binary regex,
match and capture types. Text spans expose Unicode-scalar and UTF-8 coordinates;
search offsets preserve original-input anchor context. Capture access separates
unknown groups, unmatched groups and empty matches. All APIs remain pure.
Regex cursors are immutable values with advancing scalar checkpoints. Empty-match
iteration follows the native engine's non-overlapping rules; text advances on
scalar boundaries, binary input on byte boundaries. Bounded collection and
effect-forwarding folds preserve exact exhaustion and committed callback state.
Regex replacements distinguish literal values from compiled capture templates.
Templates validate references and numeric bounds against their retained regex;
callback replacement forwards effects and preserves typed failures with progress.
Output lengths are checked before joining pieces, and unmatched input is retained.
Regex splitting preserves empty pieces and uses explicit split counts separately
from resource limits. Native text requests validate scalar boundaries without
rescanning UTF-8 prefixes. Package contracts and relocated JIT/AOT fixtures cover
Unicode, bytes, shared programs, cursor aliases, callback order and output bounds.
Checked UTF-8 byte-range slicing borrows its source String while returning an
independent copy. Borrow inference propagates through slicing helpers; scalar
indices remain consumed, including full-width boxed values on error paths.
Native primitive ownership is tracked per argument, so borrowing a buffer does
not implicitly lend scalar indices to an entry that consumes them.

The optional `packages/logging` source package provides structured log records,
typed fields, target-prefix filtering and pure human/JSON Lines formatting.
Field layers use later-value precedence with sorted final keys. Validation bounds
the encoded record before JSON rendering, preserving exact integers and rejecting
non-finite Float encoding and duplicate nested JSON keys.
Checked loggers carry their sink and timestamp effects. Immutable child context
and lazy entry builders preserve filtering before construction or clock reads.
Fan-out retains per-destination successes and failures; an explicit best-effort
facade routes observable failures to a caller-supplied handler.
Logging file outputs write complete records in one native call, support explicit
flush policies, and expire after scoped close. Console outputs reflect Console's
existing Unit-returning write contract. Custom outputs can share a serialization
gate, and mixed sink/callback effects remain explicit in logger types.
The optional logging queue acknowledges a reserved transfer under one lifetime
gate, bounds outstanding slots/UTF-8 bytes including in-flight output, and uses
FIFO flush barriers. Closed or failed admission wakes blocked callers. Scoped
drain, cancellation and optional deadlines retain completion/failure/abandonment
counts and join the worker; retained endpoints cannot emit after shutdown.
`LogCapture` provides bounded structured-record snapshots under Concurrency and
clears retained aliases on close. Logging failures have machine-readable kinds
and preserve per-sink receipts. Native contracts and JIT/AOT fixtures cover both
queue budgets, admission cancellation, close races, file integrity and effects.

`Path` is a lossless opaque native path value: raw filename bytes on Unix and
little-endian UTF-16 units on Windows. Its pure lexical operations never consult
the filesystem or working directory. Text conversion is checked; diagnostic
display is escaped and never an operational path. Equality compares exact native
spelling. Normalization is lexical, preserves Windows verbatim paths, and does
not resolve symbolic links. Resolving relative paths requires an explicit
absolute base; Windows drive-relative children are rejected.

Filesystem operations take `Path` and return `FileSystem.Error`, including kind,
operation, source/destination paths and a native code. Binary reads have explicit
byte limits; UTF-8 decoding errors are distinct. Explicit close expires all file
handle aliases and is idempotent; writer flush failure still closes the handle.
`File.withReader`/`withWriter` mask cancellation for cleanup and preserve callback
and close failures. Stream file adapters render filesystem errors into their
String error channel; file sinks require Concurrency for reliable scoped cleanup.
Directory cursors retain lossless entry names and close through the same shared
state protocol. Metadata includes native identity and optional nanosecond Instants.
Rename is no-clobber; replacement and overwrite-copy are explicit. Copies reject
source/destination identity before truncation and do not follow destination links.
`Directory.list` bounds and sorts a collected listing; `Directory.walk` threads
state through a depth-first traversal with explicit entry, depth and open-cursor
limits, optional sorted order, link following and error policy. Stop, skipped
children and failures retain committed state; all active cursors close under
cancellation-masked cleanup. Cycle checks retain only ancestor identities.
`Temp.withFile`/`withDirectory` own exclusive randomly named resources in an
explicit parent. Scoped cleanup and final-drop fallback delete unpersisted entries;
writer aliases expire first. `Temp.persist` atomically transfers an entry with
an explicit overwrite policy. Recursive removal uses the native no-follow
implementation and may partially complete on error; in-flight OS deletion is
not interruptible, while the call observes cancellation before starting.
`File.withAtomicWriter` writes an exclusive temporary sibling and commits by
native rename. Options select overwrite, symlink handling, portable permission
copying and file/directory synchronization. Its result distinguishes no attempted
commit, uncertain rename outcome, and committed replacement; a post-commit sync
failure remains committed. Cleanup errors have a separate field.

```
source (.fai)
  → syntax              compiler/src/syntax       tokens, layout and AST with recovery
  → resolve             compiler/src/resolution   names, scopes and visibility
  → infer / typecheck   compiler/src/types        HM, rows, effects, coverage
  → desugar / optimize  compiler/src/core         typed IR and rewrites
  → check contracts     compiler/src/contracts    examples, properties, named tests
  → reference counting  compiler/src/ownership    ownership, borrowing and reuse
  → code generation     compiler/src/codegen      layouts, ABI and instructions
  → JIT or objects      fai-clif-adapter           verified Cranelift batches
  → link                compiler/src/driver       objects + runtime SDK → executable
```

`fai check --no-examples` stops after typecheck. `fai fmt` needs only lex+parse.
Memoized Fai queries pull on demand (§9). `fai run`/`fai test`
take the **JIT** path (no link); `fai build` takes the **AOT** path.

## 7. Building, running, testing

**The compiler (this repo):**

```sh
python3 scripts/compiler.py fetch-producer   # once on a cold machine
python3 scripts/compiler.py check-graph
export FAI_BUILD_PROFILE=ci
export FAI_BOOTSTRAP_TEST_CLIENT="$(python3 scripts/compiler.py ensure --profile ci)"
export PATH="$(dirname "$FAI_BOOTSTRAP_TEST_CLIENT"):$PATH"
fai --no-local --frozen -C compiler test tests/CompilerCommandTests.fai
python3 scripts/compiler_tests.py             # full Fai checks; Linux x64 also supports --controls
cargo clippy --locked --all-targets -- -D warnings
cargo fmt --all -- --check
```

**Fai programs (the CLI we are building) — summary; full reference in `docs/CLI.md`:**

```sh
fai build path/to/Main.fai        # → native executable (AOT)
fai run   path/to/Main.fai        # build + run (JIT)
fai check [path]                  # typecheck only (fast, incremental)
fai fmt   [path]                  # canonical-format in place (idempotent)
fai test  [path]                  # run example/forall contracts (JIT)
fai test --junit target/tests.xml # also publish a JUnit XML report for CI
fai test --list                   # discover without running bodies or fixtures
fai test --deny-focused           # reject committed focus markers in CI
fai lsp                           # start language server (stdio)
fai query <q> …                   # read-only code intelligence (refs/type/api/caps/…)
fai daemon <status|stop|…>        # manage the per-workspace daemon
# global: --message-format=json   # structured diagnostics/output for agents/tools
```

`Env.args ()` exposes only application arguments: those after `--` in `fai run`,
or after the executable name in an AOT binary. Both JIT paths pass an explicit
argument list to their worker, shared with spawned tasks; an empty list does not
fall back to the worker's private command line.

The CLI is a **thin client** to a per-workspace **daemon** that keeps the
incremental query database hot. `fai query` is a **read-only** introspection
surface for agents (definitions, usages, types, module APIs, capability
footprints, type search). See **`docs/CLI.md`** for every command, all flags, the JSON
output schemas, and the daemon (MessagePack JSON-RPC) protocol.

## Compiler releases and changelog

Source packages use `.github/workflows/package-release.yml`, a manual-only
workflow documented in `docs/RELEASING_PACKAGES.md`. Their versions, READMEs,
compiler requirements, and `changelog.md` sections must already be committed and
merged. Package publication runs `fai publish --plan` once on Linux x86-64
using the exact published compiler. The plan checks macOS ARM64 and Windows
x86-64 dependency metadata. The package workflow runs native checks on
those platforms. The publisher verifies the Linux report against the immutable
compiler release before creating tags. Publication
pushes only immutable package tags, never a new main commit; package releases
never replace the compiler's Latest channel. Package releases at 0.1.1 support
Fai 0.1.x and 0.2.x; `web` 0.2.0 uses Fai 0.2.x. Only the 27 libraries are
published. The six example
projects set `[package] publish = false` and retain their tests in the workspace;
published libraries do not depend on them. The CLI rejects publication and
planning for private projects independently of source-level visibility.

**Every compiler, runtime, tooling, or embedded standard-library change must add
or update an entry under `[Unreleased]` in `changelog.md`.** This includes internal
improvements, CLI/daemon/LSP/editor changes, installers, and build/CI/release tools.
Fai source packages under `packages/` have independent release histories and are
excluded. Mixed changes still need an entry for the compiler/tooling/std portion.
Describe the behavior concisely; include migration guidance for breaking changes.
Related work can update one existing entry. CI enforces the changed-path policy.

The public entry point is `fai`: **`fai update` updates dependencies**, **`fai
upgrade` installs/selects the stable compiler**, and **`fai installer upgrade`
updates the native launcher**. `fai toolchain` manages side-by-side installations
and exact project pins. Downloads are explicit; compiler invocations use installed
versions. See `docs/INSTALLATION.md` and `docs/CLI.md`.

### Releasing a compiler with an agent

The release workflow is **manual-only** (`.github/workflows/release.yml`). All six
native targets in `scripts/release-targets.json` must pass before publication:
Linux/glibc, macOS, and Windows/MSVC, each on x86-64 and ARM64. Release assets
include compiler/launcher archives, `release.json`, `SHA256SUMS`, `install.sh`, and
`install.ps1`. Every artifact identifies one exact source commit and version.

1. Start with an explicit version or bump intent. Create a feature branch from
   current `origin/main`, then run `python3 scripts/release.py prepare VERSION`.
   This updates Cargo versions/lock entries and promotes Unreleased notes into a
   dated release section. A single `### Deferred` subsection stays under
   `[Unreleased]` until its entries move to an ordinary release category.
2. Review and commit those edits. Run `python3 scripts/release.py validate
   --version VERSION`. Open the release-preparation PR and require the normal
   protected checks before merging. Never commit release preparation directly to main.
3. Check out the exact merged release commit in a clean checkout. Run
   `python3 scripts/release.py dispatch --version VERSION --source-ref COMMIT`.
   The JSON result identifies the particular workflow run; monitor it with
   `gh run watch RUN_ID --exit-status`.
4. The workflow forces full source verification, builds and exercises all native
   targets, creates annotated `vVERSION` only after qualification, uploads a
   complete draft, and publishes changelog-derived release notes. Stable Latest
   promotion is serialized and compared by SemVer; prereleases stay opt-in.
5. Verify publication with `python3 scripts/release.py verify --version VERSION`.
   Report the release URL, commit, and workflow result.

On failure, inspect that run and retry the **same version and commit**. Draft
assets may be resumed; published tags/assets are immutable. Never force-move a
release tag. Correct a published defect with a new version; the stable pointer
can be rolled back to a known-good release. Repository administrators enable
GitHub immutable releases before the first publication. Detailed prerequisites,
commands, qualification, recovery, and rollback are in `docs/RELEASING.md`.

## 8. Rust coding conventions

Compiler development can reuse an optimized assertion-enabled compiler
bundle through `scripts/compiler.py` (see `docs/DEVELOPMENT.md`). Its exact key
includes all declared tool sources, embedded std, dependencies, profile and host
compatibility, but excludes `packages/`. `fai build-info` exposes source, whole-tool
and backend identities. Daemon protocol 7 and endpoint names distinguish different
whole-tool builds of the same version. The SDK includes all native import libraries
needed beyond the platform toolchain. A bare Cargo client requires a complete kit.

- **Edition / toolchain:** Rust **edition 2024**, toolchain pinned (currently
  `1.96.0`) via `rust-toolchain.toml`; canonical Rust formatting pinned via
  `rustfmt.toml` (`use_small_heuristics = "Max"`). Lints are denied workspace-wide
  in `[workspace.lints]` (`warnings`, `unsafe_code`, `clippy::all`) and builds
  must also be clean under `clippy -D warnings`.
- **No hand-written `unsafe`** outside `fai-runtime` and `fai-codegen` memory
  primitives, and only with a `// SAFETY:` comment justifying each block. The sole
  other hand-written `unsafe` is the **Windows process-control FFI**: the
  shared launcher/daemon handle-inheritance fix in `fai-toolchain` and the worker's
  shared Job-Object resource limits in `fai-runtime` call `windows-sys` directly (the peers of the
  safe `nix` calls used on Unix, for which no safe wrapper exists), each in a
  scoped `#[allow(unsafe_code)]` with a `// SAFETY:` comment. Crates
  that define salsa queries (`fai-db` and the phase crates such as `fai-syntax`)
  carry only salsa's macro-generated `unsafe` via a scoped `#![allow(unsafe_code)]`.
- **Errors:** library crates return `Result` with typed errors; never `panic!`
  on user-reachable input. Reserve `panic!`/`unwrap` for compiler invariants
  that are genuinely impossible to violate, and prefer `debug_assert!`.
- **No `unwrap`/`expect` on user input paths.** A malformed program must produce
  a `Diagnostic`, never a crash.
- **IDs over pointers.** AST/IR nodes are stored in arenas (`Vec`) and referenced
  by newtyped indices (`ExprId`, `TypeId`, `Symbol`, …), not `Box`/`Rc` graphs.
- **Intern strings** (identifiers, labels) to `Symbol`; compare by id.
- **Spans everywhere.** Every AST/IR node and diagnostic carries a `Span`. Never
  discard source locations.
- **Determinism.** No `HashMap` iteration order in output; use `FxHashMap` for
  speed and `BTreeMap`/sorted vecs where ordering is observable.
- Public items get doc comments; modules start with a `//!` summary.
- **Comments and commits explain the code, not the process — this is a hard
  rule, enforced.** Code comments, doc comments, and Git commit messages (subject
  *and* body) must be self-contained and make sense to a reader who has never seen
  the roadmap. **Never** name a planning/process artifact:
  - **milestone names** — `M0`, `M2`, `M3`, `M3.5`, … (and never "this milestone");
  - **build-plan phases** — `Phase 2a`, "Phase 2.5", …;
  - **decision-log identifiers** — `Q7`, `D14`, `D45`, …;
  - **the roadmap / issue tracker as "the plan"** — write "noted as future work", not "see the plan".

  This holds **even when the change implements a milestone or a logged
  decision**: describe the behavior, not the roadmap step that produced it. So:
  - write "Add the native runtime", **not** "Implement the M3 runtime";
  - write "no reuse analysis yet", **not** "reuse is deferred to M6";
  - write "record the design decisions in the design memory", **not** "see D45–D55
    in `docs/MEMORY.md`".

  Pointers to the durable specs (`docs/CLI.md`, `docs/MEMORY.md`, `AGENTS.md`) are
  fine when they document a real contract (e.g. a wire schema or a naming
  convention). A commit
  whose subject or body names a milestone, phase, or decision id **must be
  reworded before it merges** (reword local history with `git rebase`). Describe
  *what changed and why*, not the step in a roadmap that produced it.
- **Work on feature branches — never directly on `main`.** Every change lands on a
  short-lived feature branch (`git switch -c <topic>`) and merges into `main`
  through a pull request; `main` is never committed or pushed to directly. Keep
  the branch focused, update it against `main` before opening the PR (or its
  predecessor in a native PR stack), and let the CI gates (§12) pass before merging.
- **Complete delivery automatically.** After implementing and validating requested
  changes, commit them, open the pull request, monitor CI, and merge once all four
  required checks pass on the exact current head. No separate user prompt is
  needed to open or merge the PR. Resolve failures and preserve branch protection.
- **Compiler release policy:** the owner approved landing the qualified
  [compiler stack](https://github.com/Krzysztof-Cieslak/fai/stack/995)
  and preparing 0.3.0-alpha. Preparing and qualifying a release does not
  authorize publication. Keep the stable channel on Fai 0.2.0.

### Dependent changes: native GitHub PR stacks

Use GitHub's **native stacked pull requests** for dependent changes. Install
GitHub CLI **2.90.0 or newer** and the official extension:

```sh
gh extension install github/gh-stack
gh stack init --base main <first-branch>
# Commit the first focused change, then create the next layer.
gh stack add <next-branch>
# Commit the next change, then rebase and publish the stack.
gh stack rebase
gh stack submit --auto --open
gh stack view
```

To adopt an existing chain, pass its branch names to `gh stack init --base main`
in **bottom-to-top order**. Each PR targets the branch below it; the bottom PR
targets `main`. Use `gh stack rebase` for cascading updates, with `--upstack`
after editing a lower layer. Resolve conflicts with `gh stack rebase --continue`,
or restore the stack with `gh stack rebase --abort`.

Watch CI in the background. Before merging, require **all four checks in §12 to
pass on the exact current head of every PR being merged**; preserve strict branch
protection. Also verify the highest PR in the proposed group. Intermediate
layers can have four green checks with Linux-only coverage. If the verifier
requests a rerun, run **all jobs** using the printed `gh run rerun RUN_ID`
command, wait for success and repeat verification before merging. Recheck
after a push, rebase or change to the group.

```sh
python3 scripts/ci.py merge-point <top-ready-pr-number>
# Proceed only on success, including when merging a partial stack.
gh stack merge <top-ready-pr-number> --yes --rebase
gh stack sync
```

This lands that PR and every unmerged PR below it on `main` in one atomic stack
operation. Prefer this workflow over hand-written serial rebase/merge loops.
Keep affected worktrees clean for rebase/sync; the extension coordinates branches
across linked worktrees. Use the explicit merge above so the group ends at a
[verified merge point](docs/DEVELOPMENT.md#ci-for-stacked-pull-requests).

Reference: https://docs.github.com/en/pull-requests/get-started/stacked-prs-quickstart

## 9. Performance & incremental compilation

Compile throughput is *the* feature: the goal is sub-second edit→diagnostic and
edit→test loops for AI agents. Incrementality is **foundational, not deferred** —
the architecture is demand-driven from the front-end milestones. When in doubt,
measure (`cargo bench`, golden timing tests, and the tracked `edit→diagnostic` /
`edit→test` latency benchmarks).

**Query engine.** `compiler/src/foundation/Query.fai` memoizes pure queries.
The native host uses Salsa for input snapshots. The Fai engine re-runs only
what transitively changed.
Two properties carry the wins:

- **Early cutoff / firewalling** — if a re-run query yields the same result, its
  dependents don't re-run. A reformat or comment edit changes the file but not
  the parsed item → zero downstream work.
- **Definition/SCC granularity** — the cache unit is a definition (or an SCC of
  mutually-recursive defs), effectively per-function.

**Position independence (the enabler).** `parse` produces a stable **item tree**
keyed by position-independent `ItemId`s, with **spans in a side-table**. Semantic
queries depend on position-independent content; spans are resolved late, only for
diagnostics. Keep semantic query inputs free of absolute offsets, or
incrementality collapses (there's an edit-churn test that asserts "add a comment
→ near-zero recompute").

**Firewalls our design already gives us.** Required public signatures make a
module's `module_exports` cheap and stable, so editing a *private* body never
invalidates other modules, and public bodies typecheck independently (needing
only callees' signatures). Determinism makes content-addressing sound. The
uniform (non-monomorphized) representation means each generic is compiled once,
so a new call site elsewhere doesn't invalidate its code.

**Caching layers.** (1) in-memory salsa (hot, in the daemon); (2) on-disk
**content-addressed artifact cache** — `object_code(Def)` keyed by
`hash(rc_emit(Def)) + target + compiler-build-identity + instrumentation-flags`,
so cold runs reuse compatible backend output. The build identity fingerprints
compiler sources, embedded std, dependencies, toolchain, and build settings;
(3) shared/remote cache later (portable by construction).

**Runtime topology.** A per-workspace **daemon** (`fai-server`) holds the live DB
and serves a thin CLI client over MessagePack JSON-RPC (see `docs/CLI.md`).
Read commands run **concurrently** on cloned database snapshots (the lock is held
only to sync inputs and clone a snapshot); an input change **cancels** in-flight
reads, which retry on the new revision. With LRU eviction to bound memory.
`IndexView` shares declarations and resolved uses between `fai query` and the
LSP. Both the database revision and source registry must match for reuse.
Repeated reads can supply only changed files if membership, source identities
and dependency aliases agree. A failed update leaves the old snapshot intact.

**Execution.** `fai check` runs front-end queries only (no codegen/link); JIT
serves the `run`/`test` inner loop (no link); AOT (`fai build`) uses the object
cache plus a fast linker (mold/lld).

**Lower-level practices.**
- Hand-written lexer and parser; avoid regex on the hot path.
- Reuse allocations; prefer `&str`/`Symbol` over `String` clones; **intern**
  identifiers/labels/paths.
- `FxHashMap`/`FxHashSet` (rustc-hash) internally; deterministic ordering where
  observable.
- Parallelize across independent defs/modules with `rayon` (Cranelift codegen is
  embarrassingly parallel per function). Per-definition AOT object emission and
  the run-path lower/reference-count gathers already do this: each worker takes
  its own database-handle clone (`Db::clone_box`; salsa databases are `Send` not
  `Sync`, so handles are cloned, not shared), order-preserving so builds stay
  deterministic. The JIT compile generates each function's machine code in
  parallel too (`Context::compile` across the pool, needing only the shared ISA),
  building the IR and linking the shared module serially.
- Opt-in monomorphization for hot paths is an M9 optimization, never a
  correctness requirement — and the one feature that *hurts* incrementality, so
  it stays opt-in.
- An **incremental verifier** (compare incremental vs from-scratch) runs in CI;
  cache keys include compiler version + flags.

**Benchmarking.** Performance is guarded two ways:

- **Deterministic guards** (`crates/fai-tests/tests/perf_guards.rs`) assert
  incrementality properties via the query-execution **event log** (a count of
  which salsa queries re-ran), not wall-clock — so they gate in CI without
  flakiness. The headline guard: a localized edit's recompute is **independent of
  workspace size** (the cross-module firewall).
- **Wall-clock benches** ([divan]) are for local profiling: `cargo bench`.
  `inference.rs` covers cold check vs warm incremental edits over a synthetic
  corpus; `contracts.rs` covers the `fai test` edit→test loop (synthesize → JIT →
  run), and `fai-cli`'s `test_loop.rs` benches the same loop end-to-end through
  the real binary and its daemon (client → daemon → worker subprocess);
  `lsp.rs` covers each language-server request in isolation (hover,
  go-to-definition, diagnostics, completion and its lazy `completionItem/resolve`,
  signature help, references, rename and prepare-rename, document & workspace
  symbols, semantic tokens, inlay hints, formatting — whole-document, range, and
  on-type — and code actions) both as warm analysis and as full round trips
  through the real server, while `lsp_scenarios.rs` covers multi-step editor
  workflows (a keystroke-incremental typing session, the type-a-character →
  diagnostics loop, cross-module change propagation across every open dependent,
  a rename refactor, and a typo → quick-fix) — both over the synthetic corpus
  *and* a hand-written multi-module store application (under `samples/store/`, via
  [`fai-corpus`](crates/fai-corpus)'s `realworld` fixtures) whose rows link to the
  exact source line each probes; the two benches share an in-memory `fai lsp`
  client harness (`benches/harness/`). `micro.rs` covers the inference
  primitives; `stress.rs` covers pathological scenarios. The deterministic
  [`fai-corpus`](crates/fai-corpus) generator backs the corpus benches and the
  guards.
- These benches' **timings are not a CI gate** (shared runners are noisy). The
  `CI` workflow still **compiles** them (`build --all-targets`) to prevent bitrot,
  and a separate **`Benchmarks` workflow** (`.github/workflows/bench.yml`) is
  **disabled by default and manual-only**. When explicitly enabled, it publishes
  an **informational** report — a Markdown summary on the run page plus the raw and
  parsed (`bench-results.json`) results as artifacts — rendered by the
  `bench-summary` tool (`crates/fai-tests/src/bench_summary.rs`). An intentional
  run **executes** every benchmark, failing only when a benchmark **crashes or its
  Fai-vs-Rust result diverges from its oracle** (a bug, not a perf regression),
  never on a timing. The manual run keeps the long settle time for steady
  medians. It never fails the build on timings; the deterministic guards remain the
   sole performance gate. Cross-language comparisons use **AOT on all three
    sides**: `algorithms_aot_warm` measures checked batches in persistent native
    workers, `algorithms_aot` includes process startup and shutdown, and
    `algorithms_mem` records isolated process RSS across input sizes and repetition
    counts, with matched floor executions. Rust peers use the compiler-independent
    `fai-bench-workloads` crate; all three sides select one workload per executable.
    Reviewed contracts and executable-set identities qualify comparisons before
    results are summarized. `allocation_design`, built with `allocation-stats`,
    measures source-identical optimization controls in optimized AOT code. Its
    Fai object/backing counters retain their own accounting domain; RSS is a
    deployment footprint rather than a compiler-win count. Inputs arrive at runtime. Warm
    measurements report the harness floor without subtracting it; floor-limited
    or incomplete comparisons cannot establish compute parity. The separate
    `algorithms_jit` suite is **Fai regression coverage**, using Rust only for
    untimed answer validation. The OCaml baseline uses **5.5.1 with upstream
    Flambda and `-O3`** in the manual workflow; an absent default compiler remains
    optional locally, while an explicit invalid selection fails. The
   benchmarked algorithms (the `ALGORITHMS` registry in
   `crates/fai-bench-workloads/src/algorithms.rs`, each a Rust oracle paired with a
   `samples/algorithms/` module and an OCaml dispatch arm) deliberately span a wide
   range of runtime shapes —
   arithmetic/recursion, lists, persistent `Dict`/`Set` (including tuple keys),
   strings and ADTs, records with `Float` fields, dynamic programming, closures,
   bitwise intrinsics, and interface dispatch — so a performance change is measured
   broadly rather than against a few cases; the `registry_is_fully_covered` test
   keeps the benches, the OCaml baseline, and validation in sync with the registry.
   The full
   benchmarking guide — every suite, the CI report, and the comparison methodology
   (including why the JIT and AOT benches' baselines are not comparable) — is
   **`docs/BENCHMARK.md`**.

Current performance tracking uses three generated reports: Perceus allocation
and space evidence, cross-language process memory, and cross-language runtime.
`scripts/performance.py` pins a freshly fetched main revision and runs a complete
checkpoint. The Rust `performance-report` tool strictly validates source/build
identity, raw observations, coverage and accounting domains before rendering.
Publication replaces the configured issue bodies and retains historical
snapshots in versioned evidence archives. See `docs/PERFORMANCE_REPORTS.md`.
Process-memory ratios are pairwise total-RSS comparisons. Application cases and
large floor shares retain ratios, with comparison class and floor percentages
reported explicitly. Missing/incompatible, instrumented or undersampled peers
exclude only their own pair; the 10% floor gate is specific to runtime timings.
Memory workloads have independent, source-reviewed size curves and ten storage
fixtures that grow element, node, key and body counts. Their `MEMSTAT3` protocol
pauses native peers before work and after consuming results, while a parent reads
current/peak RSS externally. Post-workload RSS observes natural GC/allocator
retention; no forced collection, trimming or floor subtraction is used.
Runtime and memory reports have independent matched-kernel and application
sections. Runtime kernel summaries and rankings use only qualified kernels;
application warm and end-to-end timings have their own tables. Each memory
category owns its ratios, arithmetic/geometric means, nearest-rank p90, paired
coverage, residency table and input axes, with no blended all-case average.
Each declared case has equal weight within its category; memory statistics remain
descriptive process-footprint comparisons.
Reader-facing headings are **Shared algorithms** and **Standard-library workloads**;
raw classification tags stay stable. Compact overviews consistently select the
largest input, with the lowest repetition count for RSS. Summaries still use all
declared cases. Full curves, overhead, process startup/shutdown, residency, input
definitions and provenance are expandable. Source-linked names, grouped numbers
and human-sized units aid reading; ratios use unrounded observations, and short
notes explain omissions without repeated classification/status columns.
Issue-report presentation lives in `scripts/performance_report/`, outside the
compiler fingerprint. A versioned Rust JSON exporter owns evidence validation,
ratios, omission reasons and statistics; Python owns names, units and layout.
Presentation-only CI runs Python syntax checks and two integration fixtures.
Mixed package/presentation edits run both relevant lanes, while changes to the
exporter or CI rules retain full compiler checks. Publication records the retained
validator and exact Python sources and versions each presentation refresh.

Benchmark contracts also pin construction, materialization and traversal phases.
The main sorting peers share explicit algorithms; linked parser/evaluator,
permutation, JSON and binary-lookup peers share logical structures and lifetimes.
Native library-sort and map alternatives remain available as application controls.
Hash workloads start empty without insertion-count reservations, retaining their
native hashing/probing policies as application comparisons. UTF-8 builders share
one classification policy. Catalogs retain per-pair implementation notes, and
untimed boundary-input answers are checked against the exact warm-worker hashes
before publication. Contract changes require fresh measurements, never relabeling
historical observations. See `docs/BENCHMARK.md` for the current workload matrix.

The inference solver carries always-on thread-local **work counters** (variable
resolution clones, occurs-check node visits, free-variable visits — see
`fai-types/src/perf.rs`) so its asymptotic complexity is gated deterministically
by `crates/fai-tests/tests/perf_guards.rs`, not just wall-clock benches. The
super-linear hot spots the benches once surfaced have been addressed: solver
types share their children via `Rc` (so `resolve_shallow` is O(1), not a deep
clone) and the occurs/free-variable walks **borrow** and **memoize** shared
representatives; **local-`let` generalization** uses rank/level-based
quantification (no per-binding environment free-variable recomputation); and
unification **path-compresses** variable chains. The remaining super-linear case
is the occurs *walk* over a long ground application chain (O(n²) node visits, but
microseconds in practice once the dominant clone cost is gone — a structural
"variable-free" cache was measured to add per-node overhead for no real gain, so
it was dropped).

## 10. Diagnostics & error codes

- Every diagnostic has: a stable **code** (`FAInnnn`), a **severity**, a
  **primary span**, optional **secondary spans/labels**, a **help** message, and
  optional machine-applicable **suggestions** (span + replacement).
- Two renderers from one model: a human renderer (carets/labels, colors) and a
  **JSON** renderer behind `--message-format=json`. The JSON schema is stable
  and versioned; agents and the LSP consume it.
- All structured CLI output — diagnostics **and** `fai query` results — carries a
  `schemaVersion` and is a stable, versioned API. The schemas and the daemon
  protocol are specified in **`docs/CLI.md`**.
- **Error codes are an API.** Allocate codes by phase, documented in the
  error-code catalog **`docs/ERROR_CODES.md`**: `FAI0xxx` tooling/CLI/driver,
  `FAI1xxx` lex/parse, `FAI2xxx` resolve/visibility, `FAI3xxx` types/rows,
  `FAI4xxx` exhaustiveness/patterns, `FAI5xxx` capabilities, `FAI6xxx` contracts,
  `FAI7xxx` backend (Core lowering / codegen / runtime). Each phase crate owns its
  codes as a `pub const CODES: &[CodeInfo]` slice (code, title, default severity,
  and a prose `explanation`). The `fai-tests` catalog test aggregates them to
  enforce format, uniqueness, and that every code is documented; it also
  **renders `docs/ERROR_CODES.md` from those tables** (regenerate with
  `UPDATE_ERROR_CODES=1 cargo test -p fai-tests --test catalog`) and asserts every
  code constant defined in the sources is catalogued. Never renumber a shipped
  code.
- Parsing **recovers** and reports multiple errors per run; one mistake should
  not hide the rest.
- Trailing significant tokens after a declaration are **`FAI1020`**, never
  silently discarded. `fai fmt` leaves files with parse errors untouched.
- Formatting preserves nested expression comments. Collection separators print
  before trailing line comments, and commented tuples/parentheses may wrap so
  comments cannot absorb punctuation or closing delimiters.
- Source nesting is bounded: **`FAI1023`** reports more than 128 recursive grammar
  layers or 256 expression/type-tree layers (including iterative operator,
  application, and field chains). Layout-only wrappers do not add tree depth.
  Recovery skips the rest of the enclosing top-level declaration and resumes at
  the next layout boundary, keeping the daemon and language server alive.

## 11. Extending the compiler

| To change… | Edit… |
|---|---|
| Tokens / literals | `compiler/src/syntax` (note the `'a'` char vs `'a` type-var rule, §below) |
| Grammar / AST | `compiler/src/syntax` and `compiler/src/format`; add parser and formatting tests |
| Name resolution / visibility | `compiler/src/resolution` |
| Types, rows, inference, dictionaries | `compiler/src/types` |
| Desugaring / IR shape | `compiler/src/core` |
| Reference counting / reuse | `compiler/src/ownership` and `compiler/perceus` |
| Native codegen | `compiler/src/codegen`; `fai-clif-adapter` for low-level Cranelift operations |
| Runtime values / builtins / capabilities | `fai-runtime` |
| Contracts / generators | `compiler/src/contracts` |
| A new diagnostic | `fai-diagnostics` (allocate a code, document it) |
| CLI subcommands / flags | `compiler/src/tooling/CliGrammar.fai`, `CliParse.fai`, `CliActions.fai` and `compiler/tests/ToolCommandTests.fai`; native requests in `fai-cli` |

Outgoing HTTP heads validate method/header tokens, request targets, status/reason
lines, and control characters before any bytes are sent. `Http.multipartBody`
returns `Result (Stream Bytes 'e) String`, validating boundary and metadata before
construction; disposition names and filenames escape quotes and backslashes.

The HTTP server reader returns the decoded fields and immutable chunks alongside
the close decision and receive cursor. It distinguishes clean EOF between
requests from a read failure. The handler receives a stream over those chunks.
The server honors close even with buffered surplus. Buffered sends collect
the entire body before measuring its length and writing any output.
HTTP/1.1 servers retain connections across sequential and ordered pipelined
requests. Request bodies are fully decoded into independent chunks before the
handler runs; surplus bytes belong to the next request. A private byte offset
advances over buffered heads and fixed-length bodies. After UTF-8 validation,
the request line is scanned within its byte bounds. Known methods and versions
need no temporary strings. Single-slash origin targets without fragments build
the URL from their path and raw query; other forms retain general parsing.
Incomplete heads resume
their search relative to the compacted prefix, preserving split delimiters and
the per-head size limit. Either peer's
`Connection: close` ends reuse, and HTTP/1.0 requests close their connection.
Small complete pipelined responses use a bounded scoped writer. Handlers remain
sequential, but a later handler may start before an earlier write completes or
fails. Pending output can drain while that handler waits. Request reads,
informational replies, large responses and streaming producers flush preceding
output first. Cancellation may discard pending output and joins the writer.
The request loop keeps one flushing transport per pipelined connection.
The writer takes the pending byte buffer in wire order. Each message contributes
at most two chunks under the state lock; longer chunk lists are combined first.
The writer owns its batch independently of the next accumulation. Completion releases the
batch count while preserving concurrent admissions. The sole producer
registers its wait for capacity or a flush under the same state lock and
rechecks after each notification. When no buffered input remains, an
acknowledged drain lets isolated requests use direct sends again.
Response preparation returns complete chunks, a lazy chunked stream or a
validation/body failure in one private union. Failures write no response bytes.
Batch admission uses the prepared wire byte count, rejecting overflow before
applying the small-message limit.
Response producers finish and expire their writers before another request runs.
Cancellation and accept failure terminate the connection tasks, including idle
reads. There is no implicit idle timeout; applications own the serving lifetime.

Header validation uses fixed ASCII token predicates and carries immutable byte
lengths through scans. Outgoing response heads are validated before body framing.
Request fields use byte-oriented validation and whitespace trimming, then are
materialized from the validated UTF-8 head. Duplicate order and first-error
precedence remain intact; the scan carries byte offsets in a constant-stack loop.
Bytes concatenation checks the complete output size and appends into uniquely
owned left buffers, growing geometrically when full. Shared buffers copy into
a fresh result, and empty operands return the other value. Binary contents and
immutable aliases are preserved, including during large HTTP body collection.
When the required complete Bytes allocation fits below 16 KiB, spare growth
capacity stops at the last aligned size below that mapping boundary. Subsequent
growth resumes the normal doubling sizes. This avoids mapping spare capacity
early while preserving prompt release of genuinely large buffers.
`Http.textResponse` constructs its single Content-Type field directly, preserving
header spelling, body evaluation and status/reason behavior.
Managed sends and queued responses share one preparation step. A body-bearing
keep-alive response with no header or just `Content-Type` can append its computed
length directly after the original fields. The value is still validated first.
The completed wire size and chunks flow directly to the sender or queue.
Larger replies wait for earlier writes to flush. Header validation precedes
unsupported-protocol errors, and suppressed bodies remain unforced.
Standard status-line literals require an exact match on both status and phrase.
`Bytes.concatMany` collects a list of binary chunks into one checked allocation,
or transfers a sole nonempty chunk. HTTP buffering uses it after the body stream
has completed, preserving errors and chunk order without repeated growth copies.
Buffered sends calculate the checked length and join the head with those chunks
directly, without first materializing a separate flat body buffer.
`Bytes.slice` borrows its input and returns an owned reference when the clamped
range covers the complete buffer. Partial ranges are independent copies.
Both bounds remain owned and full-width index boxes are released on either path.
Byte length, indexing and UTF-8 validation also borrow their buffer. Borrow
inference propagates these loans through reader helpers and invariant-buffer
loops. Builders keep owned arguments for transfer and reuse.
Byte lengths and element reads compile to native loads with raw integer indices
and results, including in concurrent programs. Bounds failures keep the runtime
byte-index diagnostic; uniform and first-class boundaries retain normal boxing.
`Bytes.find needle bytes` returns the first byte offset of a complete pattern.
`Bytes.findIn start end needle bytes` restricts it to the clamped `[start, end)`
range and still returns an absolute offset. An empty pattern matches the start;
a reversed clamped range returns None. Search borrows its buffers and uses a portable
native byte-pattern engine. HTTP delimiter searches use its String-pattern
entry to borrow literal UTF-8 bytes without constructing a temporary buffer.
Typed search and byte-class scans pass bounds and return offsets as raw Ints.
Short patterns check a bounded number of candidate starts, advancing by one
after a miss so overlapping matches remain visible.
Validated request header names are filtered by their ASCII initial before any
lowercase metadata comparison; original spelling, order and errors are preserved.
String/Bytes conversion transfers a unique inline buffer by changing its kind.
Shared values and substring views copy; byte-to-text conversion still validates
UTF-8 and records the resulting String's ASCII property.
Buffered HTTP messages render their computed Content-Length directly after the
other fields, avoiding a temporary header collection while keeping validation.
Request framing, expectation and connection values are collected during the
same validated field scan. Interpretation still follows whole-head validation,
with repeated-field order and error precedence preserved.
Ordinary server response heads are also validated and classified once per send.
That response-local analysis drives connection policy, framing and rendering,
preserving duplicate order and HEAD/bodyless handling. It is released with the
send and is never cached across requests.
Selected response fields encode directly into one checked Bytes allocation,
using a generic terminated text-pair encoder. Prefixes, field separators, row
endings, suffixes, label masks and row direction remain caller-supplied; HTTP
validation and selection policy stay in Fai. Classified rows encode directly in
their final order without an intermediate pair list. The encoder borrows its
Strings and rows, supports substring views, and constructs no field-line Strings.
Internally assembled status lines validate the bounded numeric status and their
variable reason directly. Fixed protocol text and the generated final CRLF need
no temporary slices; invalid reasons still fail before body evaluation.
Received headers retain one validated UTF-8 head and an ordered field index.
A unique local array with spare capacity can become the table itself for up
to four pairs of immediate offsets. Shared and full arrays remain separate.
Selective lookup materializes matching values; bulk enumeration copies
all fields directly. The standard-library-private `TextPairs` storage primitive
also accepts existing String-pair lists. Its equality, ordering and hashing
observe only the ordered pairs, so parsed and constructed `Headers` remain
interchangeable, including as generic map/set keys. All storage forms own their
children through ordinary reference counting; retained headers survive later
requests and task transfer. `TextPairs` is an internal reserved standard module.
Contract generation builds its logical String pairs through the storage factory,
so `forall` over Headers and user generator overrides remain supported.
Incoming field names and values use bounded byte-class spans. A name must
be a nonempty token followed by a colon; a malformed name is checked for a
missing colon within its own line. Only CRLF or end-of-input completes the
value. Whole-head UTF-8 validation, optional
whitespace trimming, duplicate order and first-error precedence are preserved.
The generic span primitive borrows its buffer and four-word class, consumes its
scalar bounds, and contains no HTTP-specific rules or cross-request state.
Whole-string validation borrows UTF-8 bytes directly from text or a slice,
with four raw mask words. HTTP defines the accepted sets for tokens, values
and request targets; empty values are allowed, empty tokens and targets fail.
Incoming heads validate UTF-8 before interpreting the request line or fields.
After byte parsing, a uniquely owned head transfers into its retained header
text instead of being copied; shared inputs retain ordinary value semantics.
Saved headers may keep the buffer's normal bounded growth capacity.
Long valid byte-class prefixes use bounded 16-byte vector loads on supported
x86-64 and ARM64 processors. For a known four-word literal, the compiler can
embed a byte-membership table and both vector masks as read-only data. Dynamic
classes build the masks only for long prefixes. The first rejected
byte and exclusive end remain exact. HTTP metadata helpers directly handle
empty field lists after head validation, avoiding empty transformations while
preserving nonempty field order, errors and framing defaults.
Without Connection, Expect or framing fields a validated request has an empty
body and leaves the surplus cursor intact. Framing numbers use checked text
reads. Plain hexadecimal sizes use a bounded byte scan before extension parsing.

**HTTP framing invariant:** lengths are bounded nonnegative decimal values, and
repeated/comma-joined lengths must agree. Transfer codings are parsed as tokens;
unsupported or ambiguous framing returns `Err`. Chunked bodies validate data
CRLFs and consume all trailers through the final empty line before pool reuse.
The shared chunk decoder advances a byte offset across size lines, data and
trailers. A returned data piece owns its bytes; the server loop can retain the
offset for another request. A pooled client receives just the unread surplus.
Framing lines/trailers are bounded, large chunks are streamed in bounded pieces,
and buffered surplus travels with the pooled connection.
Buffered Content-Length request bodies use reads of at most 15 KiB, further
bounded by their remaining length. Transient receive buffers stay below the
page-mapped allocation class; final large bodies retain normal reclamation.
No per-connection receive buffer is retained.
Each thread can recycle up to 64 dead 15 KiB TCP receive buffers. They stay
charged as system storage until thread exit. Other sizes, ordinary Bytes and
buffers retagged as Strings use their existing release paths.
Unix TCP receives initialize only the prefix returned by the socket, in both
stack and heap storage. A new or recycled buffer starts with zero visible bytes.
The portable `Read` path initializes its full requested window before the first probe.
Incomplete header and framing-line reads retain their searched byte offset.
Only the possible cross-chunk delimiter prefix is examined again after appending.
HEAD, 204, and 304 responses have no body regardless of length metadata. Clients
skip bounded informational responses before the final head; protocol upgrades
and CONNECT tunnels return an explicit error. Servers omit forbidden payloads
without evaluating their body streams, retaining only permitted length metadata.
HTTP/1.0 connections require explicit keep-alive before pool reuse. Servers send
`100 Continue` before awaiting an expected request body, and reject other
expectations with `417` without waiting for that body.
Pool retries are limited to `getOn`'s known-empty GET after a reused connection
reaches EOF before any response byte. General `requestOn`/`postOn` calls are not
replayed; write, producer, cancellation, malformed-head, and partial-head errors
close the failed transport and retain the original error.
Method-preserving redirects (307/308) likewise require a known-empty body:
`get`/`getWith` can follow them, while general `request`/`requestWith` return the
redirect response. A 301/302/303 rewrite creates an empty GET and can safely
follow later redirects without re-evaluating the original stream.

**Lexer subtlety to preserve:** a leading tick is a character literal when it
closes (`'a'`, `'\n'`) and a **type variable** otherwise (`'a`, `'r`). This is
the F# rule; keep it covered by tests.
Unicode escapes in strings and characters must name scalar values in
U+0000–U+10FFFF, excluding U+D800–U+DFFF; invalid escapes produce `FAI1006`.

Integer literal magnitudes, in every radix, must fit an unsigned 64-bit word
(`0..18446744073709551615`); larger magnitudes produce `FAI1005` during lexing.
The word is interpreted as a signed `Int`, and unary minus wraps like subtraction.
In a `Float` expression context, lower the decoded signed word directly to a
binary64 literal. A value already fixed to `Int` still requires `Int.toFloat`.
Signed patterns use the same decoder, including `-0x1`, `-0o1`, and `-0b1`.
Pattern usefulness compares decoded literal values, including radix/separator
variants and equivalent escapes. Float keys use exact bits, so signed zeros stay
distinct. Redundancy diagnostics retain the original arm's source span.

**Reserved keywords include** `module`, `import`, `let`, `type`, `interface`, `match`,
`with`, `if`, `then`, `else`, `fun`, `public`, `internal` (the same-origin
visibility marker), `opaque` (the opaque-type marker, only before a `public`/
`internal` `type`), `as` (the as-pattern binder), **`foreign`** (the
foreign-function declaration marker), and
the contract-declaration keywords **`example`** and **`forall`**. Contracts are ordinary
declarations (peers of `let`), not comment text, so the symbols inside them
resolve through normal name resolution and are fully type-checked.

A **`foreign "native_symbol" name : Type`** declaration binds `name` to a native
runtime function (no Fai body); its written type is its signature. A `foreign`
declaration is **always module-private** (a raw native function is exposed only
through a capability interface — a `public` *or* `internal foreign` is
**`FAI2019`**) and its
signature **must name a capability in its effect row** (so a native side effect
cannot be laundered as pure — a missing effect is **`FAI5002`**). It lowers to a
generic foreign call (`Foreign { symbol, args }` in the Core IR), the same
out-of-line mechanism the host capabilities (`Console`, `Clock`, `Random`,
`FileSystem`, `Env`) now use — they are themselves ordinary `foreign`
declarations in `std/core/Prelude.fai`, no longer a closed compiler enum.

The **`Runtime` bundle `main` receives is extensible**: the default capability
instances (`stdConsole`, …) and `defaultRuntime` are `public`, and the entry
trampoline prefers a zero-arity **`runtime` builder defined in the entry file**
(falling back to `defaultRuntime`). A program composes the defaults with its own
(foreign-backed) capability instances into a fresh record and declares
`main : R -> Unit` for that record `R`, so it can receive capabilities beyond the
standard five without forking the compiler. (Record *extension* is future work, so
the builder is a fresh literal, not `{ defaultRuntime with … }`.)

Build/run validates the launcher as a typed application: the selected runtime
builder must be forceable with no arguments, and `main` must accept its value and
return `Unit` (**`FAI0007`** otherwise). A least-authority, row-polymorphic `main`
is supported through a generated offset-evidence adapter. Scheduler-requiring
effects in either the runtime initializer or the instantiated `main` start the
scheduler before the runtime initializer runs.

A **user** `foreign` (one outside `std/`) uses a **marshalled** native ABI rather
than the raw value ABI the built-in hosts use, so a plain C function is callable:
`Int`/`Bool` ↔ `int64_t`, `Float` ↔ `double`, a `String` argument ↔ a borrowed
`(const char* ptr, int64_t len)` pair, a `String` result ↔ a `const char*`
returned with its length through a trailing `int64_t* out_len` (copied into a Fai
`String` before releasing arguments; the pointer may borrow an input buffer, and
any other returned buffer stays foreign-owned), and `Unit` is the empty value. A foreign
signature outside that subset is **`FAI5003`**. A program's native libraries and
object files are declared in an optional **`fai.toml`** (`[native]`:
`library-dirs`/`libraries`/`objects`) at the workspace root: `fai build` links
them (AOT) and `fai run` `dlopen`s the shared libraries (JIT). See `docs/CLI.md`.

Foreign functions are first-class values and may be partially applied. Their
retained entries use the fully expanded declared argument/result types, including
signature aliases, so direct and first-class calls share the native ABI.

Every language-surface change must update the docs — `AGENTS.md`, `docs/MEMORY.md`,
and **`llms.txt`** (the agent-facing language guide) — and add tests (parser
snapshot, type golden, and/or e2e) in the same change.

## 12. Definition of Done / CI

Socket I/O attempts hold their direction's readiness lock through a failed
nonblocking probe and waiter registration, then release it before parking.
A `WouldBlock` probe invalidates any readiness delivered before that attempt;
discarding that stale latch avoids an immediate redundant retry. New readiness
cannot acquire the lock until the waiter is registered. Successful probes and
other errors preserve the latch, and cancellation removes its own registration.
The first socket waiter fits inline. Concurrent waiters on the same direction
queue behind it and wake on the same edge. Each operation unregisters by its
live task identity before the coroutine can start its next wait.
TCP reads up to 4 KiB use bounded coroutine-stack scratch storage. The stack
remains owned across suspension; only an independent Bytes value is returned.
Larger TCP reads own their final byte buffer during suspension, publishing only
the initialized prefix and compacting reads below one quarter of its capacity.
`Net.sendMany` writes ordered chunks in bounded vectors (up to 128 nonempty
buffers on Linux, 16 elsewhere), retaining their owners through partial writes.
Managed plain-HTTP buffered responses use it after the
body has completed. Custom Net instances supply the new method, optionally by
concatenating chunks and forwarding to their existing send operation.
Unix vectored sends suppress SIGPIPE per operation. A disconnected peer returns
an ordinary error under default or custom signal handling; the runtime does not
change the process-wide signal disposition.
When the scheduler has one worker at reactor initialization, that worker polls
network readiness and timers while idle. Off-thread scheduling wakes the poll;
multi-worker execution retains the dedicated reactor thread.
The sole worker rechecks runnable work after observing the poll driver, under
the same idle lock that orders external submissions before their wake check.
The lock is released before polling. A task queued before reactor startup
cannot be stranded by the transition from a condition variable to I/O polling.
The single worker also polls nonblocking after bounded task batches, so a queue
that stays runnable cannot starve ready sockets or expired timers.
When a task writes to TCP and starts a read on that connection in one turn,
a busy sole worker may first run other ready tasks. The hint expires on a read
or a task switch. Such handoffs check readiness after at most sixteen consecutive
resumes; other tasks keep the usual 64-resume poll budget.
Successful scheduled TCP, vectored TCP and UDP sends share one permanent
`Ok ()` value. Inline execution keeps the ordinary owned result layout.
Concurrent operations cannot consume the notification in that interval. Network
and reactor tests have bounded CI timeouts so a stalled wait fails promptly.

Rust CI tests use the optimized Cargo `ci` profile without debug symbols,
retaining debug assertions, overflow checks, runtime counters and leak guards.
The compiler matrix prepares a verified compiler on each host. `scripts/ci_tests.py`
runs native tests, the compiler suite, execution checks and integration fixtures
in parallel. The launcher smoke test uses Cargo's integration-test executable,
and the optimized runtime regression runs alongside the native suite.
Each group keeps its command order and failures. The exact
compiler, pinned producer and native build tools have separate cache keys.
Native nextest archives also have their own key, including Rust test sources,
fixtures, tool versions, policies and absolute paths. Every selected test runs
against the current compiler on a cache hit. Linux lists the full and narrowed
archives independently and repeats both coverage checks. Release verification
rebuilds the tests.
`package-dev` remains a distinct, explicitly selectable local-development bundle.
macOS/Windows derive narrower Cargo build targets from the same `cross-os`
nextest policy and Cargo metadata. Linux builds the native default members and
checks that full and narrowed selectors yield identical cross-platform test
identities; unknown selector forms and missing targets fail closed.
The separate release-mode task-migration regression
still checks the fully optimized runtime. The shared Rust cache action uses a
populated-cache namespace and reports compiled artifacts, not just key hits;
the package workflow never restores or publishes Rust dependency caches.

Automatic CI retains the four branch-protection-required checks: `fmt + clippy`,
`unit + e2e tests (linux)`, and platform tests on macOS and Windows. The optional
Miri/property jobs are disabled; Benchmarks, Fuzz, and deep properties are disabled
workflows with manual-only triggers. The Editors workflow remains a manual entry
point, while required CI runs the same VS Code checks automatically. Run affected
property tests locally when changing their implementation or invariants.

Native PR stacks targeting `main` run lint and the affected Linux suites on
each layer. On confirmed intermediate layers, the two protected platform
jobs validate selection on Ubuntu and the separate package workflow uses
Linux. The lowest unmerged PR and the top run all selected platforms.
The top and full reruns of higher PRs include the changes since `main` as
well as the immediate layer. The changelog check always covers the layer.
Push and release checks keep their ordinary coverage.

Changes confined to `editors/vscode/` run Node-based type checking, grammar tests
against `samples/`, and VSIX packaging under the required `fmt + clippy` check,
without preparing the compiler or running Rust. Full compiler/infrastructure
changes also run these checks so syntax and sample edits cannot silently drift
from the editor. Mixed editor/package/reporting changes retain each relevant
lane. The other required check names remain present and validate the selection;
missing or inconsistent editor outputs fail rather than skipping the editor gate.

Explicit release/installer, performance-orchestration, and JUnit-renderer files
have independent Python-tooling lanes. They run their selected unit tests without
the Rust workspace suite; release tooling additionally validates installer
archives and round-trips the cached compiler through release archive formats and
relocated JIT/AOT checks. Compiler bootstrap, CI selectors/runners, build inputs,
workflows and unknown scripts retain full validation. Mixed changes keep all
selected lanes. Docs-only required-check wrappers use Ubuntu rather than waiting
for native macOS/Windows hosts; checks requiring those hosts retain them.

The repository router calls `.github/workflows/packages.yml` for changes to
`packages/` or that workflow. The package workspace owns its fixtures, scripts
and release pin (`packages/ci/compiler.json`). Run `python3 packages/ci/install.py
/path/to/new/installation` and add its `bin/` to PATH to reproduce CI locally.
The package matrix verifies release downloads on every restore and has no source
build fallback. The compiler matrix skips package work, including for release
qualification. Mixed edits run both independently. The protected `fmt + clippy`
check requires successful lint and any selected package workflow.
Library changes propagate through normal
dependencies; development edges select only the consuming root's checks, not its
production consumers. Declared test roots and executable entries remain local
to their owning package. Integration-only `ci.json` edits run the owner's
integrations without contract checks. Root and package documentation—including
`README.md`, `AGENTS.md`, `llms.txt` and `llm.txt`—gets lightweight validation,
with no compiler preparation or general build. Mixed code/documentation changes
retain every check selected by the code. Ambiguous source ownership remains
conservative. **Declare ordinary Fai integrations in the
owning package's `ci.json`** (`integrations`: entrypoint, arguments, environment,
output expectations; optional commit-pinned `fixtures`). The generic
`packages/ci/integrations.py` runs JIT/AOT on the installed compiler. Adding
a package integration must not require a package-specific GitHub action or a
shared-workflow edit. Package runner, selector, workflow and pin changes test
the entire package workspace. See `docs/DEVELOPMENT.md`
for the schema and local command. Protected check names remain the same across
lanes; the job summary identifies which Rust steps were selected or skipped.
The selector reports native package checks separately from integrations;
required jobs reject missing or inconsistent selections.
Changes to `packages/fai.toml` or `packages/fai.lock` select changed workspace
members, affected override consumers, and roots whose platform lock graphs or
referenced source records changed, plus their dependents. Registering an isolated
new package does not retest unrelated packages. Global configuration, unsupported
metadata, and unscoped external overrides conservatively select all packages.
Before native package checks, the prepared
compiler validates every declared root/platform graph with `fai resolve --locked`;
stale or malformed metadata fails without repair. Empty package selections still
validate workspace metadata. Ordinary package edits retain dependency-aware
selection, and mixed compiler/infrastructure edits retain the full Rust checks.
Presentation-only diffs under `scripts/performance_report/` run Python syntax and
the two renderer fixtures, with no compiler build. Mixed package/presentation
diffs run both relevant lanes. Compiler/runtime/std/infrastructure or unknown
changes retain the full checks;
root documentation-only changes receive lightweight validation. Each comparison
uses both dependency catalogs, including renames and deletions.
Failed selection fails the required gates. `docs/DEVELOPMENT.md` documents the
bundle cache, native local workflow, and CI rules.
Required jobs honor workflow cancellation while still running after selection
failure, so a superseded PR revision cannot hold the next run's concurrency slot.

A change is done when:

- Compiler, runtime, tooling, and embedded standard-library changes include a
  reviewed `changelog.md` entry. Source-package-only changes under `packages/`
  are excluded; mixed changes still follow this rule.

1. `cargo build` is clean and `cargo clippy --all-targets -- -D warnings` passes.
2. `cargo fmt --all -- --check` passes (Rust side).
3. The tests pass, including golden/snapshot and e2e tests. **Do not run the whole
   `cargo test` workspace suite locally as a finalization gate — it is too slow
   (the AOT/native, algorithms, daemon, and LSP e2e suites alone take many
   minutes).** Locally, run only the **affected** crates and integration targets
   (e.g. `cargo test -p fai-installer`, `fai test -C compiler tests/ReferenceCountTests.fai`) plus any
   suite a change plausibly touches; the **full suite is CI's job** (the
   `.github/workflows/` gates run it). Prefer fast, targeted feedback over a local
   full run.
4. New behavior has tests at the appropriate levels (see §13); new diagnostics
   have codes + catalog entries.
5. Any surface-language **or standard-library** change is reflected in `AGENTS.md`,
   `docs/MEMORY.md` (decisions), the `samples/` directory, and **`llms.txt`**.
   **Always update `llms.txt`** (the agent-facing language guide) when a language
   feature or a standard-library module/API is added, removed, or changed — its
   §10 usage prose and §13 standard-library reference must stay in sync with the
   real surface, or agents reading it will write against a stale API.
6. Self-hosted check: every `.fai` file in `samples/` is verified by the test
   suite (parsed/formatted, and typechecked/run where applicable) so the docs
   cannot drift from the implementation.

## 13. Testing standards

Fai is a compiler: correctness *is* the product, so **test coverage is a
first-class deliverable, not an afterthought.** Aim for coverage that is both
**wide** (every construct, on every path) and **deep** (edge cases, error
recovery, and exact locations — not just happy paths). When in doubt, write the
test; under-testing a phase is a defect, not a shortcut.

- **Enumerate and test every edge case, every time.** Before a phase is "done",
  list its boundary conditions and write a test for each — empty and maximal
  inputs, off-by-one boundaries, deep nesting, adjacency without whitespace, and
  especially **interactions between sub-components** (e.g. comment markers inside
  strings, brackets that span block boundaries, multibyte text shifting offsets).
  Edge cases are where compiler bugs hide; hunting them down is part of the work,
  not an optional extra. A construct is not covered until its weird inputs are.
- **Test every phase at its own level.** Each phase crate (`fai-syntax`,
  `fai-resolve`, `fai-types`, `fai-core`, `fai-rc`, `fai-codegen`, …) carries
  fast unit tests for its logic plus golden/snapshot tests (`insta`) for its
  observable output (tokens, parse trees, diagnostics, formatted text, types,
  lowered IR). Cross-cutting end-to-end and incremental tests live in
  `fai-tests`.
- **One case per `#[test]`; avoid table-driven loops.** Don't iterate a literal
  table of cases inside a single test — the first failing case aborts the rest,
  and the panic doesn't say which case failed. Write one focused `#[test]` per
  case instead, factoring the shared assertion into a `#[track_caller]` helper
  they each call (see `fai-rc/src/cases.rs`). This isolates and names failures
  and lets the cases run in parallel. Two exceptions: generative **property
  tests** (`proptest`) are the right tool when a law holds across *all* inputs;
  and when the "cases" are really sub-parts of one logical fact (e.g. every field
  of a single inferred record), assert the whole structure in one comparison
  rather than looping over its pieces.
- **Separate executable documentation from test suites.** Keep `example` and
  `forall` beside library implementations. Dedicated Fai test sources use an
  explicitly typed private `tests` root, `Test.test` for concrete scenarios and
  `Test.property` with an explicit `Arbitrary` for generative laws. Defer work
  into each case; do not evaluate a table of Boolean results during discovery.
  Preserve independent native/oracle, executable-backend and terminal checks
  where those boundaries are the behavior under test.
- **Cover the whole matrix for each construct.** For every surface form, test:
  valid inputs; **malformed inputs** (which must yield a `Diagnostic`, never a
  panic or hang); error **recovery** (one run reports *many* diagnostics, and a
  single mistake never hides the rest); and edge cases — empty input, boundary
  values, deep nesting, large inputs, and **UTF-8 / multibyte** content with
  correct byte offsets.
- **Assert locations, not just outcomes.** Diagnostics are an API: assert the
  **code, the span (byte offsets), and the message** wherever the message is
  stable. Tokens, AST/IR nodes, and diagnostics all carry spans — test that those
  spans are *exact*, since everything downstream relies on them.
- **Negative tests matter as much as positive ones.** A compiler is judged by its
  behavior on wrong programs; exercise the failure paths deliberately and pin the
  recovery behavior.
- **Reach for property-based tests whenever an invariant exists.** Prefer
  generative property tests (`proptest`) over hand-picked examples for any law
  that should hold across *all* inputs, and add them as often as the property
  allows — generated, shrunk cases routinely find the edge cases examples miss.
  Typical invariants: the front end is **total** (never panics or hangs and
  always terminates) on arbitrary input; token/AST ranges stay in bounds and on
  `char` boundaries; layout preserves the significant tokens and balances its
  blocks; `fmt` idempotence and the `parse → print → parse` / `lex → render`
  round-trips; reference-count balance. Also run the language's own
  `example`/`forall` contracts over `samples/`.
- **Put property tests in a `proptest`-named home.** Property tests have
  their own optional lane (currently disabled in automatic CI), selected purely
  by name: a property test must live in a module whose path contains `proptest`
  (e.g. `mod proptests`) or `prop_test` (e.g. `mod prop_tests`), or in a dedicated
  `properties` / `proptest` test binary. The `unit` and `proptest` nextest
  profiles (`.config/nextest.toml`) are exact complements, and
  `scripts/check-nextest-partition.sh` (a CI gate) fails the build if the two
  lanes ever stop summing to the whole suite — so a property test dropped into a
  plain `mod tests` will trip the guard. Keep new `proptest!` blocks (and
  `TestRunner` tests) inside such a module.
- **Incrementality is tested, not assumed.** Whenever a query is added or changed,
  cover it with the incremental-vs-clean **verifier** and an edit-churn
  (early-cutoff) test.
- **Preserve Perceus space behavior.** Ownership/reuse changes must keep bounded
  auxiliary memory for fixed-size state and fixed concurrency as iteration counts
  increase. Run `perceus_space` and `perceus_storage` alongside affected reuse
  tests: they check peak live objects and bytes, retained slabs and mappings,
  allocation reuse, buffer copies, and complete release with debug counters.
  Runtime-owned storage must remain bounded even after values die; large buffers
  keep prompt final-drop release. These counters exclude OS page rounding and the
  host allocator's own arenas, so measure process RSS separately too.
- **Every bug fix ships with a regression test** that fails before the fix and
  passes after.
- **Tests are deterministic and reviewed.** No reliance on `HashMap` iteration
  order, wall-clock, or environment; review every snapshot diff by hand — never
  blanket-accept generated snapshots.
- **Keep the inner loop fast.** Prefer in-process tests (e.g. `fai_cli::run` with
  captured buffers, pure-function phase entry points) over spawning processes, so
  the suite stays quick enough to run constantly.

A change is not done until its tests make both the new behavior **and its failure
modes** hard to break unknowingly.
