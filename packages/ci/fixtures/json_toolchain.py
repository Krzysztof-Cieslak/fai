#!/usr/bin/env python3
"""Compare the JSON package's JIT and AOT output against independent oracles."""

import argparse
from decimal import Decimal
import json
import math
from pathlib import Path
import random
import shutil
import struct
import subprocess
import tempfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fai", default="fai", help="existing compiler executable")
    args = parser.parse_args()
    candidate = Path(args.fai)
    if not candidate.exists() and candidate.with_suffix(".exe").exists():
        candidate = candidate.with_suffix(".exe")
    compiler = str(candidate.resolve()) if candidate.exists() else shutil.which(args.fai)
    if compiler is None:
        parser.error("fai was not found; pass --fai /path/to/fai")
    root = Path(__file__).resolve().parents[2] / "json"

    def fai(*arguments, **kwargs):
        return subprocess.run(
            [compiler, *arguments, "--no-daemon", "-C", str(root)],
            check=True, text=True, encoding="utf-8", timeout=600, **kwargs,
        )

    example = fai("run", "examples/JsonExample.fai", capture_output=True)
    codec = fai("run", "examples/CodecExample.fai", capture_output=True)

    with tempfile.TemporaryDirectory(prefix="fai-json-") as temp:
        # Values are asserted by the native suite. This checks that both compiler
        # execution paths produce exactly the same example output.
        for name, expected in (("JsonExample", example.stdout), ("CodecExample", codec.stdout)):
            binary = Path(temp) / f"{name}.exe"
            fai("build", f"examples/{name}.fai", "--out", str(binary))
            result = subprocess.run([str(binary)], check=True, capture_output=True,
                                    text=True, encoding="utf-8", timeout=120)
            assert result.stdout == expected, (name, result.stdout, expected)
        executable = Path(temp) / "oracle"
        fai("build", "test/Oracle.fai", "--out", str(executable))
        if executable.with_suffix(".exe").exists():
            executable = executable.with_suffix(".exe")

        def run(mode, lines):
            result = subprocess.run(
                [str(executable), mode], input="\n".join(lines) + "\n",
                check=True, capture_output=True, text=True, encoding="utf-8", timeout=300,
            )
            output = result.stdout.removesuffix("\n").split("\n")
            assert len(output) == len(lines), result
            return output

        rng = random.Random(42)
        numbers = [
            "0.1", "-0", "1e99999", "-1e-99999", "1.7976931348623158e308",
            "1.7976931348623159e308", "2.4703282292062327e-324",
            "2.4703282292062328e-324",
            "1.00000000000000011102230246251565404236316680908203125",
            "1.000000000000000111022302462515654042363166809082031250001",
        ]
        numbers += [f"{rng.randrange(-(1 << 63), 1 << 63)}e{rng.randrange(-350, 350)}" for _ in range(128)]
        for _ in range(128):
            value = struct.unpack(">d", rng.getrandbits(64).to_bytes(8, "big"))[0]
            if math.isfinite(value):
                numbers.append(repr(value))
        for source, actual in zip(numbers, run("float", numbers)):
            value = float(source)
            expected = str(struct.unpack(">q", struct.pack(">d", value))[0]) if math.isfinite(value) else "error"
            assert actual == expected, (source, actual, expected)

        # Exercise checked integer decoding on both sides of the word limits,
        # including tokens whose low bits look like a valid small number.
        integers = [str(bound + delta) for bits in (60, 63, 64, 128)
                    for bound in (-(1 << bits), 1 << bits) for delta in range(-2, 3)]
        integers += ["-0", "0.00e+5", "1.00001", "92233720368547758070e-1", "-9223372036854775808.00"]
        integers += numbers
        for source, actual in zip(integers, run("integer", integers), strict=True):
            exact_number = Decimal(source)
            if exact_number != exact_number.to_integral_value():
                expected = "$: number is not an integer"
            elif not -(1 << 63) <= exact_number < (1 << 63):
                expected = "$: number is outside Int range"
            else:
                expected = str(int(exact_number))
            assert actual == expected, (source, actual, expected)

        alphabet = ["a", "é", "😀", "\x00", "\n", '"', "\\", "\u2028"]

        def document(depth):
            choice = rng.randrange(6 if depth else 4)
            if choice == 0:
                return None
            if choice == 1:
                return bool(rng.randrange(2))
            if choice == 2:
                return rng.randrange(-(1 << 63), 1 << 63)
            if choice == 3:
                return "".join(rng.choice(alphabet) for _ in range(rng.randrange(16)))
            if choice == 4:
                return [document(depth - 1) for _ in range(rng.randrange(6))]
            return {str(i): document(depth - 1) for i in range(rng.randrange(6))}

        documents = [json.dumps(document(5), ensure_ascii=False) for _ in range(128)]
        documents += ['{"a":1,"a":2}', '[1e9999,-0.000e-99,18446744073709551616]']

        def exact(text):
            return json.loads(text, parse_int=Decimal, parse_float=Decimal, object_pairs_hook=tuple)

        compact = run("json", documents)
        for source, actual in zip(documents, compact, strict=True):
            assert exact(source) == exact(actual), (source, actual)
        # The tree API retains duplicate members. Checked document input
        # rejects them, including escaped names in otherwise unused fields.
        indexed = run("document", documents)
        assert indexed[:-2] == compact[:-2]
        assert indexed[-2] == '$["a"]: duplicate object member'
        assert indexed[-1] == compact[-1] == documents[-1]
        invalid = ['{"unused":[{"é":1,"\\u00e9":2}]}', '["λ",1e+]']
        assert run("document", invalid) == [
            '$["unused"][0]["é"]: duplicate object member',
            'line 1, column 9: expected exponent digit',
        ]
    print("JSON compiler fixtures: JIT, AOT, and seeded conformance checks passed")


if __name__ == "__main__":
    main()
