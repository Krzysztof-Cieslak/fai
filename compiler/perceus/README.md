# Native ownership tests

These are named Fai tests of programs built with **one** compiler. Use an
[assertion-enabled installation](../../docs/DEVELOPMENT.md#building-the-self-hosted-compiler).
The SDK must support allocation accounting. Run from the repository root:

```sh
kit=/absolute/path/to/installation
mkdir -p target
"$kit/bin/fai" --no-local --frozen -C compiler/perceus build --bin measure --out "$PWD/target/measure"
FAI_PERCEUS_PROGRAM="$PWD/target/measure" "$kit/bin/fai" --no-daemon --no-local --frozen -C compiler/perceus test --deny-focused
```

Rebuild `measure` after changing the workloads or the compiler that emits
them. Use an absolute path to the tested executable. `--no-daemon` on the
second command ensures that each run sees the requested path. A missing
executable, malformed counter row, child failure or timeout fails the test.
Use `--match "mapping fifty unique"` to select one case.

The [lifetime tests](tests/LifetimeTests.fai) also run on their own:

```sh
"$kit/bin/fai" --no-local --frozen -C compiler/perceus test --deny-focused tests/LifetimeTests.fai
```

Each test observes the existence of a file inside its own temporary
directory. The file belongs to an `Io.Temporary` whose last reference
removes it. Checks before and after a call, overwrite, branch or channel
transfer independently detect a premature release and a retained owner.

[PullSourceTests](tests/PullSourceTests.fai) counts all fresh cells and
requested bytes for a resumable calculation, a range consumed through
`Stream.uncons`, and a filter/map/fold pipeline. The bounds include the
replacement states, result wrappers and any lost reuse. A second traversal
retains an infinite source while consuming two finite prefixes. An array of
32,768 first-class projections must still share one environment.
`LifetimeTests` checks last use in a supplied partial application, a
captured action across cancellation and the release of an abandoned tail.
`OrderTests` checks repeated calls, rejection order and failure after a prefix.

In a private map, the second callback can see that the first payload
has already been released. With a retained input the same payload must
remain live. [OrderTests](tests/OrderTests.fai) records the order of
effects through a FIFO channel, including construction of a callback
before its source and execution of strict producers before a fold.
Ordered list folds check an item's release inside a callback, a borrowed
reader's sibling file, a replaced seed and a suspended final callback.
The `floatingFold` workload repeatedly sums one 32-element integer list
into a Float. Only the original links allocate. `replacingFold` and
`retainedFold` check zero and one array copy respectively across all passes.
`linearFold` and `pairFold` keep one accumulator pair across straight-line
and branching updates. `forwardFold` and `captureFold` check that generic
numeric seeds and captured products are boxed at most once per traversal.
`localFold` and `wordFold` check private records and repeated integer slots
within a single step.
Callback tests observe an owner across a channel wait, through an escaping
partial, and inside the suffix of an over-application. That suffix must see
the original file during a retained call and its removal on the last call.
The nested reader cases observe a file through a sibling path. They check
the release point on a final projection, during a suspended or cancelled
call, and when a closure takes an independent reference to the file.
The array accessor cases check the same boundary across a direct call and
send one selected field through a channel before releasing the array.
[ForwardingLifetimeTests](tests/ForwardingLifetimeTests.fai) checks that a
closure's incoming record stays live through a borrowing helper. A separate
call during closure construction has its own lifetime. The byte reader tests
also check the converse: reading a field must still release an unrelated
last-use owner before the next callback.
The reading tests keep a file inside a parameterized union, directly
and through a closure, until the last tag test. A separate pair of cases
checks that projecting a reading still releases its sibling file before
the next effect, including inside a `Result.map` callback.

The [cost tests](tests/PerceusTests.fai) start a fresh [workload](measure/Main.fai)
for each input. Allocation accounting starts after argument decoding and
stops before printing the answer. The same workload must compute the right
value **and** meet its storage bound. For example, mapping 50 elements
returns 1,325 and allocates 50 cells including the input. Keeping the
original for a second sum returns 2,600 and allocates 100 cells.
Matching two small optional integers needs no temporary cells, even when
the first result is absent. The order tests record both initializers
before the selected arm and ensure that later patterns reuse the results.
`checkedReadings` checks a single retained `Reading Int` across calls
to another module. Each eighth call fails. Both 9 and 4,097 calls need
just the original 16-byte reading. The private `no-parameterized-results`
control restores one outer `Result` cell per call.
`storedReadings` deliberately stores the result in a singleton array. A
choice between the local result and the array element must reuse that
same cell. Each iteration allocates the array and one `Result` cell.
`checkedChanges` checks both fields of a retained `Change Int Int` across
the module boundary. Its only allocation is the original 24-byte change.
`parsedChanges` stores each result of a Float conversion in a singleton
array. The live result needs one wrapper, including when the conversion
is skipped. Its input choice adds no temporary wrapper.
`ownedCounts` updates a single dictionary entry through a `Result` return
using just the original 48-byte node. `sharedCounts` keeps a snapshot and
needs exactly one more node. The lifetime suite checks the opposite case:
a file stored inside a change or used as a hash key must survive until the
last observation of the result tag.
[CollectionReadTests](tests/CollectionReadTests.fai) compares direct and bound
hash enumerations against the cost of building the same table. Repeated folds
retain both tables, then update the dictionary in place. Shared enumerations
still pay for their list links and dictionary pairs. Updates to the table
used as a seed and to array-valued entries must keep their original buffers.
The `generatedUnits` case compares a singleton draw with a large `Test.list`
draw. A small unchanged element seed isolates the list links: each additional
item costs one compact cell, including the final reversal.
`emptyDraws` bounds the cost of 1,024 zero-size trials through `Test.checkForall`.
`generatedString` limits buffer copies and total requested bytes for a
44,694-character draw, including the seed and character temporaries.
`heldStrings` checks the live size of 2,048 completed draws kept together.
[RebuildTests](tests/RebuildTests.fai) also checks that a descending
insertion order needs exactly one fresh `Dict` or `Set` node per entry.
[OrderedUpdateTests](tests/OrderedUpdateTests.fai) checks that enumerating
the difference of equal, identically built sets needs only the input nodes.
Repeated reads with one surviving key allocate one result link per pass,
keep peak storage bounded and leave both inputs available for reuse.
[MapOwnerTests](tests/MapOwnerTests.fai) exercises arbitrary 64-bit words
and Float bit patterns, independently shared elements, in-place layout
changes and partial applications. [TextSpaceTests](tests/TextSpaceTests.fai)
checks growth, decimal appends, split views and multibyte slice boundaries.
[ValuePathTests](tests/ValuePathTests.fai) compares literal searches with a
byte-by-byte reference and checks grouped appends and record updates with
aliases, growth and full-width integers.

[FixedSpaceTests](tests/FixedSpaceTests.fai) uses short and long runs of the
same loop. It checks a closed-form answer and accounts for the initial state
separately. For instance, mapping 16 four-Float records 4,097 times allocates
the original array plus 16 records, including the odd final iteration.
Repeated calls through a captured closure or a nested field keep their
initial storage for a million iterations. Repeated comparisons over a
mixed-width list keep just the four links and three original integer boxes.
Searching a three-node tree with full-width values reuses the original
boxes on hits and releases every returned reference.
Each retained use of an array prefix requires a copy; its last application
must update in place.
`weightedDown` evaluates a million pending integer multiplications and
additions without allocating. `retainedScores` repeatedly processes the
same 32 links; `no-affine-recursion` restores the cost of saving each head
across the recursive call. Full-width chunk coefficients are checked
against an independent right fold with the original input retained.
In a list fold where the saved argument also supplies the initial array,
the first edit must copy and each later edit can reuse its result.
Separate folds check that a generic callback can keep its original numeric
boxes and that a concrete Float callback needs none in the loop.
An immediately completed pipe can return an integer and its state without
reconstructing a tuple. The lifetime tests also pipe a temporary through
each position of a borrowing function and check that the file has already
gone at the next filesystem operation.
[BufferSpaceTests](tests/BufferSpaceTests.fai) exercises defensive copies,
boxed builder elements, byte growth, slice lifetimes and mixed size classes.
Its rolling window of four `Headers` values uses the public constructor.
Two traversals of each dense range share one source buffer. Both below and
above 2 MiB, peak backing growth must equal one array plus its alignment prefix.
[IntegerBufferTests](tests/IntegerBufferTests.fai) checks materialized
zero-based ranges, nested products and a single-row edit distance against
an independent list implementation. Retaining the initial row requires
exactly one extra copy. Two branches from one source must make two copies
and release the box held by only one of them. Short prefixes exercise
spare capacity across allocation boundaries; a spawned task updates a
published array while the caller retains the original.
The private HTTP request parser and allocator thread-exit behavior have
separate native integration checks.
`readExclusive` and `readSnapshot` in [FieldReaderTests](tests/FieldReaderTests.fai)
read a full-width integer through a direct accessor before overwriting the
slot. They require zero and one buffer copy respectively. `readTiny` keeps
one character from a large array across a second reservation; its live peak
must fit a single array and the small values.

[RuntimeStats](tests/RuntimeStats.fai) requires a single complete
`fai-object-storage-v1` report. It checks that live objects and bytes return
to their baseline and subtracts that baseline from the peak live counts.
Allocation volume, peak live storage and retained allocator backing answer
different questions. Replacing 12,000 large buffers allocates more bytes in
total than replacing twelve. Both executions must have just one live buffer,
the same peak backing growth and no remaining mapped buffer. These counters
exclude process RSS, host allocations and OS page rounding.

CI runs the Fai assertions using the compiler and adapter it already
built. The normal [compiler tests](../tests/) exercise optimization decisions
and ownership graphs in memory, so edits to those tests need no workload
build.

The [allocation controls](../../bootstrap/README.md#choosing-an-optimization-test)
run in Linux CI. They verify that the named assertions fail for the intended
reason when rebuilding the same sources with an optimization disabled.

## Branching histories

[HistoryTests](tests/HistoryTests.fai) generates at most 64 edits, with at
most three two-parent operations to bound repeated self-concatenation.
Version zero is the input. Step `i` (starting at one) can use any earlier
version. The histories follow one path, choose random parents, repeatedly
split halfway along a path, or give one late version many children.
[SequenceHistoryTests](tests/SequenceHistoryTests.fai) checks each result
against a different representation, then reads **all** versions again.
Failures include the trial seed, size and a Fai list of steps. Paste the
list at the call to `HistoryTests.check` to replay it directly. Shrinking
can prune descendants, contract an edit onto its parent, or simplify an
input. Both references of a merge are renumbered together.

The [native cases](tests/BranchingTests.fai) run without that oracle. Use
the same `measure` binary as above. Its arguments are `workload:policy:width`
and a count of edits after building the input. For example:

```sh
FAI_REPORT_ALLOCATIONS=1 target/measure deque:fork:4092 64
FAI_REPORT_ALLOCATIONS=1 target/measure deque:keep:4092 64
FAI_REPORT_ALLOCATIONS=1 target/measure array:recover:4096 256
```

| Policy | Parent and lifetime |
|---|---|
| `linear` | Transfer the current version to the next edit. |
| `fork` | Edit the original each time, consume each result and finally read the original. |
| `recover` | As above, then perform **one additional edit** on the last use of the original. |
| `keep` | Retain all children of the original, then read every version. |
| `chain`, `random`, `split` | Retain the entire path, random history (seed 42) or repeated midpoint splits. |

The window includes the initial value, edits, observations and final
releases. Count zero measures just setup and observation. The retained
cases prepare their parent indices outside the window and keep them alive
across it. The one array of roots inside costs `32 + 8 × (count + 1)` bytes.
Both dimensions are limited to 65,536, with positive width. Retained
histories require `count × (width + count) ≤ 4,194,304`.

`list` repaints up to eight links and shares the remaining suffix. `array`
writes the first slot. Each shared write copies a complete buffer. Both
can reuse the original storage on the final exclusive edit. `deque` pushes
at the back; `reversed` pushes at the logical front after reversal. From
`4 × (2ʰ − 1)` items built at the back, the next push carries through `h`
levels. Each changed level of a shared path needs a parent, digit and
pair, plus a terminal singleton and a queue wrapper for the entire push.
The exclusive push needs just one new cell. `removed` pops at the opposite
end, borrowing from the middle `h − 1` times. `rebuild` deliberately
round-trips the deque through a list and must exceed the same path budget.

### Checking work independently of storage

On Linux with Valgrind, run the optional [work checks](../../scripts/perceus_work.py)
on an unstripped `measure` binary. A counter-free release kit is suitable.

```sh
python3 -B scripts/perceus_work.py target/measure
```

The script prints JSON lines. Callgrind counts actual entries into the
standard library's typed bodies, including recursive contexts and excluding
first-class adapters. These checks depend on the named bodies remaining
visible in generated code. Recheck attribution if lowering changes. Keep
profiling separate from elapsed-time and memory measurements.

For `n` successive pushes from empty, the number of items passed to the
next level is `m = max(0, floor((n − 3) / 2))`. The total carry count is
`C(0) = 0`, `C(n) = m + C(m) < n` for positive `n`. After building `n`
items, another `b` pushes cost `C(n + b) − C(n)` carries on one path.
At a full boundary, `b` independent children each cross the same `h`
levels, even if each child dies immediately. A saved cell can supply
storage on an exclusive path; it cannot eliminate work on future siblings.

### Shared tree paths

[TreeHistoryTests](tests/TreeHistoryTests.fai) compares vectors with lists,
heaps with multisets and ordered maps and sets with distinct entries.
Popping any least-priority pair is valid, including one of several equal
pairs. A merge may use two versions with a shared ancestor, or one version
twice. [TreeBranchTests](tests/TreeBranchTests.fai) checks native costs:

| Workload | Guarantee |
|---|---|
| `vector` | Replacing the last slot copies one array per shared level. It copies no arrays on the final exclusive edit. |
| `extend` | Pushing past a full root shares the old root and adds a new root and one path. |
| `heap` | Merging a singleton whose key exceeds every other key visits the right spine. Rank `r` requires at least `2ʳ − 1` entries. |
| `related` | Merging heaps of ranks `a` and `b` compares at most `a + b − 1` pairs of nonempty roots. The second heap remains shared. |
| `dict` | Replacing the minimum key's value copies at most a search path, with no rotations. |
| `set` | A new minimum can rebalance the path. After release only the new entry needs storage. |
| `removeMiddle` | The middle key of a descending `2ᵏ − 2` build exercises minimum promotion. The last exclusive removal needs no fresh nodes. |

The optional profiles count vector levels and heap comparisons. For ordered
updates they distinguish entries into balancing or promotion helpers from
iterations of the loops inside those helpers. A separate zero-edit run
accounts for input construction.

### Hash table growth

[HashHistoryTests](tests/HashHistoryTests.fai) uses the same independent
models as the ordered tables, sorting the enumerated items first. It also
checks every lookup after deleting keys in a probe chain that wraps from
bucket seven to bucket zero. [HashBranchTests](tests/HashBranchTests.fai)
checks live storage, defensive copies and reuse on the final edit.

`hashDict` and `hashSet` insert distinct absent keys. At 95 entries in
128 buckets, a shared insertion copies the current buffer. At 96 entries
it places the existing entries into a new reservation of 512 or 256 slots
respectively. The latter records **zero** array copies. The number of
existing entries placed and the bytes allocated expose the work that
this counter misses. The next 64 sequential inserts need just one growth;
64 children of the 96-entry version can repeat that growth 64 times.

At the same boundary, `overwrite` and `duplicate` exercise `insert` with
an existing key. The current implementation tests the load before probing.
`update` writes the same dictionary value with `HashDict.updateOr`, which
finds the hit first and avoids growth. The profiles report these paths
separately. For `shiftDict` and `shiftSet` use width six. Every first-key
removal tests five displaced slots and copies at most one shared buffer.
