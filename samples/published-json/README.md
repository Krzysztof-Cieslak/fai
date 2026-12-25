# Published JSON dependency example

A private runnable project using the published `json` library. The manifest
requests `^0.1.1`; the committed `fai.lock` pins the `0.1.1` Git release and
its source checksum on all six supported platforms.

`json` 0.1.1 declares support for Fai 0.1.x and 0.2.x. If your default
is 0.3.0, run `fai toolchain install 0.2.0` once and use `fai +0.2.0`
in place of `fai` below. To try the in-tree package with 0.3.0, run
`fai +0.3.0 test --locked -C packages --package json` from the repository root.

Install Fai 0.1.x or 0.2.x and Git, then run from this directory:

```sh
fai resolve --locked
fai check --locked
fai test --locked
fai run --locked
```

Expected output from `run`:

```json
{"message":"Hello, Fai!"}
```

`src/Main.fai` imports `json.Json`, creates a JSON object, and serializes it with
`Json.toString`. Its inline example checks the exact serialization.

With the platform's native linker installed, build and run a standalone program:

```sh
fai build --locked --out hello-json
./hello-json
```

On Windows use `.\hello-json.exe` for the last command. This directory can be
copied outside the repository and run unchanged. It has no path dependencies,
shared workspace membership, or local overrides, and `publish = false` keeps it
out of library releases.
