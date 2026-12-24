# Private native instruction protocol

`fai-clif-adapter BATCH.json OUTPUT.o` accepts a trusted compiler batch.
`fai-clif-adapter --many IN1 OUT1 IN2 OUT2 ...` accepts 1–32 independent
input/output pairs, each producing a separate object. Output paths must be
distinct and disjoint from the input paths. Workers process independent
units in parallel, each with its own symbol and validation context.
Successful results are newline-delimited JSON
in input order. A failed invocation returns just one error with the lowest
failing zero-based batch index in its message. Discard all outputs in
the temporary work directory on failure. Version 1 accepts the native
host's exact triple from the [release target list](../scripts/release-targets.json).
The only Fai crate linked into the adapter is the
native runtime. Fai decides representations, ownership, direct versus
indirect calls, symbols, static bytes and relocations. Cranelift selects and
encodes machine instructions. Treat the input as native code: validation checks
structure and types and cannot establish memory safety.

```json
{
  "version": 1,
  "target": "x86_64-unknown-linux-gnu",
  "settings": {"optLevel": "speed", "pic": true},
  "imports": [],
  "dataImports": [],
  "data": [],
  "functions": [{
    "signature": {"name": "add_one", "params": ["i64"], "returns": ["i64"]},
    "export": true,
    "slots": [],
    "blocks": [{
      "params": ["i64"],
      "ops": [{"const": ["i64", 1]}, {"bin": ["add", 0, 1]}],
      "exit": {"return": [2]}
    }]
  }]
}
```

Each block numbers its own SSA values from zero, starting with its parameters.
An operation appends its results in order. Stores and void calls append none.
All inputs must already exist in the current block. The first block's parameters
match the function signature. Edges use `[blockIndex, [valueIndices...]]` and
must match the target parameters. The entry cannot be a branch target; use a
separate loop header. Every block must be reachable from the entry.

| Operation | Payload |
|---|---|
| `const` | `[type, signedInteger]`; `f64` interprets the integer as raw bits |
| `"cold"` | No results. A layout hint allowed only at the start of a non-entry block. |
| `bin` | `[operation, left, right]`; `add sub mul div` for equal numeric types; integers also allow `rem and or xor shl shr ushr eq ne lt le gt ge ult`. Comparisons return `i8`. `ult` is unsigned; `lt le gt ge`, division, remainder and `shr` are signed. |
| `imm` | `[operation, i64Value, signedLiteral]` for `add and or xor shl shr ushr eq ne lt le gt ge`; shifts require 0–63. |
| `select` | `[i8Condition, i64IfTrue, i64IfFalse]` |
| `addOverflow`, `subOverflow` | `[left, right]`; two `i64` inputs, producing an `i64` result followed by the `i8` signed overflow flag |
| `load` | `[type, pointer, signedByteOffset]` |
| `readonly` | `[pointer, signedByteOffset]` for a proven invariant `i64` load |
| `loadByte` | `[pointer, signedByteOffset]`; unsigned byte extended to `i64` |
| `atomicLoad` | Aligned `i64` pointer; reads one atomic word, including shared RC/header metadata |
| `extendByte` | `i8` value index; zero-extend to `i64` |
| `signedToFloat` | Signed `i64` value index; convert to `f64` |
| `truncateSigned` | `f64` value index; saturating truncation to `i64` |
| `squareRoot` | `f64` value index; returns `f64` |
| `store` | `[value, pointer, signedByteOffset]` |
| `storeInBounds` | Same payload as `store`. The producer proves the entire write is within live writable storage. |
| `stackStore` | `[value, slotIndex, byteOffset]`; an aligned `i64` or `f64` store wholly inside the declared slot |
| `stack` | Stack slot index, returning its `i64` address |
| `address` | Function or data symbol name |
| `call` | `[functionName, [arguments...]]` |
| `indirect` | `[pointer, [parameterTypes...], [returnTypes...], [arguments...]]` |
| `bitcast` | `[type, value]` for `i64` ↔ `f64` |

Terminators are `{"return":[values...]}`, `{"jump":edge}`,
`{"branch":[condition,yesEdge,noEdge]}` (an `i8` condition), or `"trap"`.
Pointers are `i64`. Stack slot sizes are positive byte counts, with eight-byte
alignment and at most 1 MiB in total. Signatures use `i8`, `i16`, `i32`, `i64` and
`f64` with at most 256 arguments. Ordinary indirect calls return at most
two values (one on Windows x86-64). For direct calls, ARM64 uses the default
convention for up to eight `i64` or eight `f64` results. On x86-64 the
compiler sets `tail: true` for groups wider than two results (one on Windows),
up to eight of either type. This selects Cranelift's private `Tail` convention.
On ARM64 `Tail` reserves `x0` and `x1`, so the adapter rejects a seventh
integer result under that convention. Imports and definitions must agree.
The JIT requires a definition in the same image for a `Tail` entry or
one returning more than two values.
Version 1 supports `speed` and `none` optimization and
64-byte minimum function alignment. Object requests require `pic: true`
except for Windows ARM64, which requires `pic: false`. ARM64 COFF uses
loader-relocated `ADDR64` slots for local and imported symbol addresses.
Darwin hosts emit the macOS platform number in Mach-O `LC_BUILD_VERSION`.

`imports` contains function signatures; `dataImports` holds data names.
Each data definition supplies `name`, `export`, `writable`, `align` (power
of two up to 4096), nonempty `bytes` and `relocations`. Each relocation is
`[byteOffset, symbolName]` at a distinct, aligned, in-bounds eight-byte slot.
Only ASCII letters, digits and underscores are allowed in symbol names.

The adapter accepts up to 64 MiB, validates the complete request, then runs
Cranelift verification for every function. It creates a new object exclusively.
On success, one JSON line includes `version`, `ok`, exported `symbols`,
`objectBytes`, `inputBytes`, `readNs`, `validateNs`, `readAndValidateNs`,
`compileNs` and `writeNs`. The validation interval includes decoding. Failure exits
nonzero with `ok: false` and `error.message`. Where applicable `error.function`,
`error.block` and `error.operation` identify the original instruction; the
terminator index equals the number of operations. Indices start at zero.

`--inspect-ir BATCH.json OUTPUT.o` additionally returns `ir`, a list of
Cranelift function texts in input order. Text is captured after verification,
before legalization. The ordinary object is still emitted. A validation or
compilation failure returns no inspection result.

## JIT worker

The Fai compiler encodes each definition's worker instructions on demand.
The memo depends on its native batch and target. An unchanged batch cuts off
re-encoding, including after a comment edit. Within a single checked revision,
consecutive cases using the same runner share one assembled array of units.
Discovery and execution have distinct runner identities. Each invocation
supplies its own arguments and libraries and runs in a fresh child process.
The assembly cache holds one runner and expires at the end of the request.

The compiler can append `--session-cache` to a worker request for a JSON
image inside its fresh private work directory. After validating the entire
image and checking the requested library policy, the worker may reuse
Cranelift's serialized compilation results from `jit-functions.bin` beside
the image. A discovery request smaller than 1 MiB uses `jit-discovery.bin`
so that listing a small manifest doesn't read the execution cache.
Cranelift keys include the function stencil, target and ISA
settings. Each process binds the current call and data references, links
the module, and starts an independent runtime. The cache holds no program
state, test output, argument list or resolved library addresses.

For images with at least 128 units, the same bounded file can also hold
the verified declarations and data for each unit. Its key covers the
worker executable and the exact bytes of the complete unit, including
the target, settings and every instruction. Each new link checks the
declarations, closure layouts, exports and import compatibility again.
Only a matching unit may reuse block verification. Its machine code key
also covers the resolved colocation of imported symbols and the function's
index. Function and data references use separate ordinals
in the unit's sorted symbol tables. An offset within a function refers to
the current function. Each worker resolves all of them anew. An unsupported
relocation, invalid patch range, missing symbol or inability to read the
worker executable leaves the Cranelift stencil path available.

On a machine-code miss, the worker reads the original instructions even
when the declarations matched. It builds and verifies Cranelift IR and compiles
independent functions in bounded parallel groups. Both paths register
code and relocations in declaration order.
Only a successfully linked image can publish the cache, by temporary file
and replacement. Invalid lengths, truncation and a mismatched SHA-256
checksum discard the entire file. The directory must be trusted: this
checksum detects corruption and supplies no authorization to execute native
code. The cache is limited to 32 MiB and 65,536 entries, with a 2 MiB item
limit. Crossing a total limit starts a new generation. Disabling caching or
losing the file leaves compilation and validation available.

### Repeated named cases

For a named execution with at least 128 units and no shared libraries, the
compiler can write one `jit-suite.json` in its private directory. This is
the ordinary JIT image with empty `arguments` and `libraries`. Each case
then uses the small request below. Both input files have a 64 MiB limit.

```text
--jit-bounded CASE.json PREPARE_MS EXECUTE_MS CLEANUP_MS --shared-image --session-cache
```

`CASE.json` contains `version: 1`, `image` (the lowercase SHA-256 of the
complete `jit-suite.json` bytes) and `arguments` (the current list of strings).
The compiler replaces the suite file when it changes runners and removes it
at the end of selection. The workers run serially in this directory.

On a miss, a worker checks the file digest, rejects saved arguments and
external libraries, validates the image and links it. After successful
linking it may retain one `jit-image.bin` of at most 16 MiB. The key binds
the worker executable and the suite digest. This file contains declarations,
code and data bytes before relocation, and symbolic references in declaration
order. Its checksum covers the key, metadata and bytes. Each hit creates a
fresh module and resolves the current runtime addresses. Unsupported
relocations or a missing, stale or damaged cache leave the original input
available. The preparation deadline covers both paths. Executing a case
still starts a fresh runtime with its own arguments and cancellation channel.
`no-jit-cache` bypasses all three caches.

### Ordinary execution

`fai-clif-adapter --jit IMAGE.json` executes one trusted image in a new
process. Its JSON object has the following fields:

| Field | Meaning |
|---|---|
| `version` | `1` |
| `units` | Nonempty array of the batches above, with `pic: false` and matching settings |
| `entry`, `builder` | Distinct exported data symbols for a unary entry closure and a nullary runtime builder |
| `concurrent` | Whether startup needs the runtime scheduler, including builder effects |
| `arguments` | Strings exposed through `Env.args ()` |
| `libraries` | Optional array of explicitly authorized absolute shared-library paths, in resolution order |

Local symbols are scoped to their own unit. Definitions and imports must
agree on function signatures. The adapter checks both closure headers,
arities, relocations and uniform code signatures before calling into the
runtime. The runtime entry points, linked definitions and explicit libraries
must resolve all references. Library initialization and generated code run
with the worker's native permissions. There is no sandbox.

Standard output and error belong to the program. A rejected image writes a
structured error to standard error and exits unsuccessfully. The parent
supervises the worker, checks its termination, limits combined output to
1 MiB and deletes the image. Test workers end their output with the result
and `\nFAI-TEST:` followed by the result's Unicode scalar length. This
separates arbitrary test output from the result; a missing trailer fails
the test. The 64 MiB input limit applies to a whole JIT image.

The same image supports two supervised invocations:

- `--jit-pure IMAGE.json` validates the image without loading any native
  libraries. External function references receive a non-returning placeholder.
  A discovered suite can contain a deferred foreign call. Attempting to run
  that call during discovery stops the worker.
- `--jit-bounded IMAGE.json PREPARE_MS RUN_MS CLEANUP_MS` starts the execution
  clock after validation, compilation and linking. The entry runs on a
  cancellable scheduler root. Expiry requests cancellation, then allows the
  cleanup interval. Exit 124 indicates that the root returned during cleanup;
  its framed output includes fixture failures. Exit 125 indicates a hard stop
  during preparation or after the grace period. The process owner also sets an
  overall deadline. Each duration is a positive signed 32-bit count in
  milliseconds, except cleanup which can be zero.

Private result rows use `termination` (`"timeout"`, `"crash"` or null)
to distinguish a supervisor outcome from an operation failure. A user's
message about a timeout or crash has no effect on classification.

## Workspace requests

`program --target TRIPLE workspace MODE ADAPTER IDENTITY CACHE WORK CC SDK FLAGS...`
starts a private compiler process. `WORK` must be a fresh path under a private
directory. The host sends `cancel` and requires a successful response with
`cancelled: false` before staging a request. Each `request` line on stdin
selects a complete snapshot described by `WORK/request`. Responses are
one JSON object per line with `schemaVersion: 1`; the host bounds each line
to 128 MiB and treats EOF before a final response as a transport error.

The request file is a sequence of UTF-8 fields separated by NUL. It begins
with `fai-workspace-1`, an operation and an entry key (empty except for
`build` or `image`). The following records have fixed field counts. `end`
is the last field, with no trailing delimiter.

| Record | Remaining fields |
|---|---|
| `source` | source key, `read` or `keep`, package key, role, `selected` or `dependency` |
| `use` | source key, dependency alias, provider package key |
| `name` | source key, display path, package/role prefix for test IDs |
| `flag` | one AOT object, library or linker argument, in order |
| `library` | absolute dynamic library path for execution |
| `argument` | one program/test argument, type search pattern, requested standard module or inspection field |
| `known` | a previously received document digest, for `describe` |
| `events` | no fields; requests live progress from `tests` or individual document updates from `describe` |

Keys are 64 lowercase hexadecimal digits. A package uses `L` for a
library, `T` for tests or `E` followed by an executable key. Legacy directory
inputs leave both the package and role empty. Standard inputs have their
own compiler-controlled keys. `read` loads `WORK/KEY.fai`, which may contain
arbitrary UTF-8 including NUL. `keep` requires the key to have been present
in the preceding snapshot. Omitting a source removes it. Failure to read an
input leaves the prior revision intact.

`check` reports errors, warnings, query executions and dependency visits.
Related diagnostic locations are `[span, label]` in the primary file or
`[sourceKey, span, label]` in a different input of the same snapshot.
Both forms use half-open UTF-8 byte ranges. A missing entry point has no
source declaration; its path is empty and its range is `[0, 0]`.
`format` returns formatted text or a failure for each selected file.
`objects` warms exported library code; `build` also returns the linked
executable path. Successful `image` returns a JIT image for the isolated
worker. The host consumes each executable or image, retaining only the last
active set of native objects. On a broken transport it discards the process
and sends the next request as a complete set of reads.

`inspect` takes two `argument` records: a JSON object with one operation
and a JSON array of source registrations. Every source, including the SDK
modules, occurs once with a stable `path` key, a numeric `id`, a display
`label`, an `origin` and the `readOnly`, `selected` and `standard` flags.
The set of keys must match the snapshot. A revision or registry change
invalidates the assembled view. CLI operations return `ok` and the public
JSON text in `rendered`; `Diagnostics` returns the `check` fields. `Editor`
contains `source`, `standard` and a `query` with a `kind`. Its response
contains either `ok: true` and `value` (including null), or `ok: false`
and `problem`. Source references use `source`, `byteStart` and `byteEnd`.
Rename runs against a separate immutable database and returns offsets in
the original files. Neither success nor rejection changes the live inputs.

`describe` returns `[sourceKey, digest, document]` triples. Without `events`
these form a `documents` array. With `events` each line contains a single
triple under `progress`, followed by a final response with `documentCount`
and the ordinary revision and diagnostic fields. Each frame observes the
128 MiB limit. A consumer must check for one update per source, including
every standard source, and verify the final count and complete set of keys
before using the index. Failure or interruption discards the prefix.
`document`
is null only if the caller supplied its exact digest. The digest covers
the complete document, including the key, source ranges and observed
callee types. The `foreign` flag on a definition distinguishes a native
declaration from a binding. Native declarations remain available to symbol
and reference queries; file outlines contain bindings and nested modules.
Standard-library entries normally omit expression detail.
Every definition includes `dependencies`, the distinct global references in
resolution order. Capability queries can traverse compact documents without
requesting the source ranges of the individual occurrences.
`search` returns pairs of definition keys and ranked type matches.

With `events`, a `tests` response starts with a `progress.header` record
containing selected declarations and source coordinates. `progress.event`
records follow as cases finish. The host uses the frozen revision for
diagnostics and JUnit, and verifies the ordered events against the final
report. A test runs at most once per submission, including after a client
disconnect. An edit can acquire a separate compiler process while tests run.
