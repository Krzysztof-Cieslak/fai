# Changelog

## [Unreleased]

### Added

- `JsonDecode.fromDocument` runs a typed decoder on an existing index.
  `JsonDecode.readDocument` returns a document with located syntax and
  duplicate-name errors. `Json.fromView`, `Json.fromDocument` and
  `JsonNumber.fromView` expose selected values without a text round trip.
- `Json.toBytes` and `JsonEncode.toBytes` emit compact UTF-8 JSON.

### Changed

- Parsing and typed decoding share Fai's `JsonDocument` parser and its
  536,870,911-byte input limit. Typed decoders read the index directly;
  custom functions and `JsonDecode.value` receive the selected subtree.
  Duplicate checks still cover every field before decoding.
- Tree and document readers share the same typed combinators. Small
  `JsonEncode.object` builders check previously written names directly;
  larger builders use a single set insertion per field. Both preserve
  the first error in field order.
- Tree output delegates string escaping to `JsonDocument` and writes
  exact number spellings directly. Plain integer tokens skip decimal
  normalization when converting to `Int`; overflow still fails.
- This checkout requires Fai `^0.3.1`. Projects on older compilers can
  keep using json 0.1.2.

## [0.1.2] - 2026-12-27

### Changed

- Support Fai 0.3.x alongside 0.1.x and 0.2.x.
- `JsonNumber.Number` stores its validated spelling directly. Parsing a
  complete number string keeps the original text and avoids a wrapper allocation.
- Valid JSON documents use native UTF-8 validation for byte input and reuse
  the UTF-8 guarantee of text input. Invalid bytes retain exact locations.
- Compact rendering writes array and object siblings in index order without
  rebuilding a cursor at each element. Deeper subtrees use the explicit
  stack after 32 open containers.
- Rendering reuses unescaped strings and keeps the next value outside the
  container stack. Duplicate validation scans scalar siblings together and
  builds a field path from saved parent positions only when it finds an error.
- Duplicate checks compare names directly in objects with up to eight members.
  Larger objects use one set insertion per key. Both keep the same first error
  and field path.

### Fixed

- Reporting a nested duplicate key works with the Fai 0.1 compiler for
  both small and large parent objects.

## [0.1.1] - 2026-12-22

### Changed
- Support Fai 0.2.x alongside 0.1.x. The library API is unchanged.

## [0.1.0] - 2026-10-15

### Added
- Initial release: strict JSON parsing/rendering, exact number spellings, and composable typed encoders/decoders.
