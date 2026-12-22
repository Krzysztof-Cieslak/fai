# Private native object protocol

`fai-clif-adapter BATCH.json OUTPUT.o` accepts a trusted compiler batch.
`fai-clif-adapter --many IN1 OUT1 IN2 OUT2 ...` accepts 1–32 independent
input/output pairs, each producing a separate object. Each pair has its own
symbol and validation context. Successful results are newline-delimited JSON
in input order. A failed invocation returns just one error with the failing
zero-based batch index in its message. Earlier outputs in the temporary
work directory must be discarded on failure. Version 1 targets x86-64
System V on Linux. The adapter has no Fai
crate dependencies. Fai decides representations, ownership, direct versus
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
`f64` with at most 256 arguments and two results. Version 1 supports `speed`
and `none` optimization, PIC, and 64-byte minimum function alignment.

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
