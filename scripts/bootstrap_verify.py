"""Independent execution and negative controls for compiler generations."""

from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time

import bootstrap_data as data
import bootstrap_measure as measure
from bootstrap_native import check, tool_identity
import bootstrap_rebuild as rebuild
import bootstrap_scalar as scalar
import bootstrap_services as services
import compiler


def scalar_answers():
    """Use exact integer arithmetic independent of either native compiler."""
    def signed(n):
        return (n + (1 << 63)) % (1 << 64) - (1 << 63)

    def quot(n, divisor):
        return (-1 if n < 0 else 1) * (abs(n) // divisor)

    values = []
    for n in (-(1 << 63), 1 - (1 << 63), -16, -15, -1, 0, 1, 9, (1 << 63) - 1):
        values.extend([signed(-n), 0])
        for divisor in (8, 1 << 62):
            q = quot(n, divisor)
            values.extend([q, n - q * divisor])
        values.extend([int(n % 8 == 0), int(n % 8 != 0), signed(-n), max(0, n).bit_count(),
                       quot(signed(n + 1), 2) if n > 0 else n])
    values.extend([1, 1, 2, 5, 5, 5, 4, -(1 << 63), -3, 42, 1, 1, 17])
    return "".join(f"{v}\n" for v in values)


CASES = {
    "PermanentCalls": ("840000\n42\n43\n44\n", "no-static"),
    "TreeRotations": ("393984\n393984\n393984\n", "no-tokens"),
    "CursorOwners": ("-1\n-1\n9223372036854775807\n99999\n80000\n60000\n1\n2893\n2894\n"
                     "100000\n2895\n1\n2893\n", "no-native"),
    "PairStorage": ("100000\nfirst\nsecond\n136\nx1!!-9223372036854775807\n"
                    "x19223372036854775807\n", "no-native"),
    "SharedIntegers": ("0\n42\n0\n-2\n9223372036854775807\n-9223372036854775808\n"
                       "9223372036854775807\n20000\n", "no-constructors"),
    "SliceOwners": ("λab\nabc\na\nabc\nbc\nabcd\nλ\nerror\nerror\nab\nλ\nλb\n10000\n", "no-results"),
    "BranchFields": ("100000\n-2\n84\n42\n84\n42\n", "no-static"),
    "DecimalSlots": ("107788\n20\n23\n64\n1\n0\n4611686018427387904\n"
                     "bcdefghijklmnopqrstuvwxyz0123456\n1\n5\n", "no-stack"),
    "BufferLoops": ("5050\n0\n6\n30\n27\n-9223372036854775808\n-9223372036854775807\n"
                    "3.5\nλabλab\noriginal\nbxyxyxyxy\n305\n1234!\n53\n36\n111\n86\n50\n",
                    "no-loops"),
    "Affine": ("1\n2\n1\n2\n1\n0\n1\n1\n1\n", "no-loops"),
    "ArrayGrowth": ("-4\n-10000\n-8\n-30\n-30\n-31\n-8192\n41\n6\n-2\n83\n"
                    "9223372036854775807\n-9223372036854775808\n-1024\n-256\n", "no-native"),
    "ArrayLayouts": ("1\n1\n1\n1\n1\n-9223372036854775808\n1\n-9223372036854775808\n1\n"
                     "9223372036854775807\n42\n0\n1\n20000\n", "no-native"),
    "BorrowedSlots": ("5\n0\n9223372036854775807\nold7\n4\nold-8\nmissing\n10\n5\n5\n0\n"
                      "-9223372036854775808\nraw\n", "no-borrow"),
    "MapMoves": ("1\n8192\n8191\n1\n0\n0\n24\n-9223372036854775808\n9223372036854775807\n"
                 "9223372036854775807\n0\n-9223372036854775808\n9221120237041090626\n"
                 "kept\n2\n1\n3\n60\n", "no-map-reuse"),
    "CallbackEntries": ("200001\n13\n2\n0\n1\n2\n3\n42\n4\n6\n10\n1.25\n-4611686018427387905\n"
                        "4611686018427387904\n-9223372036854775808\n9223372036854775807\n42\n52\n",
                        "no-callbacks"),
    "LiteralText": ("20000\n0!9!8!7!\n4!3!2!1!\n40000\n1\n0\n0\n0\n0\n1\n"
                    "abcdefghijklmnopqrstuvwxyz012345λx\nabcdefghijklmnopqrstuvwxyz012345\n"
                    "1\nfirst\nsecond\nthird\np42!\n[-9223372036854775808]\n"
                    "[9223372036854775807]\n", "no-inline"),
    "Constants": ("-20000\na!.b!.c!\na.b.c\n140000\nsecondfirst:secondfirst:firstsecond\n",
                  "no-static"),
    "MutualState": ("42\n42\n42\n4\n0\n", "no-borrow"),
    "FieldTransfers": ("right4:left3\nleft3:right4\nright4:left3\nleft3right4/left3right4\n"
                       "left3right4\nright4\nordinary\n-9223372036854775808\nleft3:right4\n",
                       "no-reuse"),
    "FieldReads": ("-9223372036854775808\n9221120237041090626\npart/1\npart/1,third\n"
                   "first,part/1,third\n0\npart/1:-9223372036854775808\nnew:9223372036854775807\n"
                   "-9223372036854775808\n", "no-native"),
    "StorageClasses": ("-1\n-1\n1\n-1\n1\n0\n0\n1\n1\n-1\n1\n0\n1\n1\n0\n1\n1\n"
                       "20000\n1\n31\n5\n5\n1\n9223372036854775807\nλ1234\n", "no-borrow"),
    "OptionalPayloads": ("24000\nthrough a closure\nempty\n-9223372036854775808\n11\n12\n"
                         "text\ninside\noutside\n3\n42\n0\n7\n9223372036854775807\n0\n"
                         "42\n1\nshared\n1\n1\n1\n", "no-options"),
    "Scalars": (scalar_answers(), "shadow-bounds"),
    "Searches": ("150075000\n7\n0\n1\n2\n3\n123\n1\n0\n1\n0\n4\n1\n9\n0\n"
                 "-9223372036854775808\n0\n-9223372036854775808\n1\n0\n"
                 "11\n12\n13\n11\n12\n1\n", "no-fusion"),
    "CallbackStorage": ("300150000\n171172:171172:17\n2\n-9223372036854775808\n42\n42\n", "no-stack"),
    "CheckedIndices": ("5\n-4\n-3\n-1\n5\n-1\n42\n-1\n9\n-2\n3\n", "shadow-bounds"),
    "Construction": ("10000100000\n250500\n125250\n14999950000\n1\n2\n3\n6\n"
                     "3\n13\n2\n12\n1\n11\n42\n", "no-reuse"),
    "VariantFields": ("item1:10002.0\nitem1:2.0\n-9223372036854775808:9221120237041090626\n"
                      "9221120237041090626:-9223372036854775808\nequal\ndistinct\n3000\n", "no-reuse"),
    "WideFields": ("same\n", "no-reuse"),
    "OwnedReturns": ("9223372036854775807\n-9223372036854775808:-9223372036854775808\n"
                     "same\n42:17:17!\nerror:17\n17:17\n17:17\n42\n171717\n"
                     "last\nvalue\n42:value:last\n2100000\n", "no-results"),
    "Ranges": ("lo\nhi\n1\n2\n3\n6\n0\n4\n1\n50000\n", "no-fusion"),
    "Recursion": ("46368\n253\n2\n1\n2\n3\n312\n42\n-9223372036854775807\n8\n"
                  "0.125\n3\n2\n1\n0\n1\n2\n", "no-inline"),
    "Iterations": ("4.0\n6.0\n3.0\n1.0\n3.0\n6.0\n0\n10003.0\n-9223372036854775807\n"
                   "-9223372036854775806\n0.25\n-9223372036854775808\n1.5\n30015\n4\n9\n14\n19\n53\n",
                   "no-fusion"),
    "OptionalTuples": ("-1\n-1\n43\n100020000\nkept:0kept\nλ!!:0λ!!\n"
                       "1\n2\n12\n12\n3\n4\n14\n14\n0\n0\n14\n", "no-constructors"),
    "RowCallbacks": ("42\n42\n42\n42\n42\n84\nonce\n82\n", "no-inline"),
    "TreeReaders": ("9223372036854775807\n42\n-9223372036854775808\n-1\n-1\n"
                    "2\n200000\n-1\n199998\n10\n20\n30\n", "no-borrow"),
    "SequenceOrder": ("100\n0\n1\n2\n3\n13\n12\n11\n321\n21\n48\n123\n0\n"
                      "1\n2\n3\n101\n111\n103\n113\n428\n64\n1\n8256\n8256\n128\n0\n", "no-fusion"),
    "State": ("9223372036854775807:9223372036854775807\n"
              "-9223372036854775808:-9223372036854775808\n5:five\nshared\n"
              "9223372036854775807:owned\n1000000\n", "no-spread"),
}

MISSING = b"module Negative\n// \xce\xbb\nlet problem = Absent.value\n"
# A qualified diagnostic uses the spelling from the current source file.
# The internal lookup can carry a different, package-qualified module name.
MISSING_EDIT = (b'message = "no module named `" ++ head',
                b'message = "could not locate module `" ++ head')
ARITHMETIC = (b"module Arithmetic\nlet add x y = x + y\n"
              b"public main : Runtime -> Unit / { Console }\n"
              b"let main rt = rt.console.writeLine (Int.toString (add 40 2))\n")


def rust_errors(seed, file):
    args = [seed, "--no-daemon", "--no-local", "--offline", "--message-format=json",
            "check", "--no-examples", file]
    result = subprocess.run(args, capture_output=True, timeout=120)
    check(result.returncode == 1, "seed accepted the negative control")
    errors = json.loads(result.stdout)["diagnostics"]
    check(errors and all(error["severity"] == "error" for error in errors), "expected seed errors")
    return [{"code": error["code"], "message": error["message"],
             "span": [error["primary"]["byteStart"], error["primary"]["byteEnd"]]}
            for error in errors]


def rust_error(seed, file):
    [error] = rust_errors(seed, file)
    return error


def diagnostic(tools, file):
    args = [tools.candidate, "program", "check", tools.sdk, file]
    row = scalar.validated(json.loads(subprocess.check_output(args, timeout=180)))
    check(not row["ok"] and len(row["diagnostics"]) == 1, "missing diagnostic control")
    observed = dict(row["diagnostics"][0])
    check(observed.pop("path") == str(file), "diagnostic points to the wrong source")
    return observed


def seed_run(seed, file, expected):
    args = [seed, "--no-daemon", "--no-local", "--offline", "run", file]
    response = subprocess.run(args, capture_output=True, timeout=150)
    check(response.returncode == 0 and response.stdout == expected.encode() and not response.stderr,
          f"unexpected seed result for {file.name}: exit {response.returncode}, "
          f"{response.stdout!r} {response.stderr[:300]!r}")


def native(tools, folder, file, expected, mode="default"):
    row, evidence = services.build(tools, folder, [file], mode)
    output, usage = services.execute(row["program"])
    check(output == expected.encode(), f"unexpected {mode} result for {file.name}: {output!r}")
    return {"executable": compiler.file_digest(Path(row["program"])), "output": output.decode(),
            "objects": {k: o["sha256"] for k, o in evidence["objects"].items()},
            "signatures": rebuild.digest(row["signatures"]), "locals": rebuild.digest(row["locals"]),
            "native": evidence["native"], **usage}


def controls(name, enabled, disabled):
    check(enabled["signatures"] == disabled["signatures"] and enabled["locals"] == disabled["locals"],
          f"{name}: control changed inference")
    savings = disabled["counters"]["allocations"] - enabled["counters"]["allocations"]
    if name == "PermanentCalls":
        partials = disabled["counters"]["partialAllocations"] - enabled["counters"]["partialAllocations"]
        check(partials >= 20_000 and savings >= 60_000, "permanent closures or their saved arguments allocated")
        for member in ("fixed", "eight", "nested"):
            key = "PermanentCalls." + member
            apply = {"fai_apply_one", "fai_apply_n"}
            check(apply.isdisjoint(enabled["native"][key]["imports"])
                  and not apply.isdisjoint(disabled["native"][key]["imports"]),
                  f"{key}: a known partial application lost its static control")
    elif name == "TreeRotations":
        for key, width in (("Dict.balance", 5), ("Set.balance", 4)):
            check(len(enabled["native"][key]["entry"]["params"]) == width
                  and len(disabled["native"][key]["entry"]["params"]) == width - 1,
                  f"{key}: missing caller-provided storage")
        # Six 512-entry builds, then a shared insertion on each. Allow
        # the copied paths and the launcher a fixed budget of 128 cells.
        check(3072 <= enabled["counters"]["allocations"] <= 3200 and savings > 3000,
              "rotations did not recycle the projected nodes and the caller's storage")
    elif name == "CursorOwners":
        for member in ("find", "read"):
            key = f"CursorOwners.{member}"
            on, off = enabled["native"][key], disabled["native"][key]
            check(on["entry"] == off["entry"] and enabled["objects"][key] != disabled["objects"][key]
                  and "fai_drop" in on["imports"] and "fai_drop" in off["imports"],
                  f"{key}: expected a local decrement, with final and shared drops retained")
    elif name == "PairStorage":
        for member in ("build", "carry", "change"):
            key = f"PairStorage.{member}"
            on = enabled["native"][key]["imports"]
            off = disabled["native"][key]["imports"]
            check("fai_pool_heads" in on and "fai_note_alloc" in on and "fai_pool_heads" not in off,
                  f"{key}: missing compact storage path or control")
        check("fai_reuse_compact2" in enabled["native"]["PairStorage.change"]["imports"],
              "a mismatched token still requires the runtime fallback")
    elif name == "SharedIntegers":
        check(savings >= 20_000, "expected a shared full-width integer peer on each iteration")
    elif name == "SliceOwners":
        for run in (enabled, disabled):
            calls = run["native"]["SliceOwners.split"]["imports"]
            check({"fai_bytes_slice_raw", "fai_bytes_slice_raw_borrowed"} <= set(calls),
                  "the two slices must lend then transfer the local buffer")
        on = enabled["native"]["SliceOwners.measure"]["imports"]
        off = disabled["native"]["SliceOwners.measure"]["imports"]
        check("fai_regex_slice_parts_borrowed" in on and "fai_regex_slice_borrowed" in off
              and savings >= 10_000, "checked slices must avoid one Result cell per iteration")
    elif name == "BranchFields":
        for run in (enabled, disabled):
            check("fai_take_fields" in run["native"]["BranchFields.eval"]["imports"],
                  "recursive branch lost its child transfers")
        check(savings > 0, "the constant tree did not exercise permanent storage")
    elif name == "DecimalSlots":
        temporary = "fai_format_int_in_slot"
        targets = {name for name, item in enabled["native"].items() if temporary in item["imports"]}
        check(any(name.startswith("DecimalSlots.") for name in targets)
              and {"DecimalSlots.slice", "DecimalSlots.stored"}.isdisjoint(targets)
              and all(temporary not in entry["imports"] for entry in disabled["native"].values())
              and savings >= 20_000, "temporary formatting or retention barrier was lost")
    elif name == "BufferLoops":
        for key in ("append", "sparse", "fill", "adjust", "change"):
            symbol = f"BufferLoops.{key}"
            direct, control = (run["native"][symbol] for run in (enabled, disabled))
            check(direct["selfCalls"] == 0 and control["selfCalls"] > 0,
                  f"{key}: expected a native loop with an ordinary call control")
    elif name == "Affine":
        symbol = "Affine.scan"
        active, baseline = (run["native"][symbol] for run in (enabled, disabled))
        check(active["selfCalls"] == 0 and baseline["selfCalls"] > 0
              and active["entry"] == baseline["entry"],
              "the auxiliary counters must stay private to the loop")
    elif name == "ArrayGrowth":
        required = {"fai_pool_heads", "fai_alloc_array", "fai_note_alloc", "fai_allocation_size_panic"}
        entry = "ArrayGrowth.build"
        check(required | {"fai_free", "fai_array_push"} <= set(enabled["native"][entry]["imports"])
              and required.isdisjoint(disabled["native"][entry]["imports"]),
              "missing checked integer growth or shared fallback")
        check(enabled["counters"]["arrayCopies"] == 1, "a shared prefix must be copied just once")
    elif name == "ArrayLayouts":
        for key in ("copy", "through"):
            name = f"ArrayLayouts.{key}"
            optimized = enabled["native"][name]
            check("fai_array_get_borrowed" not in optimized["imports"]
                  and {"fai_box_float", "fai_array_set"} <= set(optimized["imports"])
                  and optimized["entry"]["name"] not in optimized["imports"]
                  and enabled["objects"][name] != disabled["objects"][name],
                  f"{key}: missing generic array loop with Float and shared fallbacks")
    elif name == "BorrowedSlots":
        symbol = "BorrowedSlots.probe"
        on, off = (set(result["native"][symbol]["imports"]) for result in (enabled, disabled))
        check("fai_data_peek" in on and "fai_data_peek" not in off
              and "fai_data_field" in off and "fai_data_field" not in on,
              "expected the array and the nested fields to keep a single root owner")
        check("fai_data_field" in enabled["native"]["BorrowedSlots.reader"]["imports"],
              "an escaped closure must own the captured payloads")
    elif name == "FieldReads":
        for function in ("FieldReads.read", "FieldReads.tail"):
            symbols = enabled["native"][function]["imports"]
            ordinary = disabled["native"][function]["imports"]
            check("fai_data_field" in ordinary and "fai_data_field" not in symbols and "fai_dup" in symbols,
                  f"{function}: missing owned field load or dynamic control")
        check("fai_box_float" in enabled["native"]["FieldReads.read"]["imports"]
              and "fai_take_fields" in enabled["native"]["FieldReads.pass"]["imports"],
              "missing Float conversion or integer pair transfer")
    elif name == "MapMoves":
        required = {"fai_array_unique", "fai_array_take", "fai_array_put"}
        operations = {symbol for item in enabled["native"].values() for symbol in item["imports"]}
        fallback = {symbol for item in disabled["native"].values() for symbol in item["imports"]}
        check(required <= operations and {"fai_array_take", "fai_array_put"}.isdisjoint(fallback),
              "generic mapping did not move a private self-tagged slot")
        check(savings >= 8192, "a mapped record still shares its cell with the private buffer")
    elif name == "Recursion":
        for key, count in (("run", 3), ("bounded", 8), ("shift", 2), ("shared", 2)):
            prefix = f"Recursion.{key}$loop$-"
            variants = [n for n in enabled["native"] if n.startswith(prefix)]
            check(len(variants) == count and not any(n.startswith(prefix) for n in disabled["native"]),
                  f"{key}: incorrect number of reachable scalar variants")
        key = "Recursion.fib"
        on, off = (run["native"][key] for run in (enabled, disabled))
        check(on["blocks"] > 4 * off["blocks"] and on["selfCalls"] > off["selfCalls"] > 0,
              "branching scalar recursion must keep its residual calls")
    elif name == "Iterations":
        def entries(run, key):
            return [fn for name, fn in run["native"].items()
                    if name.startswith(f"Iterations.{key}$loop$")]
        for key, count in (("run", 3), ("count", 2), ("decay", 3)):
            check(len(entries(enabled, key)) == count and len(entries(disabled, key)) <= 1,
                  f"{key}: missing scalar iteration worker")
        paired = [fn for fn in entries(enabled, "run") if len(fn["entry"]["returns"]) == 4]
        check(len(paired) == 1 and paired[0]["entry"]["params"] == ["i64"] * 2 + ["f64"] * 4
              and paired[0]["entry"]["returns"] == ["f64"] * 4 and not paired[0]["imports"],
              "the pair worker must iterate with four raw Float components")
        check(len(entries(enabled, "ordered")) <= 1, "changed the order of an observable step")
    elif name == "OptionalTuples":
        check(savings >= 10_000, "an immediately consumed optional tuple still allocates")
        name = "OptionalTuples.read"
        step = enabled["native"]["OptionalTuples.step"]["entry"]["name"]
        reader = enabled["native"][name]["entry"]["name"]
        caller = "OptionalTuples.sum"
        check(step in enabled["native"][name]["imports"] and reader in enabled["native"][caller]["imports"]
              and step in disabled["native"][caller]["imports"]
              and enabled["objects"][caller] != disabled["objects"][caller],
              "a bounded expansion must retain a recursive call")
    elif name == "CallbackEntries":
        for key in ("walk", "fold"):
            fn = f"CallbackEntries.{key}"
            on, off = enabled["native"][fn], disabled["native"][fn]
            check(on["blocks"] > off["blocks"] and enabled["objects"][fn] != disabled["objects"][fn],
                  f"{key}: missing invariant callback guard")
            check(on["entry"]["name"] not in on["imports"], f"{key}: callback prevented loop lowering")
    elif name == "LiteralText":
        symbol = "fai_string_append_int_raw"
        check(symbol in enabled["native"]["LiteralText.decimal"]["imports"]
              and symbol not in disabled["native"]["LiteralText.decimal"]["imports"]
              and savings >= 10_000, "a per-iteration number String was retained")
        for key in ("short", "long"):
            check("fai_equal_borrowed" not in enabled["native"][f"LiteralText.{key}"]["imports"],
                  f"{key}: short literal comparison used a structural call")
    elif name == "Constants":
        check(savings >= 100_000, "constant constructors or wide numbers still allocate")
        for key in ("literal", "signed"):
            imports = enabled["native"][f"Constants.{key}"]["imports"]
            check(not any(s.startswith(("fai_make", "fai_reuse", "fai_box_int")) for s in imports),
                  f"{key}: expected a graph of permanent data")
        check("fai_make_compact2" in enabled["native"]["Constants.list"]["imports"],
              "a recursive spine still needs writable storage")
    elif name == "MutualState":
        for version in (enabled, disabled):
            for group in (("choose", "apply"), ("flags", "pair"), ("start", "middle", "finish"),
                          ("left", "right")):
                members = [version["native"][f"MutualState.{key}"] for key in group]
                internal = {fn["entry"]["name"] for fn in members}
                check(all(internal.isdisjoint(fn["imports"]) for fn in members),
                      f"unflattened calls between {group}")
    elif name == "FieldTransfers":
        check(savings >= 20_000, "pair reconstruction did not recycle the transferred owner")
        loop = enabled["native"]["FieldTransfers.loop"]["imports"]
        check("fai_reset_fields" in loop or
              "fai_reset_fields" in enabled["native"].get("FieldTransfers.swap", {}).get("imports", []),
              "missing in-order field reset in the reconstruction loop")
    elif name == "StorageClasses":
        for function in ("StorageClasses.measure", "StorageClasses.inspect"):
            check("fai_free" not in enabled["native"][function]["imports"] and
                  "fai_free" in disabled["native"][function]["imports"],
                  f"{function}: a borrowed owner must not take the direct free path")
        check("fai_compare_borrowed" in enabled["native"]["StorageClasses.comparePair"]["imports"],
              "integer fields must retain the full-width comparison fallback")
    elif name == "OptionalPayloads":
        generic = enabled["native"]["OptionalPayloads.keep"]["entry"]["name"]
        concrete = enabled["native"]["OptionalPayloads.pick"]["entry"]["name"]
        check(generic.endswith("_n") and concrete.endswith("_q") and savings >= 11_990,
              "generic and boxed payloads must cross without allocating an Option")
    elif name == "Scalars":
        on = enabled["native"]["Scalars.positive"]["imports"]
        shadow = disabled["native"]["Scalars.positive"]["imports"]
        check({"fai_int_div", "fai_int_rem", "fai_bce_unsound_panic"}.isdisjoint(on)
              and "fai_bce_unsound_panic" in shadow, "missing positive division proof or shadow")
        check(enabled["native"]["Scalars.divide"]["entry"]["params"] == ["i64"] * 3,
              "the raw offset, record, and divisor must use separate native arguments")
    elif name == "Searches":
        checks = enabled["native"]["Searches.repeat"]
        check(savings >= 30_000 and {"fai_make_data", "fai_make_compact2", "fai_reuse_compact2",
                                     "fai_apply_n", "fai_apply_one"}.isdisjoint(checks["imports"])
              and not any(n.startswith("Searches.repeat$loop$") for n in enabled["native"]),
              "the strict literal fold was not unrolled")
    elif name == "CallbackStorage":
        for counter in ("closureAllocations", "partialAllocations"):
            delta = disabled["counters"][counter] - enabled["counters"][counter]
            check(10_000 <= delta <= 10_010, f"{counter}: expected one confined callback per iteration")
        check(enabled["counters"]["closureAllocations"] >= 10_000,
              "a carried callback needs storage across iterations")
        check(enabled["counters"]["partialAllocations"] >= 2,
              "a returned partial must retain its argument")
    elif name == "CheckedIndices":
        for member in ("pivot", "mask", "repeated"):
            symbol = f"CheckedIndices.{member}"
            on = enabled["native"][symbol]["imports"]
            shadow = disabled["native"][symbol]["imports"]
            check("fai_array_index_panic" not in on and "fai_bce_unsound_panic" not in on
                  and "fai_bce_unsound_panic" in shadow, f"{symbol}: missing shadow check")
    elif name == "Construction":
        check(savings >= 199_900, "recursive construction failed to reuse the unique spines")
        for member in ("build", "bump", "expand", "earlier"):
            fn = enabled["native"][f"Construction.{member}"]
            check(fn["entry"]["name"] not in fn["imports"], f"{member}: recursive call remained")
    elif name == "VariantFields":
        fast = enabled["native"]["VariantFields.bump"]["imports"]
        slow = disabled["native"]["VariantFields.bump"]["imports"]
        check("fai_reuse_scalar" in fast and "fai_make_data_scalar" in slow and
              {"fai_box_float", "fai_reuse_scalar"}.isdisjoint(slow) and "fai_box_float" not in fast
              and savings >= 9999, "a shared initial sample must copy once and reuse subsequent cells")
    elif name == "WideFields":
        for result in (enabled, disabled):
            entry = result["native"]["WideFields.main"]["imports"]
            read = result["native"]["WideFields.read"]["imports"]
            check({"fai_make_data_scalar", "fai_apply_n", "fai_box_float"} <= set(entry),
                  "missing wide constructor or first-class application")
            check("fai_marshal_float" in read and {"fai_box_float", "fai_data_field"}.isdisjoint(read),
                  "wide Float reads must accept boxed slots without reboxing raw fields")
        fast = enabled["native"]["WideFields.read"]
        slow = disabled["native"]["WideFields.read"]
        check(fast["entry"]["params"] == ["i64", "i64"] and "fai_reuse" in fast["imports"]
              and slow["entry"]["params"] == ["i64"] and "fai_reuse" not in slow["imports"]
              and "fai_make_data" in slow["imports"], "missing reuse control for the five returned words")
    elif name == "OwnedReturns":
        check(savings >= 199_900, "missing result and payload allocation savings")
        for member, width in (("words", 8), ("choose", 4), ("both", 3), ("pair", 2)):
            symbol = f"{name}.{member}"
            on = enabled["native"][symbol]["entry"]
            off = disabled["native"][symbol]["entry"]
            check(on["returns"] == ["i64"] * width and on.get("tail", False) == (width > 2)
                  and off["returns"] == ["i64"], f"{symbol}: missing owned return or control")
    elif name == "State":
        on = enabled["native"]["State.make"]["entry"]
        off = disabled["native"]["State.make"]["entry"]
        check(on["name"].endswith("_p") and on["returns"] == ["i64", "i64"]
              and off["returns"] == ["i64"] and savings >= 999_900,
              "missing register transfer or state allocation savings")
    elif name == "RowCallbacks":
        for result in (enabled, disabled):
            check("RowCallbacks.key" in result["native"]
                  and len(result["native"]["RowCallbacks.key"]["entry"]["params"]) == 2,
                  "the named callback must receive its offset and record independently")
    elif name == "SequenceOrder":
        symbol = "fai_list_reverse_prefix"
        key = "SequenceOrder.repeat"
        check(symbol in enabled["native"][key]["imports"]
              and symbol not in disabled["native"][key]["imports"] and savings >= 120_000,
              "prefix reversal rebuilt a unique list")
        check("List.concat" not in enabled["native"] and "List.concatMap" not in enabled["native"]
              and "List.concat" in disabled["native"], "a fold materialized a flattened spine")
        check("SequenceOrder.neighbors" not in enabled["native"],
              "literal producer survived its single immediate fold")
    elif name == "TreeReaders":
        find = "TreeReaders.find"
        check("fai_data_peek" in enabled["native"][find]["imports"]
              and "fai_data_peek" not in disabled["native"][find]["imports"],
              "a scalar search must borrow its descendants only with the proof enabled")
        for result in (enabled, disabled):
            for member in (find, "TreeReaders.subtree"):
                body = result["native"][member]
                check(body["entry"]["name"] not in body["imports"], "recursive tree search left a call")
            check("fai_data_peek" not in result["native"]["TreeReaders.subtree"]["imports"],
                  "an escaping subtree must keep its own reference")
    else:
        loops = data.generated(enabled["native"])
        materialized = {"List.range", "List.filter", "List.map"}
        check(any(n.startswith("Ranges.count$loop$") for n in loops)
              and any(n.startswith("Ranges.length$loop$") for n in loops)
              and materialized.isdisjoint(enabled["native"])
              and materialized <= disabled["native"].keys() and savings >= 50_000,
              "missing range or count loop, or materialized filtered list")


def programs(root, seed, inputs, binaries, folder):
    """Require explicit answers, seed execution and independent candidate runs."""
    folder.mkdir()
    fixtures = root / "bootstrap/fixtures/qualification"
    check({p.stem for p in fixtures.glob("*.fai")} == CASES.keys(), "untested qualification fixture")
    negative = folder / "Negative.fai"
    negative.write_bytes(MISSING)
    error = rust_error(seed, negative)
    check(error["code"] == "FAI2008" and error["span"] == [36, 42], "seed diagnostic changed")
    result = {"error": error, "programs": {}, "generations": {}}
    for name, (expected, _) in CASES.items():
        path = fixtures / f"{name}.fai"
        seed_run(seed, path, expected)
        result["programs"][name] = {"source": compiler.file_digest(path), "answer": expected}
    # The seed specializes a local row at the first call. In the private
    # compiler the same saved callback can receive two different layouts.
    alternate = folder / "RowCallbacks.fai"
    original = (fixtures / alternate.name).read_bytes()
    before = b"{ a = -9, key = 22 }"
    check(original.count(before) == 1, "missing second callback layout")
    alternate.write_bytes(original.replace(before, b"{ key = 22, z = -9 }"))
    rejection = rust_errors(seed, alternate)
    positions = [list(match.span(1)) for match in re.finditer(rb"\(([a-z]+ right)\)", alternate.read_bytes())]
    check(len(positions) == 7 and all(d["code"] == "FAI3001" for d in rejection)
          and [d["span"] for d in rejection] == positions, "seed local row behavior changed")
    result["localRowExtension"] = {"source": compiler.file_digest(alternate), "seed": rejection}
    for generation, binary in binaries.items():
        print(f"Checking native programs with compiler {generation}", flush=True)
        tools = measure.workspace_tools(inputs, binary)
        check(diagnostic(tools, negative) == error, f"{generation}: different diagnostic")
        cases = {}
        for name, (expected, mode) in CASES.items():
            path = fixtures / f"{name}.fai"
            prefix = folder / f"{generation}-{name}"
            row = native(tools, prefix, path, expected)
            jit = tools.worker("run", prefix.with_suffix(".jit"), [path])
            check(jit["ok"] and jit["stdout"] == expected and not jit["stderr"],
                  f"{generation}: {name} JIT and native answers differ")
            if generation != "one":
                prior = result["generations"]["one"][name]
                for key in ("signatures", "locals", "objects", "executable", "native"):
                    check(row[key] == prior[key], f"{generation}: {name} {key} differs")
            if generation == "two":
                # Tools derives a cache name by replacing the work suffix.
                control = native(tools, folder / f"{generation}-{name}-disabled", path, expected, mode)
                controls(name, row, control)
                row["control"] = {mode: control}
            cases[name] = row
        expected = CASES["RowCallbacks"][0]
        prefix = folder / f"{generation}-independent-rows"
        row = native(tools, prefix, alternate, expected)
        jit = tools.worker("run", prefix.with_suffix(".jit"), [alternate])
        check(jit["ok"] and jit["stdout"] == expected and not jit["stderr"],
              f"{generation}: saved callback used the wrong field or repeated an initializer")
        if generation != "one":
            previous = result["generations"]["one"]["independentRows"]
            check(row["objects"] == previous["objects"] and row["executable"] == previous["executable"],
                  "different code for the same row-polymorphic calls")
        cases["independentRows"] = row
        result["generations"][generation] = cases
    return result


def refused(folder, inputs, compiler_exe):
    """Invoke a full build. A failed input must never reach the adapter or linker."""
    _, identity = tool_identity(compiler_exe, inputs.adapter, inputs.sdk)
    row, trace = inputs.toolchain(compiler_exe).execute(folder, inputs.command(identity))
    check(not row.get("ok") and not row.get("program") and not row.get("objects")
          and len(trace["tools"]) == 2 and not any((folder / "cache").iterdir())
          and not any((folder / "out").rglob("*.o")) and not (folder / "out/link.map").exists(),
          "rejected inputs reached native emission")
    return row, trace


def invalid_inputs(seed, inputs, producer, folder):
    folder.mkdir()
    missing = folder / "incomplete"
    shutil.copytree(inputs.sources, missing)
    (missing / "Main.fai").unlink()
    row, absent = refused(folder / "missing", replace(inputs, sources=missing), producer)
    check("/src/Main.fai" in row["error"], f"wrong missing source: {row['error']}")
    with tempfile.TemporaryDirectory(dir=folder) as tmp:
        kit = Path(tmp) / inputs.sdk.name
        shutil.copytree(inputs.sdk, kit)
        source = kit / "std/core/Prelude.fai"
        source.write_bytes(source.read_bytes() + b"\n// changed\n")
        row, sdk_trace = refused(folder / "modified", replace(inputs, sdk=kit), producer)
        check(row["error"] == "incompatible standard source: std/core/Prelude.fai",
              "compiler accepted unauthenticated standard sources")
    bad = b"\nlet invalid = 1 + true\n"
    invalid = inputs.edited(folder / "invalid", "Main.fai", b"module Main\n", b"module Main\n" + bad)
    row, trace = refused(folder / "error", invalid, producer)
    check(not scalar.validated(row)["ok"], "type error was not reported")
    control = folder / "Invalid.fai"
    control.write_bytes(b"module Main\n" + bad)
    expected = rust_error(seed, control)
    check(expected["code"] == "FAI3001" and len(row["diagnostics"]) == 1,
          "unexpected type diagnostic count or code")
    [error] = row["diagnostics"]
    check(error["path"] == "/src/Main.fai" and error["code"] == expected["code"]
          and error["span"] == expected["span"], f"wrong compiler diagnostic: {error}")
    inputs.verify()
    return {"missing": absent, "modifiedSdk": sdk_trace, "typeError": trace,
            "diagnostic": error, "reference": expected}


def changed_definition(base, modified, name):
    """Mutations below preserve the function's signature and its dependencies' ABI."""
    before, after = base["output"], modified["output"]
    check(before["executable"] != after["executable"] and before["signatures"] == after["signatures"]
          and before["objects"].keys() == after["objects"].keys(), "unexpected mutation reach")
    changed = [key for key, obj in before["objects"].items()
               if obj["object"] != after["objects"][key]["object"]]
    check(changed == [name], f"{name}: unexpected changed objects: {changed}")
    return {"name": name, "before": before["objects"][name], "after": after["objects"][name],
            "executable": after["executable"], "sources": modified["sources"]}


def mutations(seed, inputs, binaries, baseline, folder):
    folder.mkdir()
    producer = binaries["two"]
    negative = folder / "Negative.fai"
    negative.write_bytes(MISSING)
    original = measure.workspace_tools(inputs, producer)
    expected = rust_error(seed, negative)
    check(diagnostic(original, negative) == expected, "initial compiler diagnostic is incorrect")
    altered = inputs.edited(folder / "messages", "types/FunctionalQueries.fai", *MISSING_EDIT)
    exe, changed = altered.build(producer, folder / "message", detailed=False)
    first = changed_definition(baseline, changed, "FunctionalQueries.qualifiedIssue")
    actual = diagnostic(measure.workspace_tools(inputs, exe), negative)
    check(actual == {**expected, "message": "could not locate module `Absent` in scope"},
          "modified compiler did not produce the new diagnostic")
    source = folder / "Arithmetic.fai"
    source.write_bytes(ARITHMETIC)
    seed_run(seed, source, "42\n")
    normal = native(original, folder / "ordinary", source, "42\n")
    altered = inputs.edited(folder / "instructions", "codegen/ScalarMachine.fai",
                            b'| "+" -> Machine.Add', b'| "+" -> Machine.Sub')
    exe, changed = altered.build(producer, folder / "operation", detailed=False)
    # The private instruction selector is inlined into its single caller.
    second = changed_definition(baseline, changed, "ScalarMachine.binary")
    different = native(measure.workspace_tools(inputs, exe), folder / "changed", source, "38\n")
    check(normal["objects"]["Arithmetic.main"] != different["objects"]["Arithmetic.main"],
          "changed arithmetic did not reach the program entry")
    inputs.verify()
    return {"diagnostic": {**first, "reference": expected, "observed": actual},
            "helper": {**second, "reference": normal, "observed": different}}


def complete_suite(row, label):
    """A complete named suite ran every leaf under the requested property settings."""
    summary = row["summary"]
    check(row["schemaVersion"] == 2 and not row.get("focused", True)
          and row["seed"] == row["config"]["seed"] and row["notRun"] == 0
          and summary["named"] == summary["passed"] == summary["total"] == row["total"] == row["passed"]
          and all(summary[field] == 0 for field in ("examples", "properties", "errored", "skipped",
                                                   "listed", "failed", "crashed", "timedOut", "notRun",
                                                   "blocked", "filteredOut"))
          and all(all(event[k] == v for k, v in row["config"].items()) for event in row["events"]),
          f"{label}: incomplete named suite")


def seed_cases(reference):
    """Validate package-scoped seed IDs before comparing file-list compiler roots."""
    if reference.get("kind") == "seed-suites":
        reports = reference["reports"]
        check(reference["schemaVersion"] == 1 and reports, "missing per-source seed reports")
        expected, owners = set(), set()
        for path, item in reports.items():
            row = item["report"]
            complete_suite(row, path)
            cases = package_cases(row, "seed")
            check({f"tests/{module}.fai" for module, _, _ in cases} == {path},
                  f"{path}: test report from another source")
            owners.update(event["suite"].split(":")[1] for event in row["events"])
            expected.update(cases)
        check(len(owners) == 1, "seed reports disagree about their package and role")
        return expected
    return package_cases(reference, "seed")


def package_cases(reference, label):
    """Check the package role, file, group and leaf of each named case."""
    check(reference["schemaVersion"] == 2 and reference["ok"] and not reference["diagnostics"]
          and reference["config"] == {"seed": 42, "trials": 128, "maxSize": 100},
          f"{label} failed the compiler tests or used different generation settings")
    expected = set()
    owners = set()
    for case in reference["events"]:
        check(case["kind"] == "test" and case["status"] == "passed" and case["path"]
              and all(isinstance(part, str) and part for part in case["path"]),
              f"expected a passing named {label} case")
        suite = re.fullmatch(r"package:([a-f0-9]{64}):([A-Z][A-Za-z0-9_]*)", case["suite"])
        check(suite is not None, f"invalid {label} compiler suite: {case['suite']}")
        owner, module = suite.groups()
        owners.add(owner)
        source = {"file": f"tests/{module}.fai", "origin": "user"}
        check(case.get("source") == source
              and json.loads(case["id"]) == [source, case["suite"], "tests", case["path"]],
              f"{label} test identity disagrees with its declaration: {module}")
        identity = "".join(f"{len(piece)}:{piece}" for piece in case["path"])
        expected.add((module, identity, case["path"][-1]))
    check(len(owners) == 1, "expected one compiler test package and role")
    check(len(expected) == reference["total"] == len(reference["events"]) > 0,
          f"missing or duplicate {label} test")
    return expected


def seed_sources(project):
    tests = project / "tests"
    roots = sorted(p.relative_to(project).as_posix() for p in tests.rglob("*.fai"))
    check(roots and all(re.fullmatch(r"tests/[A-Z][A-Za-z0-9_]*\.fai", p) for p in roots),
          "expected one compiler suite per named test file")
    return roots


def suite_sites(path):
    """The private suites declare one literal test name per source line."""
    lines = rebuild.regular(path).read_text(encoding="utf-8").split("\n")
    declaration = re.compile(r'^[ \t]*(Test\.(test|property)) +("([^"\\]|\\.)*")')
    sites = {}
    for line, text in enumerate(lines, 1):
        match = declaration.match(text)
        if match:
            sites[line, match.start(1) + 1] = match[2], match[3]
    return sites


def declaration_sites(project, events):
    """Check the private compiler catalogue independently of both discovery implementations.

    Named examples and generated properties share the public event kind
    `test`. The compiler's test modules use one literal declaration per
    source line, so the reported location identifies which one actually ran.
    """
    rows, properties = [], []
    sources = seed_sources(project)
    check(sorted(events) == sources, "missing or extra compiler test roots")
    for path in sources:
        sites = suite_sites(project / path)
        check(sites, f"{path}: no named compiler tests")
        for event in events[path]:
            location = event["location"]
            key = location["line"], location["column"]
            check(all(type(n) is int and n > 0 for n in key) and key in sites,
                  f"{path}: missing or repeated compiler test site {key}")
            kind, literal = sites.pop(key)
            name = event["path"][-1]
            check(literal == json.dumps(name, ensure_ascii=False), f"{path}: test name differs at {key}")
            rows.append([path, *key, kind, event["path"]])
            if kind == "property":
                properties.append([Path(path).stem, name])
        check(not sites, f"{path}: unexecuted compiler test declarations: {sorted(sites)[:3]}")
    return {"sites": rebuild.digest(rows), "properties": sorted(properties)}


def suite_declarations(project, record):
    return declaration_sites(project, {path: item["report"]["events"]
                                       for path, item in record["reports"].items()})


def private_cases(project, report):
    """Check the Fai compiler's own suite against the declarations on disk."""
    complete_suite(report, project)
    cases = package_cases(report, "private")
    by_file = {}
    for event in report["events"]:
        path = event["source"]["file"]
        by_file.setdefault(path, []).append(event)
    declaration_sites(project, by_file)
    return cases


def run_private_suites(client, project, *, program=None):
    """Keep all compiler tests in one package request, each in its own supervised process."""
    args = [client, "--no-daemon", "--no-local", "--frozen", "--message-format=json",
            "-C", project, "test", "--deny-focused", "--seed", "42", "--count", "128",
            "--max-size", "100", "tests"]
    env = None if program is None else {**os.environ, "FAI_PERCEUS_PROGRAM": str(program)}
    result = subprocess.run(args, capture_output=True, timeout=7200, env=env)
    check(not result.stderr, f"private compiler stderr: {result.stderr[:600]!r}")
    check(result.stdout, f"private compiler exited {result.returncode} without a test report")
    report = json.loads(result.stdout)
    failed = [(e["path"], e["status"]) for e in report.get("events", []) if e["status"] != "passed"]
    check(result.returncode == 0 and report.get("ok") and not failed,
          f"private compiler exit {result.returncode}: {failed[:5]} {report.get('diagnostics', [])[:4]}")
    return private_cases(project, report)


def run_perceus(client, project, folder):
    """Use the installed package loader and complete standard library for both sides."""
    command = [client, "--no-local", "--no-daemon", "--frozen", "-C", project]
    subprocess.run([*command, "fmt", "--check"], check=True, timeout=120)
    with tempfile.TemporaryDirectory(dir=folder) as output:
        program = Path(output).resolve() / "measure"
        subprocess.run([*command, "build", "--bin", "measure", "--out", program],
                       check=True, timeout=300)
        cases = run_private_suites(client, project, program=rebuild.regular(program))
    print(f"Passed {len(cases):,} Fai tests of native allocation, retention and last use", flush=True)


def check_seed_reports(project, folder, record):
    """Require exactly one unmodified, successful seed invocation per test source."""
    roots = seed_sources(project)
    check(sorted(record["reports"]) == roots, "missing or extra seed test roots")
    outputs = {Path(source).with_suffix(suffix).name for source in roots for suffix in (".json", ".stderr")}
    check({p.name for p in (folder / "seed-reports").iterdir()} == outputs, "incomplete seed output directory")
    expected = seed_cases(record)
    for source in roots:
        path = folder / "seed-reports" / Path(source).with_suffix(".json").name
        entry = record["reports"][source]
        check(entry["exit"] == 0 and not rebuild.regular(path.with_suffix(".stderr")).read_bytes()
              and compiler.file_digest(rebuild.regular(path)) == entry["sha256"]
              and json.loads(path.read_bytes()) == entry["report"], f"altered seed report for {source}")
    return expected


def run_seed_suites(seed, project, folder):
    """Bound the number of independent lowered programs retained by the seed.

    Every invocation has the same frozen project and full test source scope.
    Only the selected test file changes. Focus is forbidden and the generator
    settings are explicit, so no test can change another file's selection.
    """
    dest = folder / "seed-reports"
    dest.mkdir()
    roots = seed_sources(project)
    args = [seed, "--no-daemon", "--no-local", "--frozen", "--message-format=json",
            "-C", project, "test", "--deny-focused", "--seed", "42", "--count", "128",
            "--max-size", "100"]
    deadline = time.monotonic() + 12_600

    def execute(source):
        path = dest / Path(source).with_suffix(".json").name
        left = deadline - time.monotonic()
        check(left > 0, "compiler seed suite deadline exceeded")
        try:
            result = subprocess.run([*args, source], capture_output=True, timeout=min(left, 1800))
        except subprocess.TimeoutExpired as error:
            path.write_bytes(error.stdout or b"")
            path.with_suffix(".stderr").write_bytes(error.stderr or b"")
            raise
        path.write_bytes(result.stdout)
        path.with_suffix(".stderr").write_bytes(result.stderr)
        check(result.returncode == 0 and not result.stderr,
              f"{source}: seed failed with exit {result.returncode}: {result.stderr[:400]!r}; see {path}")
        return {"sha256": compiler.file_digest(path), "exit": result.returncode,
                "report": json.loads(result.stdout)}

    reports = {}
    with ThreadPoolExecutor(max_workers=2) as workers:
        for source, result in zip(roots, workers.map(execute, roots), strict=True):
            reports[source] = result
            if len(reports) % 10 == 0 or len(reports) == len(roots):
                print(f"Seed suites: {len(reports)}/{len(roots)} files", flush=True)
    record = {"schemaVersion": 1, "kind": "seed-suites", "reports": reports}
    rebuild.write(folder / "seed.json", record)
    return check_seed_reports(project, folder, record)


def candidate_cases(report, expected):
    services.worker(report)
    compiled = report["compilation"]
    check(0 < compiled.get("retained", 0) <= 196_608 and compiled.get("work", {}).get("evictions") == 0,
          "compiler test suite exceeded the bounded working set")
    failures = [case for case in report["results"] if case["status"] != "passed"]
    check(report["ok"] and not failures and report["seed"] == 42 and report["trials"] == 128
          and report["maxSize"] == 100, f"candidate failed compiler tests: {failures[:2]}")
    actual = set()
    for case in report["results"]:
        module = Path(case["path"]).stem
        check(case["kind"] == "case" and case["subject"] == module + ".tests",
              f"unexpected compiler test root {case['subject']}")
        actual.add((module, case["id"], case["name"]))
    check(len(actual) == len(report["results"]) and actual == expected,
          f"compiler case identities differ: {sorted(actual ^ expected)[:4]}")


def suite_order(seed, report):
    """Verify path components and ordinals independently of the encoded test ID."""
    expected = []
    for source, item in sorted(seed["reports"].items()):
        for event in item["report"]["events"]:
            expected.append((source, event["ordinal"], event["path"]))
    actual = []
    for row in report["results"]:
        path = Path(row["path"])
        actual.append((f"{path.parent.name}/{path.name}", row["ordinal"], row["names"]))
    check(not report["focused"] and report["filtered"] == 0 and actual == expected,
          "seed and self-build disagree about compiler suite order or selection")


def discovery_control(execution, listing):
    """Compare the ordinary manifest worker against the projected one for every compiler suite."""
    services.worker(listing)
    check(listing["ok"] and not listing["focused"] and listing["filtered"] == 0
          and all(row["status"] == "listed" and not row["stdout"] for row in listing["results"]),
          "ordinary discovery failed or ran a compiler test")
    check(listing["compilation"]["work"]["evictions"] == 0
          and 0 < listing["compilation"]["retained"] <= 196_608, "ordinary discovery evicted compiler queries")
    for key in ("seed", "trials", "maxSize"):
        check(listing[key] == execution[key], f"different discovery {key}")
    check(services.semantic(execution["compilation"]) == services.semantic(listing["compilation"])
          and execution["compilation"]["warnings"] == listing["compilation"]["warnings"],
          "different compiler checks or warnings during discovery")
    def metadata(report):
        return [[row[k] for k in ("subject", "suite", "path", "span", "symbol", "source", "ordinal",
                                 "kind", "identity", "id", "names", "name")] for row in report["results"]]
    observed = metadata(execution)
    check(observed == metadata(listing), "projected discovery changed a compiler test or its location")
    regular, projected = listing["discoveryUnits"], execution["discoveryUnits"]
    check(regular.keys() == projected.keys() == {row["subject"] for row in execution["results"]}
          and all(type(regular[k]) is int and type(projected[k]) is int
                  and 0 < projected[k] <= regular[k] for k in regular)
          and regular != projected, "missing discovery units or no smaller worker image")
    return {"suites": len(regular), "smaller": sum(projected[k] < regular[k] for k in regular),
            "full": sum(regular.values()), "projected": sum(projected.values()),
            "metadata": rebuild.digest(observed)}


def run_suites(seed, project, folder, binaries, run):
    """Share only the frozen sources. Keep one complete Fai suite resident alongside the seed."""
    check(set(binaries) == {"one", "two", "three"}, "expected three compiler generations")
    with ThreadPoolExecutor(max_workers=1) as worker:
        print("Running compiler tests with the pinned seed", flush=True)
        reference = worker.submit(run_seed_suites, seed, project, folder)
        for key in ("one", "two", "three"):
            if reference.done():
                reference.result()
            print(f"Running the complete suite with compiler {key}", flush=True)
            run(key, binaries[key])
        print("Comparing the complete compiler suite with ordinary discovery", flush=True)
        run("listing", binaries["two"], "full-discovery", ("--list",))
        return reference.result()


def suites(root, seed, inputs, binaries, folder):
    folder.mkdir()
    project = folder / "compiler"
    shutil.copytree(inputs.sources, project / "src")
    for name in ("fai.toml", "fai.lock"):
        shutil.copyfile(rebuild.regular(root / "compiler" / name), project / name)
    for name in ("tests", "bench"):
        for file in sorted((root / "compiler" / name).rglob("*.fai")):
            target = project / file.relative_to(root / "compiler")
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(rebuild.regular(file), target)
    files = rebuild.inventory(project)
    roots = sorted((project / "tests").rglob("*.fai"))
    sources = [*services.compiler_files(folder), *roots]

    def run(key, exe, mode="default", options=()):
        args = [exe, "program", "test", mode, inputs.adapter, folder / key, inputs.sdk,
                "--deny-focused", "--timeout-ms", "120000", "--discovery-ms", "300000",
                "--seed", "42", "--trials", "128", "--size", "100", *options, *sources]
        result = subprocess.run(args, capture_output=True, timeout=7200)
        (folder / f"{key}.json").write_bytes(result.stdout)
        (folder / f"{key}.stderr").write_bytes(result.stderr)
        check(result.returncode == 0 and not result.stderr,
              f"{key}: exit {result.returncode}, worker output: {result.stderr[:300]!r}")

    cases = run_suites(seed, project, folder, binaries, run)
    seed_report = json.loads((folder / "seed.json").read_bytes())
    declarations = suite_declarations(project, seed_report)
    check({name for name, _, _ in cases} == {p.stem for p in roots},
          "compiler test suites missing from seed discovery")
    names = {}
    for key in ("one", "two", "three"):
        report = json.loads((folder / f"{key}.json").read_bytes())
        candidate_cases(report, cases)
        suite_order(seed_report, report)
        names[key] = {"results": rebuild.digest(report["results"]),
                      "units": rebuild.digest(report["discoveryUnits"]),
                      "semantics": rebuild.digest(services.semantic(report["compilation"]))}
        check(names[key] == names["one"], f"{key}: test or semantic observations differ")
    listing = json.loads((folder / "listing.json").read_bytes())
    control = discovery_control(json.loads((folder / "two.json").read_bytes()), listing)
    check(files == rebuild.inventory(project), "compiler tests altered their sources")
    return {"inputs": files, "count": len(cases), "identities": rebuild.digest(sorted(cases)),
            "declarations": declarations,
            "seedReport": compiler.file_digest(folder / "seed.json"),
            "candidates": names, "discovery": control}
