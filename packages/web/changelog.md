# Changelog

## [Unreleased]

### Added
- `Web.byteStream` responds with binary chunks without joining them into one
  `Bytes` value. It preserves middleware headers and defers source effects to HTTP.

### Changed
- Compile same-path routes in linear time and keep candidates in declaration
  order for exact and normalized paths. Method rejection and `Web.Skip` retain
  the original fallback context.
- Use `Url.queryValue` for `Web.query` so lookup reads the original query
  and name directly. The first decoded match still wins.
- Finalize text, HTML, JSON and binary replies with one Content-Type, retaining
  ordered middleware fields and reusing an already matching header set.
- Build typed text, HTML and JSON responses directly and keep the terminal
  response intact when no middleware fields survive.
- `Web.query` scans for the first matching key without building a list of all
  query pairs or decoding unrelated values. Escaping and duplicate-key behavior
  are unchanged.
- Finish responses with one pass over middleware headers and reuse a simple
  terminal header set directly when no middleware fields survive.
- Construct the immutable initial 404 response once per server handler and reuse
  it for unhandled requests, preserving response isolation and body semantics.
- Compile routing into flat node/edge arrays and an exact-path index at startup,
  preserving static-path precedence and normalized-path fallbacks.
- Store route methods as startup metadata and dispatch candidates directly,
  avoiding per-request handler lists while preserving captures and fallback order.

## [0.1.0] - 2026-10-15

### Added
- Initial release: composable web handlers/routing, JSON binding/responses, middleware headers, and managed SSE output.
