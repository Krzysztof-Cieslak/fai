# Private native instruction protocol

`fai-clif-adapter BATCH.json OUTPUT.o` accepts a trusted compiler batch.
`fai-clif-adapter --many IN1 OUT1 IN2 OUT2 ...` accepts 1–32 independent
input/output pairs, each producing a separate object. Output paths must be
distinct and disjoint from the input paths. Workers process independent
units in parallel, each with its own symbol and validation context.
Successful results are newline-delimited JSON
in input order. A failed invocation returns just one error with the failing
lowest failing zero-based batch index in its message. Discard all outputs in
the temporary work directory on failure. Version 1 targets x86-64
System V on Linux. The only Fai crate linked into the adapter is the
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
| `bin` | `[operation, left, right]`; `add sub mul div` for equal numeric types; integers also allow `rem and or xor shl shr ushr eq ne lt le gt ge`. Comparisons return `i8`; relational comparisons, division, remainder and `shr` are signed. |
| `load` | `[type, pointer, signedByteOffset]` |
| `atomicLoad` | Aligned `i64` pointer; reads one atomic word, including shared RC/header metadata |
| `extendByte` | `i8` value index; zero-extend to `i64` |
| `signedToFloat` | Signed `i64` value index; convert to `f64` |
| `truncateSigned` | `f64` value index; saturating truncation to `i64` |
| `squareRoot` | `f64` value index; returns `f64` |
| `store` | `[value, pointer, signedByteOffset]` |
| `stack` | Stack slot index, returning its `i64` address |
| `address` | Function or data symbol name |
| `call` | `[functionName, [arguments...]]` |
| `indirect` | `[pointer, [parameterTypes...], [returnTypes...], [arguments...]]` |
| `bitcast` | `[type, value]` for `i64` ↔ `f64` |

Terminators are `{"return":[values...]}`, `{"jump":edge}`,
`{"branch":[condition,yesEdge,noEdge]}` (an `i8` condition), or `"trap"`.
Pointers are `i64`. Stack slot sizes are positive byte counts, with eight-byte
alignment and at most 1 MiB in total. Signatures use `i8`, `i32`, `i64` and
`f64` with at most 256 arguments and two results by default. A signature
with `tail: true` uses Cranelift's private `Tail` convention for up to eight
`f64` results. Version 1 supports `speed` and `none` optimization and
64-byte minimum function alignment. Object requests require `pic: true`.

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

## JIT worker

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
