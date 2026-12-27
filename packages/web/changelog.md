# Changelog

## [Unreleased]

### Changed

- Run the application directly from the server handler. This avoids
  temporary references to the application and default response on handled
  requests when compiled with support for borrowing callbacks.

## [0.2.2] - 2026-12-27

### Added

- `Web.gzipWith` selects a compression level and limits for a handler or
  router. `Web.gzip` keeps the default options.
- `Web.bindJsonUsing` accepts a document reader that consumes UTF-8 bytes.
  `Web.jsonUsing` and `Web.respondJsonUsing` accept a document writer.
  The codecs own JSON validation; Web handles the media type, request
  stream, status and middleware headers.

### Changed

- Support Fai 0.3.x alongside 0.2.x. Projects upgrading the compiler can
  run `fai update` to select compatible releases of `compression`, `json`
  and `sse`.

## [0.2.1] - 2026-12-22

### Added
- `Web.gzip` negotiates gzip for terminal responses using `Accept-Encoding`,
  preserves `Vary`, and compresses the body lazily with the `compression`
  package. Existing handlers keep their current behavior unless wrapped.

## [0.2.0] - 2026-12-22

### Added
- `Web.byteStream` responds with binary chunks without joining them into one
  `Bytes` value. It preserves middleware headers and defers source effects to HTTP.

### Changed
- This release requires Fai 0.2.x. Change the `web` dependency range to
  `^0.2.0` and run `fai update`. Projects using Fai 0.1.x can stay on `web` 0.1.0.
- Compile routes into flat arrays and an exact-path index at startup. Routes
  sharing a path compile in linear time. Static paths retain precedence.
  Method checks, normalized paths and `Web.Skip` preserve declaration order
  and the original fallback context.
- Use `Url.queryValue` for `Web.query`. The first decoded match still wins,
  without building a list of all pairs or decoding unrelated values.
- Finalize text, HTML, JSON and binary replies with one Content-Type, retaining
  ordered middleware fields and reusing an already matching header set.
- Build typed text, HTML and JSON responses directly. Merge middleware headers
  in one pass and keep the terminal response when no middleware fields survive.
- Construct the immutable initial 404 response once per server handler and reuse
  it for unhandled requests, preserving response isolation and body semantics.
- Store route methods as startup metadata and dispatch candidates directly,
  avoiding per-request handler lists while preserving captures and fallback order.

## [0.1.0] - 2026-10-15

### Added
- Initial release: composable web handlers/routing, JSON binding/responses, middleware headers, and managed SSE output.
