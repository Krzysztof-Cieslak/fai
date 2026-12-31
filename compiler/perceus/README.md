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
[ForwardingLifetimeTests](tests/ForwardingLifetimeTests.fai) checks that a
closure's incoming record stays live through a borrowing helper. A separate
call during closure construction has its own lifetime. The byte reader tests
also check the converse: reading a field must still release an unrelated
last-use owner before the next callback.

The [cost tests](tests/PerceusTests.fai) start a fresh [workload](measure/Main.fai)
for each input. Allocation accounting starts after argument decoding and
stops before printing the answer. The same workload must compute the right
value **and** meet its storage bound. For example, mapping 50 elements
returns 1,325 and allocates 50 cells including the input. Keeping the
original for a second sum returns 2,600 and allocates 100 cells.
Matching two small optional integers needs no temporary cells, even when
the first result is absent. The order tests record both initializers
before the selected arm and ensure that later patterns reuse the results.
[CollectionReadTests](tests/CollectionReadTests.fai) compares direct and bound
hash enumerations against the cost of building the same table. Repeated folds
retain both tables, then update the dictionary in place. Shared enumerations
still pay for their list links and dictionary pairs. Updates to the table
used as a seed and to array-valued entries must keep their original buffers.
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
