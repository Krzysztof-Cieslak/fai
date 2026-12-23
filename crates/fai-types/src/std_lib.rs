//! Loading the embedded standard library, and the schemes of built-in names.
//!
//! The standard library is a set of `.fai` modules embedded by `fai-db`.
//! [`load_std`] registers each as a synthetic, high-durability
//! input with explicit [`fai_db::SourceOrigin::StandardLibrary`] metadata so
//! the driver can keep them out of user-facing surfaces and resolution can grant
//! them access to the prelude-private `Prim` intrinsics.
//!
//! [`builtin_scheme`] gives the types of the names that are *not* ordinary `.fai`
//! definitions: the boolean literals, the `Console` capability placeholder, and
//! the Rust-implemented intrinsics reached through `Prim`.
//!
//! The `<std>/` path convention is only a display label. Embedded and disk files
//! use separate registries even when those labels coincide.

pub use fai_db::{STD_SOURCES, load_std};
use fai_syntax::Symbol;

use crate::ty::{Con, Scheme, Ty, TyVarId};

/// The scheme of a built-in name, if known.
///
/// Covers the boolean literals, the `Console` capability member, and the
/// Rust-implemented intrinsics (reached as `Prim.*`). Everything else the
/// standard library offers is an ordinary `.fai` definition typed through normal
/// inference.
#[must_use]
pub fn builtin_scheme(name: Symbol) -> Option<Scheme> {
    Some(match name.as_str() {
        "true" | "false" => Scheme::mono(Ty::bool()),
        // Bitwise integer intrinsics.
        "intAnd"
        | "intOr"
        | "intXor"
        | "intShiftLeft"
        | "intShiftRight"
        | "intShiftRightLogical" => Scheme::mono(Ty::arrows([Ty::int(), Ty::int()], Ty::int())),
        "intComplement" => Scheme::mono(Ty::arrow(Ty::int(), Ty::int())),
        "intToString" => Scheme::mono(Ty::arrow(Ty::int(), Ty::Con(Con::String))),
        "floatToString" => Scheme::mono(Ty::arrow(Ty::Con(Con::Float), Ty::Con(Con::String))),
        "intToFloat" => Scheme::mono(Ty::arrow(Ty::int(), Ty::Con(Con::Float))),
        "floatToInt" => Scheme::mono(Ty::arrow(Ty::Con(Con::Float), Ty::int())),
        "sqrt" => Scheme::mono(Ty::arrow(Ty::Con(Con::Float), Ty::Con(Con::Float))),
        "floatFromBits" => Scheme::mono(Ty::arrow(Ty::int(), Ty::Con(Con::Float))),
        "floatToBits" => Scheme::mono(Ty::arrow(Ty::Con(Con::Float), Ty::int())),
        // Char conversions. A Char shares the immediate encoding with Int, so the
        // code-point conversions are typed bitcasts; `isValidCharCode` guards the
        // partial `Int -> Char` direction so `Char.fromCode` can return `Option`.
        "charToString" => Scheme::mono(Ty::arrow(Ty::Con(Con::Char), Ty::Con(Con::String))),
        "charToCode" => Scheme::mono(Ty::arrow(Ty::Con(Con::Char), Ty::int())),
        "charFromCode" => Scheme::mono(Ty::arrow(Ty::int(), Ty::Con(Con::Char))),
        "isValidCharCode" => Scheme::mono(Ty::arrow(Ty::int(), Ty::bool())),
        "not" => Scheme::mono(Ty::arrow(Ty::bool(), Ty::bool())),
        // Structural three-way comparison, polymorphic over any (comparable) type
        // — `Prelude.compare` wraps it. Like the other structural operators it
        // carries no surface constraint; a non-comparable instantiation (a
        // function type) is a runtime guard, not a type error.
        "compare" => single_var_scheme(|a| Ty::arrows([a.clone(), a], Ty::int())),
        // Structural hash, polymorphic over any (hashable) type — the `HashDict`/
        // `HashSet` containers wrap it. Like `compare` it carries no surface
        // constraint; a function-typed instantiation is a runtime guard.
        "hash" => single_var_scheme(|a| Ty::arrow(a, Ty::int())),
        // String operations.
        "stringLength" => Scheme::mono(Ty::arrow(Ty::Con(Con::String), Ty::int())),
        "stringByteAt" => Scheme::mono(Ty::arrows([Ty::Con(Con::String), Ty::int()], Ty::int())),
        "stringByteEnd" => {
            Scheme::mono(Ty::arrows([Ty::Con(Con::String), Ty::int(), Ty::int()], Ty::int()))
        }
        "toUpper" | "toLower" | "trim" => {
            Scheme::mono(Ty::arrow(Ty::Con(Con::String), Ty::Con(Con::String)))
        }
        "stringContains" => {
            Scheme::mono(Ty::arrows([Ty::Con(Con::String), Ty::Con(Con::String)], Ty::bool()))
        }
        "stringFind" => {
            Scheme::mono(Ty::arrows([Ty::Con(Con::String), Ty::Con(Con::String)], Ty::int()))
        }
        "stringBytesAll" => Scheme::mono(Ty::arrows(
            [Ty::Con(Con::String), Ty::int(), Ty::int(), Ty::int(), Ty::int()],
            Ty::bool(),
        )),
        "stringConcat" => Scheme::mono(Ty::arrows(
            [Ty::Con(Con::String), Ty::Con(Con::String)],
            Ty::Con(Con::String),
        )),
        "split" => Scheme::mono(Ty::arrows(
            [Ty::Con(Con::String), Ty::Con(Con::String)],
            Ty::list(Ty::Con(Con::String)),
        )),
        "join" => Scheme::mono(Ty::arrows(
            [Ty::Con(Con::String), Ty::list(Ty::Con(Con::String))],
            Ty::Con(Con::String),
        )),
        // The contiguous twins of `split`/`join` (monomorphic over `Array String`):
        // they build / consume an `Array` rather than a `List`.
        "arraySplit" => Scheme::mono(Ty::arrows(
            [Ty::Con(Con::String), Ty::Con(Con::String)],
            Ty::array(Ty::Con(Con::String)),
        )),
        "arrayJoin" => Scheme::mono(Ty::arrows(
            [Ty::Con(Con::String), Ty::array(Ty::Con(Con::String))],
            Ty::Con(Con::String),
        )),
        // Substring views: char-indexed start/length, source string last (matching
        // the `fai_string_*` calling convention).
        "substring" => Scheme::mono(Ty::arrows(
            [Ty::int(), Ty::int(), Ty::Con(Con::String)],
            Ty::Con(Con::String),
        )),
        "take" | "drop" => {
            Scheme::mono(Ty::arrows([Ty::int(), Ty::Con(Con::String)], Ty::Con(Con::String)))
        }
        // Array primitives — the only *polymorphic* intrinsics, quantified over the
        // element type `'a` (instantiated fresh at each use). The standard
        // library's `Array` module wraps these (reordering to collection-last and
        // adding bounds checks); the runtime takes the array operand first, so the
        // intrinsic types match the `fai_array_*` calling convention.
        "arrayWithCapacity" => single_var_scheme(|a| Ty::arrow(Ty::int(), Ty::array(a))),
        "arrayRepeat" => single_var_scheme(|a| Ty::arrows([Ty::int(), a.clone()], Ty::array(a))),
        "arrayUnique" => single_var_scheme(|a| Ty::arrow(Ty::array(a.clone()), Ty::array(a))),
        "arrayLength" => single_var_scheme(|a| Ty::arrow(Ty::array(a), Ty::int())),
        "arrayGet" => single_var_scheme(|a| Ty::arrows([Ty::array(a.clone()), Ty::int()], a)),
        "arraySet" => single_var_scheme(|a| {
            Ty::arrows([Ty::array(a.clone()), Ty::int(), a.clone()], Ty::array(a))
        }),
        "arrayPush" => {
            single_var_scheme(|a| Ty::arrows([Ty::array(a.clone()), a.clone()], Ty::array(a)))
        }
        // Binary byte-buffer primitives (the standard library's `Bytes` module
        // wraps these). Bytes are read/written as `Int` 0–255; slice takes
        // start/end byte indices with the buffer last.
        "bytesLength" => Scheme::mono(Ty::arrow(Ty::Con(Con::Bytes), Ty::int())),
        "bytesGet" => Scheme::mono(Ty::arrows([Ty::Con(Con::Bytes), Ty::int()], Ty::int())),
        "bytesFind" => Scheme::mono(Ty::arrows(
            [Ty::Con(Con::Bytes), Ty::Con(Con::Bytes), Ty::int(), Ty::int()],
            Ty::int(),
        )),
        "bytesFindUtf8" => Scheme::mono(Ty::arrows(
            [Ty::Con(Con::Bytes), Ty::Con(Con::String), Ty::int(), Ty::int()],
            Ty::int(),
        )),
        "bytesSpan" => Scheme::mono(Ty::arrows(
            [Ty::Con(Con::Bytes), Ty::int(), Ty::int(), Ty::Tuple(vec![Ty::int(); 4])],
            Ty::int(),
        )),
        "bytesConcat" => Scheme::mono(Ty::arrows(
            [Ty::Con(Con::Bytes), Ty::Con(Con::Bytes)],
            Ty::Con(Con::Bytes),
        )),
        "bytesSlice" => Scheme::mono(Ty::arrows(
            [Ty::int(), Ty::int(), Ty::Con(Con::Bytes)],
            Ty::Con(Con::Bytes),
        )),
        "bytesFromList" => Scheme::mono(Ty::arrow(Ty::list(Ty::int()), Ty::Con(Con::Bytes))),
        "bytesConcatMany" => {
            Scheme::mono(Ty::arrow(Ty::list(Ty::Con(Con::Bytes)), Ty::Con(Con::Bytes)))
        }
        "textPairsRenderList" => {
            let string = Ty::Con(Con::String);
            Scheme::mono(Ty::arrows(
                [
                    string.clone(),
                    string.clone(),
                    string.clone(),
                    string.clone(),
                    Ty::list(Ty::Tuple(vec![string.clone(), string])),
                ],
                Ty::Con(Con::Bytes),
            ))
        }
        "textPairsRenderRows" => {
            let string = Ty::Con(Con::String);
            Scheme::mono(Ty::arrows(
                [
                    string.clone(),
                    string.clone(),
                    string.clone(),
                    string.clone(),
                    Ty::int(),
                    Ty::bool(),
                    Ty::list(Ty::Tuple(vec![Ty::int(), string.clone(), string])),
                ],
                Ty::Con(Con::Bytes),
            ))
        }
        "bytesToList" => Scheme::mono(Ty::arrow(Ty::Con(Con::Bytes), Ty::list(Ty::int()))),
        "bytesFromString" => Scheme::mono(Ty::arrow(Ty::Con(Con::String), Ty::Con(Con::Bytes))),
        "bytesToString" => Scheme::mono(Ty::arrow(Ty::Con(Con::Bytes), Ty::Con(Con::String))),
        "bytesIsUtf8" => Scheme::mono(Ty::arrow(Ty::Con(Con::Bytes), Ty::bool())),
        "cryptoSha256" => Scheme::mono(Ty::arrow(Ty::Con(Con::Bytes), Ty::Con(Con::Bytes))),
        "cryptoHmacSha256" => Scheme::mono(Ty::arrows(
            [Ty::Con(Con::Bytes), Ty::Con(Con::Bytes)],
            Ty::Con(Con::Bytes),
        )),
        "cryptoPbkdf2Sha256" => Scheme::mono(Ty::arrows(
            [Ty::Con(Con::Bytes), Ty::Con(Con::Bytes), Ty::int()],
            Ty::Con(Con::Bytes),
        )),
        "cryptoEqual" => {
            Scheme::mono(Ty::arrows([Ty::Con(Con::Bytes), Ty::Con(Con::Bytes)], Ty::bool()))
        }
        "cryptoScramPassword" => {
            Scheme::mono(Ty::arrow(Ty::Con(Con::String), Ty::Con(Con::String)))
        }
        "textGraphemes" => {
            Scheme::mono(Ty::arrow(Ty::Con(Con::String), Ty::array(Ty::Con(Con::String))))
        }
        "textWidth" => Scheme::mono(Ty::arrows([Ty::bool(), Ty::Con(Con::String)], Ty::int())),
        "pathOperation" => Scheme::mono(Ty::arrows(
            [Ty::int(), Ty::Con(Con::Bytes), Ty::Con(Con::Bytes)],
            Ty::Tuple(vec![Ty::int(), Ty::Con(Con::Bytes)]),
        )),
        "pathComponents" => {
            Scheme::mono(Ty::arrow(Ty::Con(Con::Bytes), Ty::array(Ty::Con(Con::Bytes))))
        }
        _ => return None,
    })
}

/// Resolve typed native intrinsics whose values are opaque standard-library ADTs.
/// Ordinary builtins avoid module lookup entirely, preserving their dependencies.
pub(crate) fn contextual_builtin_scheme(db: &dyn fai_db::Db, name: Symbol) -> Option<Scheme> {
    use fai_resolve::{AdtRef, ModuleName, module_file};
    use std::sync::Arc;
    let key = name.as_str();
    if matches!(
        key,
        "textPairsFromList"
            | "textPairsFromRanges"
            | "textPairsToList"
            | "textPairsGet"
            | "textPairsGetAll"
            | "textPairsIsEmpty"
    ) {
        let engine = module_file(db, ModuleName(Symbol::intern("TextPairs")))?;
        let prelude = module_file(db, ModuleName(Symbol::intern("Prelude")))?;
        let table = Ty::Adt(AdtRef::new(engine.source(db), Symbol::intern("Table")));
        let named = |name| Ty::Adt(AdtRef::new(prelude.source(db), Symbol::intern(name)));
        let apply = |head, arg| Ty::App(Arc::new(head), Arc::new(arg));
        let string = Ty::Con(Con::String);
        let fields = Ty::list(Ty::Tuple(vec![string.clone(), string.clone()]));
        return Some(Scheme::mono(match key {
            "textPairsFromList" => Ty::arrow(fields, table),
            "textPairsFromRanges" => Ty::arrows(
                [string.clone(), Ty::array(Ty::int())],
                apply(apply(named("Result"), table), string),
            ),
            "textPairsToList" => Ty::arrow(table, fields),
            "textPairsGet" => Ty::arrows([table, string.clone()], apply(named("Option"), string)),
            "textPairsGetAll" => Ty::arrows([table, string.clone()], Ty::list(string)),
            _ => Ty::arrow(table, Ty::bool()),
        }));
    }
    if matches!(key, "compressionCreate" | "compressionStep") {
        let engine = module_file(db, ModuleName(Symbol::intern("CompressionEngine")))?;
        let prelude = module_file(db, ModuleName(Symbol::intern("Prelude")))?;
        let named = |file: fai_db::SourceFile, name: &str| {
            Ty::Adt(AdtRef::new(file.source(db), Symbol::intern(name)))
        };
        let apply = |head, arg| Ty::App(Arc::new(head), Arc::new(arg));
        let state = named(engine, "State");
        let error = named(engine, "Error");
        let ints = Ty::array(Ty::int());
        let bytes = Ty::Con(Con::Bytes);
        return Some(Scheme::mono(if key == "compressionCreate" {
            Ty::arrow(ints, apply(apply(named(prelude, "Result"), state), error))
        } else {
            Ty::arrows(
                [state.clone(), bytes.clone(), ints.clone()],
                Ty::Tuple(vec![state, bytes, ints, apply(named(prelude, "Option"), error)]),
            )
        }));
    }
    if !matches!(
        key,
        "regexCompile"
            | "regexFindText"
            | "regexFindBytes"
            | "regexTestText"
            | "regexTestBytes"
            | "regexNames"
            | "regexByteIndex"
            | "regexSlice"
            | "regexEscape"
    ) {
        return builtin_scheme(name);
    }
    let engine = module_file(db, ModuleName(Symbol::intern("RegexEngine")))?;
    let prelude = module_file(db, ModuleName(Symbol::intern("Prelude")))?;
    let named = |file: fai_db::SourceFile, name: &str| {
        Ty::Adt(AdtRef::new(file.source(db), Symbol::intern(name)))
    };
    let apply = |head, arg| Ty::App(Arc::new(head), Arc::new(arg));
    let result = |value| apply(apply(named(prelude, "Result"), value), named(engine, "Error"));
    let program = named(engine, "Program");
    let text = Ty::Con(Con::String);
    let bytes = Ty::Con(Con::Bytes);
    let request = Ty::array(Ty::int());
    let spans = Ty::array(Ty::Tuple(vec![Ty::int(); 4]));
    Some(Scheme::mono(match key {
        "regexCompile" => Ty::arrows([text, request], result(program)),
        "regexFindText" => Ty::arrows([program, text, request], result(spans)),
        "regexFindBytes" => Ty::arrows([program, bytes, request], result(spans)),
        "regexTestText" => Ty::arrows([program, text, request], result(Ty::bool())),
        "regexTestBytes" => Ty::arrows([program, bytes, request], result(Ty::bool())),
        "regexNames" => {
            Ty::arrow(program, result(Ty::array(apply(named(prelude, "Option"), text))))
        }
        "regexByteIndex" => Ty::arrows([text, Ty::int()], result(Ty::Tuple(vec![Ty::int(); 2]))),
        "regexSlice" => Ty::arrows([text.clone(), Ty::int(), Ty::int()], result(text)),
        "regexEscape" => Ty::arrow(text.clone(), text),
        _ => unreachable!("filtered regex intrinsic"),
    }))
}

/// Builds a scheme quantified over a single type variable `'a` (an array element,
/// or the operand of `compare`), given a function from that variable to the
/// intrinsic's type. The variable is the canonical first quantified variable,
/// freshened at each instantiation.
fn single_var_scheme(build: impl FnOnce(Ty) -> Ty) -> Scheme {
    let var = TyVarId(0);
    Scheme::new(vec![var], build(Ty::Var(var)))
}
