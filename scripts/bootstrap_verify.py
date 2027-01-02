"""Independent execution and negative controls for compiler generations."""

import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

from bootstrap_native import check, tool_identity
import bootstrap_rebuild as rebuild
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
    "AffineScores": ("17\n-3703369752137102833\n-3703369752137102833\n4097\n100000000\n4771183504\n"
                     "-19\n-1\n5902958103587056519\n1\n0\n11\n12\n146\n", "no-affine-recursion"),
    "BorrowedResults": ("1\n50000\nold7\n9223372036854775807\n0\n-9223372036854775808\nold7\n",
                        "no-borrowed-results"),
    "ChangingState": ("left\nright\nnext\nagain\nλ\ndone\n150\n-9223372036854775808\n"
                      "9221120237041090626\n-9223372036854775808\n", "no-loop-fields"),
    "OrderedDifference": ("predicate\nleft\nright\n5\n6\n9\n20\n20\n8194\n", "no-set-difference-list"),
    "OrderedList": ("seed\nsource\n2\n3\n4\n12\n13\n14\n1344\nseed\nsource\n0\n"
                    "callback\nseed\nsource\n0\ncallback\nseed\nsource\n12\n13\n14\n1344\n"
                    "-9223372036854775679\n-9223372036854775808\n131\n131\n42\n43\n"
                    "-9223372036854775808\n9221120237041090626\n9223372036854775807\nλ\n507904\n270\n",
                    "no-ordered-list-fold"),
    "PartialFold": ("prefix\nseed\nsource\n2\n3\n4\n12\n13\n14\n19\nprefix\nseed\nsource\n1\n"
                    "computed\nseed\nsource\n1\n253952\n9221120237041090626\n-9223372036854775808\n"
                    "-9223372036854775808\n9223372036854775807\n42\n42\n1\n125\n",
                    "no-partial-list-fold"),
    "ImmediateCalls": ("input\nfirst\nsecond\nstep\nabλ\nlater\nb\nb,a\n4097\n"
                       "-9223372036854775808\n9221120237041090626\n", "no-direct-prefix"),
    "HashEnumerations": ("1343160480\n", "no-hash-list-fold"),
    "MutualReturns": ("4196352\n6294531\n9223372036854775807\n-9223372036854775807\n", "no-return-contexts"),
    "ReturnVisits": ("4097\n9223372036846385152\n9223372036846385151\n-8390656\n4097\n1\n524800\n39\n9\n2\n3\n4\n",
                     "no-return-contexts"),
    "TextValidation": ("1\n0\n-1\n-6\n-1\n-200\n20000\n100\n", "no-fusion"),
    "MapArguments": ("30006\n6\n-9223372036854775808\n42\n42\n-9223372036854775808\n-9223372036854775808\n"
                     "λ🦀\nsource\n3\n4\n17\nprefix\n0\n27\n", "no-callbacks"),
    "EffectReturns": ("k42\nk4242k42\nk-9223372036854775808\n"
                      "k-9223372036854775808:-9223372036854775808\nk7\nk7k7\n"
                      "k8\nk9\nk8:k9\nk10\nk11\nk11:k10\n40000\n", "no-results"),
    "PermanentCalls": ("840000\n42\n43\n44\n", "no-static"),
    "TreeRotations": ("393984\n393984\n393984\n", "no-tokens"),
    "CursorOwners": ("-1\n-1\n9223372036854775807\n99999\n80000\n60000\n1\n2893\n2894\n"
                     "100000\n2895\n1\n2893\n", "no-native"),
    "PairStorage": ("100000\nfirst\nsecond\n136\nx1!!-9223372036854775807\n"
                    "x19223372036854775807\n", "no-native"),
    "SharedIntegers": ("0\n42\n0\n-2\n9223372036854775807\n-9223372036854775808\n"
                       "9223372036854775807\n20000\n", "no-constructors"),
    "SliceOwners": ("λab\nabc\na\nabc\nbc\nabcd\nλ\nerror\nerror\nab\nλ\nλb\n10000\n", "no-results"),
    "Utf8Windows": ("[λ]\ninvalid\n254\n[]\n[λx]\n[aλ]\ninvalid\n[aλb]\n"
                    "start\nend\nbuffer\n[λ]\n110000\n", "no-fusion"),
    "BranchFields": ("100000\n-2\n84\n42\n84\n42\n", "no-static"),
    "DecimalSlots": ("107788\n20\n23\n64\n1\n0\n4611686018427387904\n"
                     "bcdefghijklmnopqrstuvwxyz0123456\n1\n5\n", "no-stack"),
    "BufferLoops": ("5050\n0\n6\n30\n27\n-9223372036854775808\n-9223372036854775807\n"
                    "3.5\nλabλab\noriginal\nbxyxyxyxy\n305\n1234!\n53\n36\n111\n86\n50\n",
                    "no-loops"),
    "Affine": ("1\n2\n1\n2\n1\n0\n1\n1\n1\n0\n1\n1\n1\n1\n0\n2\n3\n3\n1\n", "no-loops"),
    "ArrayGrowth": ("-4\n-10000\n-8\n-30\n-30\n-31\n-8192\n41\n6\n-2\n83\n"
                    "9223372036854775807\n-9223372036854775808\n-1024\n-256\n", "no-native"),
    "ArrayLayouts": ("1\n1\n1\n1\n1\n-9223372036854775808\n1\n-9223372036854775808\n1\n"
                     "9223372036854775807\n42\n0\n1\n1\n12\n11\n0\n0\n1\n1\n1\n20000\n", "no-native"),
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
    "Suspensions": ("ready\ntick\ntick\n42\n17\n42\n105\n120\n-9223372036854775808\n"
                    "9221120237041090626\n21\n42\n42\n50005000\n", "no-suspensions"),
    "CheckedIndices": ("5\n-4\n-3\n-1\n5\n-1\n42\n-1\n9\n-2\n3\n0\n0\n63\n-1\n"
                       "9223372036854775807\n-1\n4611686018427387903\n0\n15\n4\n0\n", "shadow-bounds"),
    "Construction": ("10000100000\n250500\n125250\n14999950000\n1\n2\n3\n6\n"
                     "3\n13\n2\n12\n1\n11\n42\n", "no-reuse"),
    "VariantFields": ("item1:10002.0\nitem1:2.0\n-9223372036854775808:9221120237041090626\n"
                      "9221120237041090626:-9223372036854775808\nequal\ndistinct\n3000\n", "no-reuse"),
    "WideFields": ("same\n", "no-reuse"),
    "OwnedReturns": ("9223372036854775807\n-9223372036854775808:-9223372036854775808\n"
                     "same\n42:17:17!\nerror:17\n17:17\n17:17\n42\n171717\n"
                     "last\nvalue\n42:value:last\n2100000\n", "no-results"),
    "ParameterizedResults": ("9223372036854775807\nerror -9223372036854775808\nmissing\ndistinct\nλ\nready\n"
                             "mapper\ninput\nsuccess\n42\nmapper\ninput\nerror 41\n"
                             "mapper\ninput\n41\nmapper\ninput\nfailure\nrecovered 42\n"
                             "2\npair:9223372036854775807\nbits\nnone\n9223372036854775807\n"
                             "λ:9221120237041090561/-9223372036854775808\n"
                             "price:-9223372036854775808\nerror:7\n6293505\n",
                             "no-parameterized-results"),
    "Ranges": ("lo\nhi\n1\n2\n3\n6\n0\n4\n1\n50000\n", "no-fusion"),
    "Recursion": ("46368\n253\n2\n1\n2\n3\n312\n42\n-9223372036854775807\n8\n"
                  "0.125\n3\n2\n1\n0\n1\n2\n", "no-inline"),
    "Iterations": ("4.0\n6.0\n3.0\n1.0\n3.0\n6.0\n0\n10003.0\n-9223372036854775807\n"
                   "-9223372036854775806\n0.25\n-9223372036854775808\n1.5\n30015\n4\n9\n14\n19\n53\n",
                   "no-fusion"),
    "OptionalTuples": ("-1\n-1\n43\n100020000\nkept:0kept\nλ!!:0λ!!\n"
                       "1\n2\n12\n12\n3\n4\n14\n14\n0\n0\n14\n", "no-constructors"),
    "RowCallbacks": ("42\n42\n42\n42\n42\n84\nonce\n82\n", "no-inline"),
    "TreeReaders": ("9223372036854775807\n42\n-9223372036854775808\n-1\n-1\n3\n1\n-1\n-1\n-4611686018427387905\n"
                    "4611686018427387946\n2\n200000\n-1\n199998\n10\n20\n30\n", "no-borrow"),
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


def producer_error(seed, file):
    args = [seed, "--no-daemon", "--no-local", "--offline", "--message-format=json",
            "check", "--no-examples", file]
    result = subprocess.run(args, capture_output=True, timeout=120)
    check(result.returncode == 1, "seed accepted the negative control")
    [error] = json.loads(result.stdout)["diagnostics"]
    check(error["severity"] == "error", "expected a producer error")
    return {"code": error["code"], "message": error["message"],
            "span": [error["primary"]["byteStart"], error["primary"]["byteEnd"]]}


def diagnostic(tools, file):
    args = [tools.candidate, "program", "check", tools.sdk, file]
    row = services.validated(json.loads(subprocess.check_output(args, timeout=180)))
    check(not row["ok"] and len(row["diagnostics"]) == 1, "missing diagnostic control")
    observed = dict(row["diagnostics"][0])
    check(observed.pop("path") == str(file), "diagnostic points to the wrong source")
    return observed


def check_run(client, file, expected):
    args = [client, "--no-daemon", "--no-local", "--offline", "run", file]
    response = subprocess.run(args, capture_output=True, timeout=150)
    check(response.returncode == 0 and response.stdout == expected.encode() and not response.stderr,
          f"unexpected run result for {file.name}: exit {response.returncode}, "
          f"{response.stdout!r} {response.stderr[:300]!r}")


def native(tools, folder, file, expected, mode="default"):
    row = services.build(tools, folder, [file], mode)
    output, usage = services.execute(row["program"])
    check(output == expected.encode(), f"unexpected {mode} result for {file.name}: {output!r}")
    return {"executable": compiler.file_digest(Path(row["program"])), "output": output.decode(),
            "objects": {o["name"]: compiler.file_digest(Path(o["object"])) for o in row["objects"]},
            "signatures": rebuild.digest(row["signatures"]), "locals": rebuild.digest(row["locals"]),
            "native": services.shapes(row, ownership=True), **usage}


APPLICATIONS = {"fai_apply_one", "fai_apply_n", "fai_apply_one_borrowed", "fai_apply_n_borrowed"}


def controls(name, enabled, disabled):
    check(enabled["signatures"] == disabled["signatures"] and enabled["locals"] == disabled["locals"],
          f"{name}: control changed inference")
    savings = disabled["counters"]["allocations"] - enabled["counters"]["allocations"]
    if name == "AffineScores":
        for symbol in ("chunks", "power", "bound"):
            code = "AffineScores." + symbol
            direct, control = (run["native"][code] for run in (enabled, disabled))
            check(direct["entry"] == control["entry"] and direct["selfCalls"] == 0 and control["selfCalls"] == 1,
                  f"{code}: expected an unchanged entry and a private loop")
        check(enabled["native"]["AffineScores.ordered"] == disabled["native"]["AffineScores.ordered"],
              "a delayed effect must keep its original call")
        check(savings >= 2 * 4097, "neither retained input scan should need return cells")
    elif name == "BorrowedResults":
        getter = "BorrowedResults.Store.read"
        probe = "BorrowedResults.Reader.matches"
        keep = "BorrowedResults.Reader.replace"
        normal = disabled["native"][getter]["entry"]["name"]
        for case, lent in ((enabled, True), (disabled, False)):
            code = case["native"]
            check(code[getter]["entry"]["name"] == normal and normal in code[keep]["imports"],
                  "a result used after replacement must use the ordinary entry")
            check((normal not in code[probe]["imports"]) == lent
                  and code[probe]["dupCalls"] == (0 if lent else 1)
                  and code[probe]["dropCalls"] == (0 if lent else 2),
                  "the reader must borrow both the result and its field only when enabled")
        check(savings == 0 and enabled["counters"]["arrayCopies"] == disabled["counters"]["arrayCopies"],
              "borrowing an accessor result changed allocation or update behavior")
    elif name == "ChangingState":
        make = {"fai_make_compact1", "fai_make_compact3"}
        for symbol in ("step", "ordered"):
            key = f"ChangingState.{symbol}"
            body, control = (run["native"][key] for run in (enabled, disabled))
            check(body["entry"] == control["entry"] and body["selfCalls"] == control["selfCalls"] == 0,
                  f"{key}: expected a private loop with an unchanged calling convention")
            check("fai_take_fields" in body["imports"] and make.isdisjoint(body["imports"])
                  and make <= set(control["imports"]), f"{key}: expected only the initial field transfer")
        check(enabled["objects"]["ChangingState.save"] == disabled["objects"]["ChangingState.save"],
              "retaining the old state must preserve the ordinary constructor")
        check(savings >= 2 * 4097 + 8192 + 8193, "a loop transition still built a state cell")
    elif name == "OrderedDifference":
        ordinary = {"Set.difference", "Set.toList"}
        check(ordinary.isdisjoint(enabled["native"]) and ordinary <= disabled["native"].keys()
              and "Set.differenceList" in enabled["native"] and "Set.differenceList" not in disabled["native"],
              "only the enabled program should use the ordered difference worker")
        traversal = enabled["native"]["Set.toListOnto"]["entry"]["name"]
        check(traversal in enabled["native"]["Set.differenceList"]["imports"],
              "an empty exclusion must reach the plain traversal directly")
        check(savings >= 8 * 4097, "equal trees should require no temporary split results")
    elif name == "OrderedList":
        for direct, run in ((True, enabled), (False, disabled)):
            native = run["native"]
            fold = native["List.foldl"]["entry"]["name"]
            mapped = native["List.map"]["entry"]["name"]
            calls = native["OrderedList.ordered"]["imports"]
            check(mapped in calls and (fold in calls) != direct
                  and fold in native["OrderedList.computed"]["imports"],
                  "the computed callback and effectful producer require separate library calls")
            loops = [unit for key, unit in native.items() if key.startswith("OrderedList.floats$loop$")]
            check(len(loops) == int(direct) and (fold in native["OrderedList.floats"]["imports"]) != direct,
                  "only the enabled build should specialize the materialized Float fold")
            if direct:
                check((APPLICATIONS | {"fai_data_field", "fai_box_float"}).isdisjoint(loops[0]["imports"]),
                      "the generated fold must read compact links and keep the Float accumulator unboxed")
        check(savings >= 32 * 1024, "the fold must avoid a Float result box per step")
    elif name == "PartialFold":
        for direct, run in ((True, enabled), (False, disabled)):
            native = run["native"]
            fold = native["List.foldl"]["entry"]["name"]
            check(fold in native["PartialFold.computed"]["imports"],
                  "a computed prefix must retain its application")
            iterations = [key for key in native if key.startswith("PartialFold.delayed$loop$")]
            check(len(iterations) == int(direct) and fold in native["PartialFold.delayed"]["imports"],
                  "only the current binding can be carried directly; the earlier closure must survive")
            saved = [unit for key, unit in native.items() if key.startswith("PartialFold.scaled$loop$")]
            check(len(saved) == int(direct) and (fold in native["PartialFold.scaled"]["imports"]) != direct,
                  "only the enabled build should pass the saved prefix to a worker")
            if direct:
                check(native["PartialFold.shift"]["entry"]["name"] in saved[0]["imports"]
                      and (APPLICATIONS | {"fai_box_float"}).isdisjoint(saved[0]["imports"]),
                      "the worker must call the existing entry with raw Float inputs")
        check(savings >= 32 * 1024, "a saved Float prefix should keep the result in a register")
    elif name == "ImmediateCalls":
        for direct, run in ((True, enabled), (False, disabled)):
            native = run["native"]
            join = native["ImmediateCalls.join"]["entry"]["name"]
            check((join in native["ImmediateCalls.order"]["imports"]) == direct,
                  "the two evaluated arguments should reach the consuming entry in order")
            advance = native["ImmediateCalls.advance"]["entry"]["name"]
            imports = native["ImmediateCalls.repeat"]["imports"]
            check((advance in imports) == direct and APPLICATIONS.isdisjoint(imports) == direct,
                  "only a completed pipe should return both components by direct call")
        check(savings >= 4097, "the direct call should avoid a result tuple per iteration")
    elif name == "HashEnumerations":
        def scans(run):
            return {key for key in run["native"] if key.startswith("HashEnumerations.scan$loop$")}

        loops = scans(enabled)
        check(len(loops) == 4 and scans(disabled) == loops
              and all(APPLICATIONS.isdisjoint(run["native"][key]["imports"])
                      for run in (enabled, disabled) for key in loops),
              "both builds must keep all four specialized fold callbacks")
        enumerators = {"HashDict.toList", "HashSet.toList"}
        check(enumerators.isdisjoint(enabled["native"]) and enumerators <= disabled["native"].keys(),
              "only the control should materialize the hash enumerations")
        # Each round removes four list links and two tuples per live key.
        check(savings == 16 * 4097 * 6, "expected all four spines and both dictionary pair allocations")
    elif name == "MutualReturns":
        for left, right in (("weight", "forest"), ("eval", "difference")):
            names = ["MutualReturns." + key for key in (left, right)]
            for on, run in ((True, enabled), (False, disabled)):
                a, b = (run["native"][name] for name in names)
                check((a["entry"]["name"] in b["imports"]) != on
                      and (b["entry"]["name"] in a["imports"]) != on,
                      f"{left}, {right}: unexpected sibling calls")
                if on:
                    check(a["selfCalls"] == b["selfCalls"] == 0, "a recursive call survived the group")
    elif name == "ReturnVisits":
        for member in ("value", "height", "run", "combine", "count", "any", "nested", "difference"):
            key = "ReturnVisits." + member
            on, off = (run["native"][key] for run in (enabled, disabled))
            check(on["selfCalls"] == 0 and off["selfCalls"] > 0,
                  f"{key}: expected private jumps and an ordinary recursive control")
        check(enabled["native"]["ReturnVisits.difference"]["dupCalls"] == 2,
              "missing cursor or sibling acquisition on retained traversal overflow")
        # Height can hold its first 32 shared forks in the frame. The first
        # evaluation starts with a unique Sum, so its remaining shared path
        # follows a heap link. The second evaluation consumes the input.
        check(savings == -(4096 - 32 + 4096), "unexpected shared return storage")
    elif name == "TextValidation":
        on = enabled["native"]["TextValidation.inspect"]["imports"]
        off = disabled["native"]["TextValidation.inspect"]["imports"]
        check("fai_string_bytes_all_table" in on and "fai_string_bytes_all_table" not in off
              and savings >= 20_000, "valid text must avoid allocating the UTF-8 buffer")
    elif name == "MapArguments":
        for member in ("repeat", "floats", "labels"):
            # The integer loop also has an Array.sum worker. Identify the
            # mapped callback by the indirect invocation in the control.
            workers = [key for key, fn in disabled["native"].items()
                       if key.startswith(f"MapArguments.{member}$loop$") and APPLICATIONS.intersection(fn["imports"])]
            check(len(workers) == 1 and workers[0] in enabled["native"]
                  and APPLICATIONS.isdisjoint(enabled["native"][workers[0]]["imports"]),
                  f"{member}: a partially applied scalar must use the direct callback")
        check(savings >= 40_000, "the Float map must avoid boxing its arguments and results")
    elif name == "PermanentCalls":
        partials = disabled["counters"]["partialAllocations"] - enabled["counters"]["partialAllocations"]
        check(partials >= 20_000 and savings >= 60_000, "permanent closures or their saved arguments allocated")
        for member in ("fixed", "eight", "nested"):
            key = "PermanentCalls." + member
            check(APPLICATIONS.isdisjoint(enabled["native"][key]["imports"])
                  and not APPLICATIONS.isdisjoint(disabled["native"][key]["imports"]),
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
    elif name == "Utf8Windows":
        on = enabled["native"]["Utf8Windows.measure"]["imports"]
        off = disabled["native"]["Utf8Windows.measure"]["imports"]
        check("fai_bytes_text_raw_borrowed" in on and "fai_bytes_slice_raw_borrowed" in off
              and savings >= 10_000, "invalid UTF-8 windows must avoid temporary byte buffers")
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
            entry = run["native"]["BranchFields.eval"]
            # Each branch transfers its children into a pending cell.
            # The verified final transfer releases the empty cell directly.
            check("fai_reset_fields" in entry["imports"] and "fai_data_field" not in entry["imports"]
                  and "fai_free" in entry["imports"] and entry["selfCalls"] == entry["dupCalls"] == 0,
                  "recursive branch lost its reusable child transfers")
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
        conflict = enabled["native"]["Affine.conflict"]
        check(conflict["dupCalls"] == conflict["dropCalls"] == conflict["selfCalls"] == 0,
              "the compared list head should remain under the borrowed cursor")
    elif name == "ArrayGrowth":
        required = {"fai_pool_heads", "fai_alloc_array", "fai_note_alloc", "fai_allocation_size_panic"}
        entry = "ArrayGrowth.build"
        check(required | {"fai_free", "fai_array_push"} <= set(enabled["native"][entry]["imports"])
              and required.isdisjoint(disabled["native"][entry]["imports"]),
              "missing checked integer growth or shared fallback")
        check(enabled["counters"]["arrayCopies"] == 1, "a shared prefix must be copied just once")
    elif name == "ArrayLayouts":
        scan = enabled["native"]["ArrayLayouts.countFlags"]
        mark = enabled["native"]["ArrayLayouts.markFlags"]
        check(scan["dupCalls"] == mark["dropCalls"] == 0
              and "fai_array_set" in mark["imports"],
              "immediate array slots must keep only the shared store fallback")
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
        # The constructors have compact uniform slots even when Key's
        # parameter is generic. The load is direct on both paths. Only an
        # owned result needs to acquire a reference after the load.
        dynamic = {"fai_data_peek", "fai_data_field"}
        check(dynamic.isdisjoint(on | off) and "fai_dup" not in on and "fai_dup" in off
              and enabled["native"][symbol]["dupCalls"] == 0 and disabled["native"][symbol]["dupCalls"] == 4
              and {"fai_equal_borrowed", "fai_string_length_borrowed"} <= on & off,
              "expected the array and the nested fields to keep a single root owner")
        for result, expected in ((enabled, 2), (disabled, 4)):
            reader = result["native"]["BorrowedSlots.reader"]
            captures = set(reader["imports"])
            check(dynamic.isdisjoint(captures) and {"fai_make_closure", "fai_dup"} <= captures
                  and reader["dupCalls"] == expected,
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
        for key, apply in (("walk", "fai_apply_one"), ("fold", "fai_apply_n")):
            fn = f"CallbackEntries.{key}"
            on, off = enabled["native"][fn], disabled["native"][fn]
            check(on["blocks"] > off["blocks"] and enabled["objects"][fn] != disabled["objects"][fn],
                  f"{key}: missing invariant callback guard")
            check(APPLICATIONS.intersection(on["imports"]) == {apply + "_borrowed"}
                  and APPLICATIONS.intersection(off["imports"]) == {apply}
                  and on["dupCalls"] == 0 and off["dupCalls"] == 1,
                  f"{key}: the retained callback must avoid one duplicate on the fallback path")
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
                                     *APPLICATIONS}.isdisjoint(checks["imports"])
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
    elif name == "Suspensions":
        for member in ("step", "saved", "wide", "change"):
            symbol = f"Suspensions.{member}"
            on, off = (run["native"][symbol] for run in (enabled, disabled))
            check("fai_make_closure" not in on["imports"] and "fai_make_closure" in off["imports"],
                  f"{symbol}: expected an embedded environment and an ordinary closure control")
        for member in ("wider", "extra", "supplied", "shared", "expose"):
            symbol = f"Suspensions.{member}"
            check(enabled["objects"][symbol] == disabled["objects"][symbol],
                  f"{symbol}: ordinary storage or projection changed")
        closures = disabled["counters"]["closureAllocations"] - enabled["counters"]["closureAllocations"]
        check(closures >= 10_000 and savings >= 10_000,
              "the resumable calculation must save one closure and one allocation per step")
    elif name == "CheckedIndices":
        for member in ("pivot", "mask", "repeated"):
            symbol = f"CheckedIndices.{member}"
            on = enabled["native"][symbol]["imports"]
            shadow = disabled["native"][symbol]["imports"]
            check("fai_array_index_panic" not in on and "fai_bce_unsound_panic" not in on
                  and "fai_bce_unsound_panic" in shadow, f"{symbol}: missing shadow check")
        loops = [key for key in enabled["native"] if key.startswith("CheckedIndices.twice$loop$")]
        check(len(loops) == 3, "expected a materialized range and two traversals")
        owner = set(enabled["native"]["CheckedIndices.twice"]["imports"])
        shadow = set(disabled["native"]["CheckedIndices.twice"]["imports"])
        check({"fai_free", "fai_drop"} <= owner and "fai_bce_unsound_panic" not in owner
              and {"fai_free", "fai_drop", "fai_bce_unsound_panic"} <= shadow,
              "expected guarded release and a separate shadow check in the range owner")
        for key in loops:
            check(not enabled["native"][key]["imports"]
                  and "fai_bce_unsound_panic" in disabled["native"][key]["imports"],
                  f"{key}: expected a call-free loop with shadow checks in the control")
        dot = "CheckedIndices.dot"
        check("fai_array_index_panic" in enabled["native"][dot]["imports"]
              and "fai_bce_unsound_panic" in disabled["native"][dot]["imports"],
              "the second array still needs its own length check")
        advance = enabled["native"]["CheckedIndices.advance"]
        check(advance["dropCalls"] == 0 and "fai_array_set" in advance["imports"]
              and {"fai_box_int", "fai_equal_borrowed"}.isdisjoint(advance["imports"]),
              "a proven row update needs only the shared-buffer fallback")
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
    elif name == "EffectReturns":
        for member, width in (("readRow", 4), ("pair", 2)):
            symbol = f"{name}.{member}"
            on = enabled["native"][symbol]["entry"]
            off = disabled["native"][symbol]["entry"]
            check(on["returns"] == ["i64"] * width and off["returns"] == ["i64"],
                  f"{symbol}: erased callback effect changed the result layout")
        check(savings >= 39_900, "expected a result and triple per iteration without splitting")
    elif name == "OwnedReturns":
        check(savings >= 199_900, "missing result and payload allocation savings")
        for member, width in (("words", 8), ("choose", 4), ("both", 3), ("pair", 2)):
            symbol = f"{name}.{member}"
            on = enabled["native"][symbol]["entry"]
            off = disabled["native"][symbol]["entry"]
            check(on["returns"] == ["i64"] * width and on.get("tail", False) == (width > 2)
                  and off["returns"] == ["i64"], f"{symbol}: missing owned return or control")
    elif name == "ParameterizedResults":
        maps = {"Result.map", "Result.mapError"}
        check(maps.isdisjoint(enabled["native"]) and maps <= disabled["native"].keys(),
              "compatible maps should transfer the existing Result payload")
        for run, width in ((enabled, 2), (disabled, 1)):
            native = run["native"]
            entry = native["ParameterizedResults.Source.read"]["entry"]
            check(entry["returns"] == ["i64"] * width
                  and entry["name"] in native["ParameterizedResults.sum"]["imports"],
                  "the direct reading and its caller must use the same Result convention")
            tree = native["ParameterizedResults.Source.select"]["entry"]
            check(tree["returns"] == ["i64"] * width
                  and tree["name"] in native["ParameterizedResults.indexed"]["imports"],
                  "the recursive index and dictionary must travel intact with their tag")
            split = native["ParameterizedResults.Source.mapSplit"]["entry"]
            check(split["returns"] == ["i64"] * (3 if width == 2 else 1),
                  "mapping the success must preserve the split error")
            for member in ("send", "choose"):
                check(native[f"ParameterizedResults.Source.{member}"]["entry"]["returns"] == ["i64"],
                      f"{member}: a generic or callback-bearing result must stay boxed")
        check(savings >= 4097, "expected one fewer outer Result per reading")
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
        # Only the returned Int needs a guarded box acquisition. Without
        # the root loan, both subtrees and the key need owners too.
        dynamic = {"fai_data_peek", "fai_data_field"}
        for result, suffix, expected in ((enabled, "_ib_n", 1), (disabled, "_iv_n", 4)):
            search = result["native"][find]
            check(search["entry"]["name"].endswith(suffix) and dynamic.isdisjoint(search["imports"])
                  and search["dupCalls"] == expected,
                  "a scalar search must borrow its descendants only with the proof enabled")
            for member in (find, "TreeReaders.subtree"):
                body = result["native"][member]
                check(body["entry"]["name"] not in body["imports"], "recursive tree search left a call")
            escaping = result["native"]["TreeReaders.subtree"]
            check(dynamic.isdisjoint(escaping["imports"]) and escaping["dupCalls"] == 3,
                  "an escaping subtree must keep its own reference")
        search = enabled["native"][find]
        check(search["dropCalls"] == 0 and "fai_box_int" not in search["imports"],
              "a successful search must transfer the original word without discarding it")
    elif name == "Ranges":
        materialized = {"List.range", "List.filter", "List.map"}
        check(any(n.startswith("Ranges.count$loop$") for n in enabled["native"])
              and any(n.startswith("Ranges.length$loop$") for n in enabled["native"])
              and materialized.isdisjoint(enabled["native"])
              and materialized <= disabled["native"].keys() and savings >= 50_000,
              "missing range or count loop, or materialized filtered list")
    else:
        raise ValueError(f"missing native control for {name}")


def workspace_tools(inputs, binary):
    _, identity = tool_identity(binary, inputs.adapter, inputs.sdk)
    return services.Tools(binary, inputs.adapter, inputs.sdk, identity, "/usr/bin/cc",
                          tuple(inputs.metadata["nativeFlags"]))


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
    original = workspace_tools(inputs, producer)
    expected = producer_error(seed, negative)
    check(diagnostic(original, negative) == expected, "initial compiler diagnostic is incorrect")
    altered = inputs.edited(folder / "messages", "types/FunctionalQueries.fai", *MISSING_EDIT)
    exe, changed = altered.build(producer, folder / "message", detailed=False)
    first = changed_definition(baseline, changed, "FunctionalQueries.qualifiedIssue")
    actual = diagnostic(workspace_tools(inputs, exe), negative)
    check(actual == {**expected, "message": "could not locate module `Absent` in scope"},
          "modified compiler did not produce the new diagnostic")
    source = folder / "Arithmetic.fai"
    source.write_bytes(ARITHMETIC)
    check_run(seed, source, "42\n")
    normal = native(original, folder / "ordinary", source, "42\n")
    altered = inputs.edited(folder / "instructions", "codegen/ScalarMachine.fai",
                            b'| "+" -> Machine.Add', b'| "+" -> Machine.Sub')
    exe, changed = altered.build(producer, folder / "operation", detailed=False)
    # The private instruction selector is inlined into its single caller.
    second = changed_definition(baseline, changed, "ScalarMachine.binary")
    different = native(workspace_tools(inputs, exe), folder / "changed", source, "38\n")
    check(normal["objects"]["Arithmetic.main"] != different["objects"]["Arithmetic.main"],
          "changed arithmetic did not reach the program entry")
    inputs.verify()
    return {"diagnostic": {**first, "reference": expected, "observed": actual},
            "helper": {**second, "reference": normal, "observed": different}}


def complete_suite(row, label):
    """A complete named suite ran every leaf under the requested property settings."""
    summary = row["summary"]
    check(row["schemaVersion"] == 2 and row["ok"] and not row["diagnostics"] and not row.get("focused", True)
          and row["config"] == {"seed": 42, "trials": 128, "maxSize": 100}
          and row["seed"] == row["config"]["seed"] and row["notRun"] == 0
          and summary["named"] == summary["passed"] == summary["total"] == row["total"] == row["passed"]
          and all(summary[field] == 0 for field in ("examples", "properties", "errored", "skipped",
                                                   "listed", "failed", "crashed", "timedOut", "notRun",
                                                   "blocked", "filteredOut"))
          and all(all(event[k] == v for k, v in row["config"].items()) for event in row["events"]),
          f"{label}: incomplete named suite")


def private_cases(project, report):
    """Check the package role, file, group and source location of each named case."""
    complete_suite(report, project)
    cases = set()
    owners = set()
    by_file = {}
    for case in report["events"]:
        check(case["kind"] == "test" and case["status"] == "passed" and case["path"]
              and all(isinstance(part, str) and part for part in case["path"]),
              f"{project}: expected a passing named case")
        suite = re.fullmatch(r"package:([a-f0-9]{64}):([A-Z][A-Za-z0-9_]*)", case["suite"])
        check(suite is not None, f"invalid compiler suite: {case['suite']}")
        owner, module = suite.groups()
        owners.add(owner)
        source = {"file": f"tests/{module}.fai", "origin": "user"}
        check(case.get("source") == source
              and json.loads(case["id"]) == [source, case["suite"], "tests", case["path"]],
              f"test identity disagrees with its declaration: {module}")
        cases.add((module, tuple(case["path"])))
        by_file.setdefault(source["file"], []).append(case)
    check(len(owners) == 1, "expected one compiler test package and role")
    check(len(cases) == report["total"] == len(report["events"]) > 0, f"{project}: missing or duplicate test")
    declaration_sites(project, by_file)
    return cases


def suite_sources(project):
    tests = project / "tests"
    roots = sorted(p.relative_to(project).as_posix() for p in tests.rglob("*.fai"))
    check(roots and all(re.fullmatch(r"tests/[A-Z][A-Za-z0-9_]*\.fai", p) for p in roots),
          "expected one compiler suite per named test file")
    return roots


def source_contracts(directory):
    """Locate top-level contracts in the tracked source layout, using UTF-8 byte offsets."""
    for path in sorted(directory.rglob("*.fai")):
        if not path.is_file() or ".fai" in path.relative_to(directory).parts:
            continue
        for declaration in re.finditer(rb"^(example|forall)(?=:| )", path.read_bytes(), re.M):
            yield path, declaration.start(), declaration[1].decode()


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
    """Check the compiler test catalogue independently of suite discovery.

    Named examples and generated properties share the public event kind
    `test`. The compiler's test modules use one literal declaration per
    source line, so the reported location identifies which one actually ran.
    """
    sources = suite_sources(project)
    check(sorted(events) == sources, "missing or extra compiler test roots")
    for path in sources:
        sites = suite_sites(project / path)
        check(sites, f"{path}: no named compiler tests")
        for event in events[path]:
            location = event["location"]
            key = location["line"], location["column"]
            check(all(type(n) is int and n > 0 for n in key) and key in sites,
                  f"{path}: missing or repeated compiler test site {key}")
            _, literal = sites.pop(key)
            name = event["path"][-1]
            check(literal == json.dumps(name, ensure_ascii=False), f"{path}: test name differs at {key}")
        check(not sites, f"{path}: unexecuted compiler test declarations: {sorted(sites)[:3]}")


def run_private_suites(client, project, *, program=None, junit=None, report_path=None):
    """Keep all compiler tests in one package request, each in its own supervised process."""
    args = [client, "--no-daemon", "--no-local", "--frozen", "--message-format=json",
            "-C", project, "test", "--deny-focused", "--seed", "42", "--count", "128",
             "--max-size", "100"]
    env = {**os.environ, "FAI_TEST_DISCOVERY_TIMEOUT_MS": "300000"}
    if program is not None:
        env["FAI_PERCEUS_PROGRAM"] = str(program)
    if junit is not None:
        args.extend(["--junit", junit])
    result = subprocess.run([*args, "tests"], capture_output=True, timeout=7200, env=env)
    check(not result.stderr, f"private compiler stderr: {result.stderr[-5000:]!r}")
    check(result.stdout, f"private compiler exited {result.returncode} without a test report")
    try:
        report = json.loads(result.stdout)
    except ValueError as error:
        raise ValueError(f"{project}: invalid test report on exit {result.returncode}: "
                         f"{result.stdout[-500:]!r}") from error
    failed = [(e["path"], e["status"]) for e in report.get("events", []) if e["status"] != "passed"]
    check(result.returncode == 0 and report.get("ok") and not failed,
          f"private compiler exit {result.returncode}: {failed[:5]} {report.get('diagnostics', [])[:4]}")
    cases = private_cases(project, report)
    if report_path is not None:
        report_path.write_bytes(result.stdout)
    return cases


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
