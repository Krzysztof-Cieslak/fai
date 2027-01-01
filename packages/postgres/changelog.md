# Changelog

## [Unreleased]

### Changed
- Decode non-NULL row fields directly and attach the column number only
  on failure. Fixed-width scalars, UUIDs and decimals keep their existing
  values and errors without intermediate mapping calls.

## [0.1.1] - 2026-12-22

### Changed
- Support Fai 0.2.x alongside 0.1.x. The library API is unchanged.

## [0.1.0] - 2026-10-15

### Added
- Initial release: PostgreSQL v3 protocol, verified TLS/SCRAM, typed SQL sessions, transactions, and bounded connection pools.
