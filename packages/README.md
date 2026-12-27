# Source packages

The workspace in this checkout supports **Fai 0.3.x** and the exact
**0.3.0-alpha** bootstrap compiler. To try the JSON library with 0.3.0,
run `fai test -C packages --package json --locked` from the repository root.
Published package tags retain their original compiler requirements.

For **Fai 0.3.x**, use **web 0.2.2**, **json 0.1.2**, **compression 0.1.2**
and **sse 0.1.2**. Web resolves the other three packages automatically.
The standard `JsonDocument` module is available starting with Fai 0.3.1.

For **Fai 0.2.x**, use **web 0.2.x** and **0.1.1** of the other 26 libraries.
Those 0.1.1 releases also support Fai 0.1.x. For a Fai 0.1.x project, keep
`web` at 0.1.0. Each library's README has an installation command and a link
to its changelog.

Packages are released independently through the manual
[package release workflow](../docs/RELEASING_PACKAGES.md). A package tag looks like
`packages/json/v0.1.1`; `all` selects the 27 public libraries.
The six nested example/test projects set `publish = false`: they are ordinary
workspace projects for development, not independently released dependencies.

After publication, add a library to an application using its repository and
subdirectory, rather than copying sources:

```sh
fai add https://github.com/Krzysztof-Cieslak/fai.git --subdir packages/json --as json --version '^0.1.2'
```

These libraries are ordinary Fai packages. Each `fai.toml` declares its public
source, dependencies, additional tests, and executable entries. Cross-package
modules use explicit imports, for example `import json.JsonDecode`.

`packages/fai.toml` declares the workspace and replaces this repository's Git
dependencies with the local checkout. The committed `fai.lock` records each
member's platform graphs. A published consumer uses the portable Git declarations;
it does not inherit this workspace's local replacements.

```sh
fai check -C packages --package web
fai test -C packages --package web
fai fmt -C packages --package web
fai run -C packages web/examples/JsonWebExample.fai
fai resolve -C packages
```

The `config`, `csv`, `diff`, `glob`, `llm`, and `postgres` examples share helper
modules in private nested projects. Select them by names such as `llm-examples`,
or run an explicit example file. Tests needing those helpers live in the private
project, so published libraries do not acquire example-only dependencies.

## Development and CI

Package CI uses the published Fai **0.3.0-alpha** release pinned in
[`ci/compiler.json`](ci/compiler.json). To reproduce it with Python 3.12 and
the system linker, run these commands from the workspace directory (`packages/`):

```sh
python3 ci/install.py /path/to/new/installation
export PATH="/path/to/new/installation/bin:$PATH"
fai resolve --locked
fai test --locked --package json --deny-focused
python3 ci/integrations.py http-client --no-dependents
python3 ci/scope.py --base origin/main
python3 -m unittest discover -s ci/tests
```

The installer verifies the release manifest, archive, executable and build
identity before printing the compiler path. It leaves the user's default
compiler and each library's `fai-version` range alone. On Windows, use the
MSVC developer environment and add the installation's `bin` directory to PATH.
The package workspace needs no compiler checkout or Rust installation.

The [package workflow](../.github/workflows/packages.yml) checks out only this
workspace and runs on Linux, macOS and Windows. It follows normal dependencies
transitively and includes direct development consumers. A test or executable
edit stays local. A change to `ci.json` selects the owning integrations.
Changes to shared CI code or the compiler pin test the whole workspace.
CI checks the JUnit files against the selected packages and service suites.
An incomplete set fails the job and available reports are still uploaded.

Inline `example` and `forall` declarations document nearby library implementations.
Dedicated test sources use named `Test.test` cases and `Test.property` laws with
explicit generators; `fai test` runs both forms. Declare ordinary JIT/AOT programs
and pinned data fixtures in `ci.json` beside `fai.toml`. Special transport,
terminal and differential checks live in [`ci/fixtures`](ci/fixtures).

To update the CI compiler, verify the versioned release and its `release.json`
asset, then change `version` and the file's SHA-256 in `ci/compiler.json`
together. Each package's requirements must admit that release. The bootstrap
compiler and package publication settings are independent.
