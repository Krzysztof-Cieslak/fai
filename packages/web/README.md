# web — a micro web framework for Fai

Version **0.2.2** · Requires **Fai 0.2.x or 0.3.x** · [Changelog](changelog.md)

```sh
fai add https://github.com/Krzysztof-Cieslak/fai.git --subdir packages/web --as web --version '^0.2.2'
```

A small, [Giraffe](https://github.com/giraffe-fsharp/Giraffe)-inspired web
framework built on Fai's networking stack (`std/networking/Http.fai`), with
[TokenRouter](https://github.com/giraffe-fsharp/Giraffe.TokenRouter)-style
routing. The `web` package ships separately from the compiler.

```
packages/web/
  src/Web.fai        # the handler core: combinators, responses, request access, serve
  src/Router.fai     # compiled routing: route / subRoute / verb groupers / router
  examples/Main.fai  # a runnable server
  examples/JsonWebExample.fai  # typed JSON request/response server
  test/WebSpec.fai   # named behavioural tests
  test/WebJsonSpec.fai  # named JSON request/response tests
```

## Using it today

After running `fai add` in your project, use `import web.Web` and
`import web.Router`. Fai resolves the `compression`, `json` and `sse` dependencies for you.
To run the examples from a checkout of the Fai repository:

```sh
fai run -C packages web/examples/Main.fai
fai run -C packages web/examples/JsonWebExample.fai
```

## The handler model

`Web.serve` and `Web.serveTls` retain HTTP/1.1 connections across requests and
process pipelined requests in order. Set `Connection: close` on a request or
response to end reuse. HTTP/1.0 connections close after one response. Cancelling
the serving task also terminates idle connections; there is no implicit idle
timeout. A scoped response writer expires before the next request is handled.

The single building block is an `HttpHandler` — a function from a request context
to an `Outcome`:

```fai
type Outcome 'e =
  | Continue (HttpContext 'e)   // proceed to the next handler in a chain
  | Halt (HttpContext 'e)       // finish: send the accumulated response
  | Produce (HttpContext 'e) (Http.BodyProducer 'e) // scoped response production
  | Skip                        // decline: let an alternative (or the router) try
  | Fail String                 // error: becomes a 500

type HttpContext 'e = { params : List (String * String), request : Http.Request 'e, response : Http.Response 'e }
type HttpHandler 'e = HttpContext 'e -> Outcome 'e / 'e
```

These outcomes make continuation, response production, alternatives, and failure
explicit. Composition is a plain value transformation. The effect variable `'e`
forwards whatever capabilities a handler uses.

### Combinators

- `compose a b` — run `a`; if it asks to `Continue`, run `b` on the updated
  context.
- `chain handlers` — run handlers left to right while each asks to `Continue`
  (middleware pipeline). Stops at the first `Halt`/`Produce`/`Skip`/`Fail`.
- `choose handlers` — try handlers until one does not `Skip`.

Cross-module symbolic operators are not available in Fai, so the API is
list/function-based rather than `>=>`-based. If you want the fish operator inside
your own module, alias it locally: `let (>=>) = Web.compose`.

### Responses

`text`, `html`, `bytes`, `byteStream`, `respond status body`, `created`, `noContent`,
`badRequest`, `unauthorized`, `forbidden`, `notFound`, `serverError`, `redirect`
all finish the response and `Halt`, preserving unrelated headers accumulated by
middleware. The responder supplies its status and content type (or removes the
type for an empty response); an old `Content-Length` is cleared so HTTP framing
can compute the new body's length. Redirects replace `Location`.

Use `Web.bytes` for a single buffer and `Web.byteStream` for a `Stream Bytes 'e`.
Both return `200 OK` with `application/octet-stream`. For example, an echo
handler can pass the decoded request chunks directly to HTTP:

```fai
echo : Web.HttpHandler 'e
let echo ctx = Web.byteStream ctx.request.body ctx
```

HTTP reads the request before running the handler. For ordinary responses it
collects the output chunks to compute `Content-Length`; plain HTTP can write
those chunks together without joining them into one buffer. For progressive
output use `Web.chain [Web.setHeader "Transfer-Encoding" "chunked", Web.byteStream body]`.
The stream is pulled during sending, so a HEAD response skips its effects. A
source error stops the send and closes the connection. With chunked framing
the peer may already have received a prefix.

`setStatus`, `setHeader`, and `addHeader` modify the accumulated response and
`Continue`. `setHeader` replaces all same-name fields case-insensitively;
`addHeader` appends, so repeated fields such as `Set-Cookie` remain distinct:

```fai
Web.chain [
  Web.setHeader "X-Request-Id" "abc",
  Web.addHeader "Set-Cookie" "a=1",
  Web.addHeader "Set-Cookie" "b=2",
  Web.text "ok"
]
```

### Response compression

`Web.gzip` wraps a terminal handler or router. Apply it to routes that benefit
from compression, for example a public product listing:

```fai
let productRoutes catalog = Router.router (Web.notFound "missing") [
  Router.get [Router.route "/products" (Web.gzip (Web.json catalog))]
]
```

The wrapped handler runs once. On `Halt`, the middleware negotiates gzip or
identity using all `Accept-Encoding` fields. An absent or empty field selects
identity. Explicit weights override `*`, and gzip wins a positive tie. When
both encodings are excluded, the result is an empty 406. Negotiable responses
vary on `Accept-Encoding`, including when sent uncompressed. Compression strips
the original length, validators tied to the bytes and range advertisement.
HTTP computes the compressed length or streams an explicitly chunked response.

Encoding is lazy: HEAD never pulls the body. The [compression package](../compression/README.md)
supplies the gzip stream with its default level and limits (64 MiB each for
input and output). Source and encoder errors propagate as stream failures.
Already encoded, partial, bodyless, `Cache-Control: no-transform`, event-stream
and scoped producer responses bypass compression. Other handler outcomes pass
through unchanged. Avoid compressing secrets together with user-controlled text.

`Web.gzipWith` accepts `Compression.EncodeOptions` for one handler or router.
For example, use a faster level for frequently generated responses when a
larger payload is acceptable. Add `compression` as a direct dependency to
import its defaults:

```fai
import compression.Compression
import web.Web

let fast = { Compression.encodeOptions with level = 1 }
let listing catalog = Web.gzipWith fast (Web.json catalog)
```

Levels run from 0 (uncompressed blocks) to 9; `Web.gzip` uses level 6.
The limits cover the whole stream, across chunk boundaries. Invalid options
fail the gzip stream on its first pull. An identity response ignores them.

### JSON

`json value` responds 200 with a `Json.Value`; `jsonWith encoder value` uses a
`JsonEncode.Encoder` for an application type. `respondJson status value` and
`respondJsonWith status encoder value` accept an explicit status. They set
`Content-Type: application/json`, preserve middleware headers, and remove stale
Content-Length. Encoding failures become `Fail` before producing a response.

```fai
type User = { id : Int, name : String }

let userDecoder = JsonDecode.map2
  (fun id name -> { id = id, name = name })
  (JsonDecode.field "id" JsonDecode.int)
  (JsonDecode.field "name" JsonDecode.string)

encodeUser : JsonEncode.Encoder User
let encodeUser user = JsonEncode.object [
  ("id", JsonEncode.int user.id),
  ("name", JsonEncode.string user.name)
]

let createUser = Web.bindJson userDecoder (Web.respondJsonWith 201 encodeUser)
```

`readJson decoder context` drains the body once and returns
`Result 'a Web.JsonBodyError`, forwarding the body's effect row. It accepts
`application/json` and concrete `application/...+json` media types,
case-insensitively, with parameters; bytes must be UTF-8. Missing/unsupported
Content-Type is rejected before reading the body.

`bindJson decoder handler` reads and decodes once, then invokes `handler value`
with the context. Invalid JSON, duplicate keys, or schema errors become **400**;
unsupported media types become **415**. Body transport failures become `Fail`.
The body and handler effects propagate through the resulting `HttpHandler`.

For custom error handling, use `readJson` directly. `JsonBodyError` distinguishes
`UnsupportedJsonMediaType (Option String)`, `JsonBodyReadError String`, and
`InvalidJson JsonDecode.ReadError`. `jsonBodyErrorToString` renders them while
their structured byte locations and field/index paths remain available.

For a codec that works directly on bytes, `Web.bindJsonUsing read handler`
applies the same media check and collects the body before calling
`read : Bytes -> Result 'a String`. A successful read supplies the value to the
handler. The reader validates the entire document, including UTF-8 and object
name policy. Its error message becomes the **400** body, so return only public
diagnostics. A transport failure still produces `Fail`.

`Web.jsonUsing write value` and `Web.respondJsonUsing status write value`
use a total writer of type `'a -> Bytes`. The writer must produce one valid
UTF-8 JSON value. Web sends its output directly with `application/json`,
preserving middleware headers. For a fallible writer, handle the error before
constructing the response or use `Web.jsonWith`.

```fai
let read bytes =
  Result.mapError JsonDecode.readErrorToString (JsonDecode.fromBytes JsonDecode.value bytes)

let write value = Bytes.fromString (Json.toString value)

let normalize = Web.bindJsonUsing read (Web.jsonUsing write)
```

On Fai 0.3.1 and later, you can also use the standard `JsonDocument`
module. This handler reads a whole document, rejects duplicate field names
and sends compact JSON while preserving the original number spellings:

```fai
let readDocument bytes =
  match JsonDocument.parseBytes bytes with
  | Err error -> Err error.message
  | Ok doc ->
    if JsonDocument.hasUniqueNames doc then Ok doc else Err "duplicate field"

let normalizeDocument = Web.bindJsonUsing readDocument (Web.jsonUsing JsonDocument.toBytes)
```

Use `Web.jsonUsing JsonDocument.encode` for newly constructed values,
including arrays built with `JsonDocument.rows`. The document owns its
decoded text. `JsonDocument.copyMembers` lets an application retain a
single object's fields independently of the original document.

### Server-sent events

The shared `sse` package provides validated frames and the wire codec.
`Web.sse frames` streams a `Stream Sse.Frame`, preserving its effects and the
middleware's unrelated headers. It sets `Content-Type: text/event-stream`, adds
`Cache-Control: no-cache` when none was supplied, and uses chunked framing.
Stale Content-Length and Content-Encoding fields are removed.

```fai
let events = Stream.fromList [Sse.comment "ready", Sse.event "hello"]
let handler = Web.sse events
```

`Web.sseWith runtime options frames` adds optional automatic idle heartbeats.
`SseServer.defaults` disables them; `{ heartbeatIntervalMs = Some 15000 }` enables
a configurable 15-second interval. Nonpositive enabled intervals fail validation
before a producer starts. No producer/timer runs while merely building a handler.

The managed HTTP send path writes headers before starting production. One source
task and one timer feed a bounded, acknowledged queue; timer ticks never cancel a
pending source read. All wire writes are serialized. A completed source, write
failure, or cancellation stops and joins both tasks. HEAD and bodyless responses
never start them. `Web.lastEventId context` reads the incoming Last-Event-ID header;
the application decides how to replay its event history.

`Produce` is a terminal handler outcome like `Halt`. `Web.outcomeResponse` exposes
its response metadata for pure tests; its body is produced only during serving.
Run the self-contained heartbeat example with:

```sh
fai run -C packages web/examples/SseExample.fai
```

### Reading the request

`path`, `method`, `param "id"` (a captured route parameter), `intParam "id"`,
`query "q"` (a query-string value), and `header "Accept"`. `query` returns
the first value whose decoded key matches exactly. A bare key gives `Some ""`;
a missing key gives `None`. As in `Url.queryPairs`, `+` stays literal and only
the first `=` separates a key from its value.

## Routing

```fai
let app =
  Router.router (Web.notFound "Not Found") [
    Router.get [
      Router.route "/" (Web.text "index"),
      Router.route "/user/{id}" showUser
    ],
    Router.post [Router.route "/submit" handleSubmit],
    Router.subRoute "/api" [
      Router.get [Router.route "/ping" (Web.text "pong")]
    ]
  ]
```

- `route pattern handler` — a `{name}` segment captures that path segment, read
  back with `Web.param "name"`.
  Names belong to that route: another route may share the capture position using
  a different name, including routes distinguished only by HTTP method.
- `subRoute prefix children` — share a path prefix.
- `get`/`post`/`put`/`delete`/`patch`/`head`/`options` — restrict child routes to
  a method (lowercase, since `GET`/`POST` are `Http.Method` constructors).
- `router fallback routes` — compile to a handler; `fallback` runs when no route
  matches the path, no registered method matches, or the matched handler skips.
  Each candidate receives its own parameter names. A skipped candidate's captures
  do not leak to another candidate or to the fallback, which receives the original context.

Route patterns and method metadata are prepared when `router` constructs its
handler. Requests check those methods and invoke candidates directly, without
constructing temporary handler lists. Static matches reuse an already-empty
parameter context; successful matches still replace inherited route parameters.

Startup compilation produces contiguous node and edge arrays and an exact-path
index. Handlers for the same path are linked in declaration order in linear time.
Canonical static paths reach their terminal node directly. Other paths
walk segments through the compiled nodes, binary-searching sorted static edges
before trying a capture. Repeated/trailing slash behavior remains the same.
A static prefix without a terminal route is a path miss and allows a capture
alternative: `/user/new/edit` does not hide `/user/{id}` for `/user/new`.
A real static endpoint wins path selection; if its method gates or handlers all
`Skip`, the configured fallback runs rather than a different capture pattern.

The server handler keeps the application and one immutable initial 404
response. It calls the application directly with a fresh context for each
request. Updating one request's headers or body cannot affect subsequent
requests. A `Skip` returns the original 404 even after a streaming reply.
Terminal responders remove stale Content-Type/Content-Length metadata in one
pass and preserve other middleware fields, including duplicate cookies. A simple
terminal header set is reused directly when no middleware fields survive.

## Capabilities (the dependency-injection replacement)

Handlers reach capabilities — a clock, a logger, a database connection — by
ordinary closure capture. Build the routing table inside a function that has the
runtime (or a narrower capability record) in scope, and the effect row of the
resulting handler records exactly what it uses:

```fai
let app runtime =
  Router.router (Web.notFound "Not Found") [
    Router.get [Router.route "/now" (fun ctx -> Web.text (Int.toString (runtime.clock.now ())) ctx)]
  ]
// app : Runtime -> Web.HttpHandler { Clock }
```

## Serving

```fai
public main : Runtime -> Unit / { Concurrency, Net, Tls }
let main runtime =
  match Web.serve runtime 8080 app with
  | Err e -> runtime.console.writeLine ("server error: " ++ e)
  | Ok u -> u
```

`serve env port app`, `serveTls env port cert key app`, and
`serveListener env listener app` wrap the corresponding `Http` server functions,
turning an `HttpHandler` into the request→response function the server expects (a
`Skip` becomes a 404; a `Fail` becomes a 500).

## Testing your handlers

`Web.mockContext method target` builds a request context without opening a
socket, and `Web.outcomeResponse` reads back the response an outcome produced, so
handlers are testable with pure named tests and `Expect` checks. See `test/WebSpec.fai`.

The package carries named Fai tests, runnable directly with an existing compiler:

```sh
fai test -C packages web
fai test -C packages web/test/WebJsonSpec.fai
```

Repeated calls reuse the warm daemon. Library edits do not require rebuilding
the compiler. The `fai.toml` manifest declares JSON and SSE dependencies for both
the package loader and repository CI. Applications import modules explicitly,
for example `import web.Web`.

The effectful `.fai` programs in `test/` also serve as compiler execution fixtures.
Compiler CI runs their transport, header, and shutdown checks through JIT and AOT,
including one-, two-, and four-worker scheduler pools.

## Status

Implemented: the handler core, the router, response/request helpers, and the
serve adapters (HTTP and HTTPS), binary streams, SSE, and typed JSON
requests/responses. Typed path-segment combinators remain future work.
