"""Linux filesystem and process isolation for a native compiler rebuild."""

from dataclasses import dataclass
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import subprocess
import tempfile
import time

from bootstrap_native import check
import compiler


ENVIRONMENT = {"PATH": "/usr/bin:/bin", "HOME": "/tmp", "LC_ALL": "C", "TZ": "UTC",
               "SOURCE_DATE_EPOCH": "0", "RAYON_NUM_THREADS": "2", "FAI_WORKERS": "2"}


def command(name):
    file = shutil.which(name, path=ENVIRONMENT["PATH"])
    check(file, f"self-build verification needs {name}")
    return Path(file)


def output(args):
    return subprocess.check_output(args, env=ENVIRONMENT, text=True, timeout=45).strip()


def system_file(file):
    """Follow directory aliases but keep the filename the loader requests."""
    file = Path(file)
    check(file.is_absolute() and file.is_file(), f"missing native input {file}")
    resolved = file.resolve(strict=True)
    check(any(resolved.is_relative_to(base) for base in
              ("/usr/bin", "/usr/lib", "/usr/lib64", "/usr/libexec", "/lib", "/lib64")),
          f"non-system native link input: {file}")
    return file.parent.resolve(strict=True) / file.name


def dynamic_libraries(file):
    text = output([command("ldd"), file])
    check("not found" not in text, f"unresolved dynamic link dependency for {file}: {text}")
    libraries = []
    for line in text.splitlines():
        spelling = line.strip().partition(" => ")[2] or line.strip()
        if spelling.startswith("/"):
            libraries.append(system_file(spelling.split(" (0x", 1)[0]))
    check(libraries, f"no dynamic loader found for {file}")
    return libraries


def loads(path):
    files = [line[5:].strip() for line in path.read_text().splitlines() if line.startswith("LOAD ")]
    check(files and all(PurePosixPath(name).is_absolute() for name in files),
          "link map has missing or relative inputs")
    return files


def system_inputs(root, sdk, flags, cc):
    """Discover native startup files and linker scripts using an independent C link."""
    with tempfile.TemporaryDirectory(dir=root / "target/bootstrap") as tmp:
        directory = Path(tmp)
        probe = directory / "probe.o"
        layout = directory / "probe.map"
        subprocess.run([cc, "-c", root / "bootstrap/link_probe.c", "-o", probe],
                       env=ENVIRONMENT, check=True, timeout=45)
        link = [cc, probe, sdk / "lib/libfai_runtime.a", "-o", directory / "probe",
                "-Wl,--gc-sections", f"-L{sdk / 'lib'}", *flags, f"-Wl,-Map={layout}"]
        subprocess.run(link, env=ENVIRONMENT, check=True, timeout=90)
        result = []
        for name in loads(layout):
            file = Path(name)
            if file != probe and not file.is_relative_to(sdk / "lib"):
                result.append(system_file(file))
        return result


def fingerprint(files):
    return {str(path): compiler.file_digest(host) for path, host in sorted(files.items())}


@dataclass(frozen=True)
class Linker:
    files: dict
    executables: tuple
    inputs: tuple
    hashes: dict

    @staticmethod
    def inspect(root, cc, producer, adapter, sdk, flags):
        cc = system_file(cc)
        collect = system_file(output([cc, "-print-prog-name=collect2"]))
        ld = output([cc, "-print-prog-name=ld"])
        ld = system_file(command(ld) if not Path(ld).is_absolute() else ld)
        plugin = system_file(output([cc, "-print-file-name=liblto_plugin.so"]))
        files = {"/usr/bin/cc": cc, str(collect): collect, "/usr/bin/ld": ld}
        executables = tuple(files)
        inputs = system_inputs(root, sdk, flags, cc)
        for file in [*inputs, plugin]:
            files[str(file)] = file
        for tool in [producer, adapter, cc, ld, collect, plugin]:
            for file in dynamic_libraries(tool):
                files[str(file)] = file
        return Linker(files, executables, tuple(map(str, inputs)), fingerprint(files))

    def verify(self):
        check(self.hashes == fingerprint(self.files), "native tool or library changed during rebuild")


def virtual(path):
    """The only directory aliases installed in the isolated root."""
    name = os.path.normpath(path)
    for prefix in ("/lib/", "/lib64/"):
        if name.startswith(prefix):
            return "/usr" + name
    return name


def linked_inputs(layout, objects, linker, sdk):
    actual = list(map(virtual, loads(layout)))
    native = [p for p in actual if not p.startswith(("/out/", "/sdk/"))]
    check(native == list(linker.inputs), "linker startup files or native library order changed")
    check([p for p in actual if p.startswith("/out/")] == objects,
          "linked objects differ from the emitted set or order")
    supplied = [p for p in actual if p.startswith("/sdk/")]
    check(supplied.count("/sdk/lib/libfai_runtime.a") == 1, "expected one runtime archive")
    for path in supplied:
        relative = PurePosixPath(path).relative_to("/sdk")
        check(relative.parts[0] == "lib" and str(relative) in sdk["files"],
              f"unexpected SDK link input {path}")
    return actual


def executions(directory):
    """Require complete, successful exec records, including argument vectors."""
    for trace in sorted(directory.glob("exec.*")):
        check(trace.is_file() and not trace.is_symlink(), "invalid execution log")
        for line in trace.read_text().splitlines():
            if not line.startswith(("execve(", "execveat(")):
                continue
            match = re.fullmatch(r'execve\("([^"\\]+)", (.*)\)\s+= 0', line)
            check(match is not None, f"unaccounted execution: {line[:180]}")
            path = virtual(match[1])
            yield path, match[2]


def processes(directory, executables):
    result = []
    for path, _ in executions(directory):
        check(path in executables, f"unexpected executable in rebuild: {path}")
        result.append(path)
    check(result, "execution trace was empty")
    return sorted(result)


def requests(directory, tool):
    """Only decode virtual paths and arguments in the fixed build protocol."""
    args = []
    for path, record in executions(directory):
        if path == tool:
            argv, end = json.JSONDecoder().raw_decode(record)
            check(isinstance(argv, list) and argv and argv[0] == tool
                  and record[end:].startswith(", [") and record.endswith("]"),
                  f"incomplete arguments for {tool}")
            args.append(argv[1:])
    return args


def ensure_empty(directory):
    directory.mkdir(parents=True, exist_ok=True)
    check(not directory.is_symlink() and not any(directory.iterdir()),
          f"expected a fresh, empty directory: {directory}")


@dataclass(frozen=True)
class Sandbox:
    """Only the producer, adapter, selected sources, SDK and host linker are visible."""

    producer: Path
    adapter: Path
    sdk: Path
    sources: Path
    linker: Linker

    def args(self, out, cache):
        args = [command("bwrap"), "--unshare-all", "--unshare-user", "--disable-userns", "--die-with-parent",
                "--new-session", "--clearenv", "--cap-drop", "ALL", "--dev", "/dev",
                "--proc", "/proc", "--tmpfs", "/tmp", "--symlink", "usr/lib", "/lib",
                "--symlink", "usr/lib64", "/lib64", "--symlink", "usr/bin", "/bin"]
        for key, value in ENVIRONMENT.items():
            args.extend(["--setenv", key, value])
        paths = {**self.linker.files, "/host/compiler": self.producer,
                 "/host/adapter": self.adapter, "/sdk": self.sdk, "/src": self.sources}
        for path, host in sorted(paths.items()):
            args.extend(["--ro-bind", host, path])
        return [*args, "--bind", out, "/out", "--bind", cache, "/cache",
                "--chdir", "/out", "--", "/host/compiler"]

    def execute(self, folder, arguments, *, timeout=600, stream=False):
        ensure_empty(folder)
        out, cache, trace = (folder / name for name in ("out", "cache", "trace"))
        for directory in (out, cache, trace):
            directory.mkdir()
        self.linker.verify()
        # Do not put the host's environment into a trace. Arguments include
        # the complete ordered source and object lists, with no truncation.
        sandbox = self.args(out, cache)
        args = [command("strace"), "-ff", "-qq", "-s", "262144", "-v", "-e",
                "trace=execve,execveat", "-o", trace / "exec", *sandbox, *arguments]
        with (folder / "stdout.json").open("wb") as stdout, (folder / "stderr").open("wb") as stderr:
            start = time.perf_counter_ns()
            result = subprocess.run(args, stdin=subprocess.DEVNULL, stdout=stdout, stderr=stderr,
                                    timeout=timeout, env=ENVIRONMENT, cwd=folder)
            elapsed = time.perf_counter_ns() - start
        message = (folder / "stderr").read_bytes()
        check(result.returncode == 0 and not message,
              f"isolated compiler exited {result.returncode}: {message[:1024]!r}")
        self.linker.verify()
        permitted = {str(sandbox[0]), "/host/compiler", "/host/adapter", *self.linker.executables}
        launched = processes(trace, permitted)
        check(launched.count("/host/compiler") == launched.count(str(sandbox[0])) == 1,
              "missing compiler or isolation boundary in execution trace")
        check(requests(trace, "/host/compiler") == [arguments], "compiler inputs differ from request")
        with (folder / "stdout.json").open("rb") as source:
            observation = json.loads(source.readline() if stream else source.read())
        check(observation.get("schemaVersion") == 1, "unrecognized compiler result")
        return observation, {"elapsedNs": elapsed, "tools": launched, "args": arguments}
