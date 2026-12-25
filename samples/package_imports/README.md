# Package imports and public facades

Three local packages demonstrate module-only imports and identity-preserving
re-exports. `facade` publicly re-exports `collections.Values`; the application
imports that path and also imports Values directly under another alias. Both
paths refer to the same `Wrapped` type, so a directly constructed value can be
passed to the facade-typed function.

Run the sample directly from the repository:

```sh
fai check -C samples/package_imports
fai run -C samples/package_imports --package app
fai test -C samples/package_imports --package app
```

The in-tree libraries use the same manifest and import model under
[`packages/`](../../packages/README.md). Their workspace explicitly replaces
portable Git dependencies with checkout paths, and CI reads those declarations
directly for dependency-aware selection.

The application prints `42`. Its `example` checks that the two imports share
a type. The [compiler execution suite](../../scripts/compiler_tests.py) also
formats and tests a fresh copy of this workspace. To check formatting locally:

```sh
fai fmt --check -C samples/package_imports
```
