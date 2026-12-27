# Changelog

## [Unreleased]

## [0.1.2] - 2026-12-27

### Changed

- Support Fai 0.3.x alongside 0.1.x and 0.2.x. The codec API is unchanged.
  Fai 0.3.1 uses a new DEFLATE encoder, so compressed bytes and sizes can
  differ from previous compiler versions.

## [0.1.1] - 2026-12-22

### Changed
- Support Fai 0.2.x alongside 0.1.x. The library API is unchanged.

## [0.1.0] - 2026-10-15

### Added
- Initial release: bounded gzip, zlib, and raw DEFLATE codecs with incremental and streaming APIs.
