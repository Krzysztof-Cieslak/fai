# Changelog

## [Unreleased]

### Changed
- Valid JSON documents use native UTF-8 validation for byte input and reuse
  the UTF-8 guarantee of text input. Invalid bytes retain exact locations.
- Rendering reuses unescaped strings and keeps the next value outside the
  container stack. Decoding checks each key with one set insertion and saves
  traversal state only for nested containers.

## [0.1.1] - 2026-12-22

### Changed
- Support Fai 0.2.x alongside 0.1.x. The library API is unchanged.

## [0.1.0] - 2026-10-15

### Added
- Initial release: strict JSON parsing/rendering, exact number spellings, and composable typed encoders/decoders.
