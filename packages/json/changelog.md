# Changelog

## [Unreleased]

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
