# Typed model clients

Version **0.1.1** · Requires **Fai 0.1.x or 0.2.x** · [Changelog](changelog.md)

```sh
fai add https://github.com/Krzysztof-Cieslak/fai.git --subdir packages/llm --as llm --version '^0.1.1'
```

`llm` uses the `json`, `sse`, `http-client`, and `encoding` source packages. Request and schema
construction are pure. `LlmTypes` describes ordered messages, image inputs, tool
calls/results, usage, completion outcomes and provider-specific continuation items.

```fai
let request = Llm.request model
  |> Llm.instructions "Answer concisely."
  |> Llm.userText "Hello"
```

`LlmSchema` combines a portable wire schema with a typed JSON decoder. Compose
objects with `field` and `map2`, and use `string`, `bool`, `int`, `float`, `list`,
`nullable` and `enumeration`. Object fields are required and unknown fields are
rejected. `nullable` represents an explicit null as `Option`; it does not make the
field absent. `refine` adds local validation while retaining the underlying wire
schema. `Llm.structured` attaches the schema to a request.

Images are explicit URL values or MIME-tagged bytes. Loading a file is an
application operation with the FileSystem capability. Native continuation items
are tagged by provider. `LlmMessage.continueWith` appends the complete response and
exactly one result for each tool call, preserving the provider's item order.

The coding-assistant example's `find_files` tool uses the glob package. It accepts
a root-relative pattern and a result limit, respects nested Git ignore rules,
and returns sorted file paths with an explicit truncation flag. Non-Unicode
filenames retain a display label and a null text path rather than a lossy I/O path.

Model identifiers are strings. Limits are explicit, and nonpositive token limits,
duplicate tool names, invalid image types and cross-provider continuation fail
validation. `Llm.Model 'e` is an effect-carrying generation port; scripted models
can be pure and participate in ordinary contracts.

`LlmOpenAI.config key` selects the native Responses API. `Llm.withClient` opens a
scoped HTTP client using explicit `clock`, `concurrency`, `net`, and `tls` fields.
`generate` returns a full response; `withStream` additionally invokes sequential
event callbacks with their effects forwarded. Requests are streamed internally.
An early callback stop returns `LlmTypes.Stopped`; normal completion returns
`Finished`. EOF without the provider's terminal event is an error. Final snapshots
are decoded once rather than appended to prior deltas. `encode`, `decode`, and
`reduce` in the provider module are pure and independently testable.

OpenAI uses application-owned history and `store: false` by default. Native output
items, including opaque reasoning payloads, are retained in `continuation`.
Configure `OpenAIOptions` explicitly for server storage or reasoning effort.

`LlmAnthropic.config key` selects Messages with its explicit API version header.
Content blocks are accumulated by index, usage counters are cumulative, and
thinking signatures remain in native continuation data. `AnthropicAdaptive` and
`AnthropicOptions` configure thinking. Tool input is parsed only after the message
outcome is known; truncated tool input remains partial data and is not executable.
Adjacent tool results are grouped into one user message when encoded.

Both clients support MIME-tagged inline images and image URLs. Responses retain
HTTP response headers and request IDs. `LlmReplay.fromChunks` runs the same SSE and
provider codecs purely, including arbitrary byte boundaries; `LlmReplay.model`
creates a pure scripted model from a function of the request.

`LlmTool.define name description inputSchema outputEncoder handler` builds a
typed tool without executing it. Combine registries with `singleton` and
`combine`, attach `definitions` to a request, and explicitly call `execute` after
a completed tool turn. Decoding precedes the handler. A handler's reported error
becomes a tool error result; argument and encoding failures remain typed local
errors. `failureResult` explicitly converts a local error into a reply if desired.
Registry combination forwards heterogeneous handler effects.

`Llm.generateStructured client schema request` pairs the decoded value with its
original response. `decodeStructured` is its pure counterpart. Refusals, tool
turns and incomplete answers remain distinguishable in the failure's response;
only complete answers are parsed as JSON. `LlmSchema.object0` and `andMap` build
larger records while retaining a single wire schema and decoder.

## Lifecycle and policy

Generation settings include `maxOutputTokens`, `temperature`, `topP` and
`stopSequences`. Anthropic supports stop sequences; Responses rejects that option
locally. Provider-specific options remain explicit. LLM execution disables HTTP
redirects and HTTP-level retries; use the LLM retry settings described below.

`LlmConfig.Config` includes the HTTP pool settings, SSE connection/read-idle/overall
deadlines, decoding limits and retry policy. Defaults use a 30-second connection
deadline, 120-second read-idle deadline, no overall deadline and no retries.
Individual SSE lines/events allow 32 MiB so terminal snapshots can carry a full
response; retained response data defaults to 16 MiB, arguments to 1 MiB per call,
64 tools/calls and 256 content blocks. All these limits are configurable.

Opt-in retries apply only to selected rejected HTTP statuses before any generation
event was exposed. Transport ambiguity, partial streams and consumer failures are
not automatically replayed. Backoff is exponential and bounded; Retry-After can
extend it. One overall deadline covers every attempt, callback and delay. Attempts
and exposed-event counts remain available in responses/errors. Cancellation stays
distinct from deadlines, and the last partial response survives worker cleanup.

`LlmPolicy.delay` is the pure policy entry point. `FailureChecks.fai` exercises
status bodies, retries, premature EOF, in-band errors, early stop, read-idle and
overall deadlines against a local server.

## Coding assistant

Set `OPENAI_API_KEY` or `ANTHROPIC_API_KEY`, then select an explicit model:

```sh
fai run -C packages llm/examples/Generate.fai -- openai MODEL "Hello"
fai run -C packages llm/examples/Assistant.fai -- --provider openai MODEL
fai run -C packages llm/examples/Assistant.fai -- --provider anthropic MODEL --prompt "Explain this project"
```

The assistant uses an application-owned model/tool loop. Its three explicit tools
read UTF-8 files, write files, and run executables with argv lists through the
process package. The runtime supplies FileSystem, Process, SQLite and terminal
capabilities in addition to networking. Tool execution is sequential and bounded
by `--max-turns` and `--tool-bytes`; model output uses `--max-tokens`, and
`--timeout-ms` sets an optional overall model-request deadline.
`--process-timeout-ms` separately configures command-tool deadlines; zero disables
either deadline. Cancelled and replacement UI turns serialize through cleanup
before reloading the last committed conversation.

Use `--workspace` for tool paths and command working directories, `--database`
for the SQLite file, and `--session` to select a named conversation. `--prompt`
runs one headless message; otherwise the full-screen interface streams text,
shows tool results and a collapsible reasoning summary, and supports cancellation.
`--base-url` selects a compatible endpoint, including the deterministic local
test server.

Completed context is stored as versioned provider-native data without request
credentials. Each new operation reloads committed context. Pending tool records
are marked interrupted on restart and are not silently executed again. Display
history is bounded separately from request context; an oversized request returns
a limit error rather than silently discarding conversation items.

## Verification

```sh
fai test -C packages llm
python packages/ci/fixtures/llm_toolchain.py --fai /path/to/fai
```

Library tests cover pure encoders, reducers, schema decoding, tool invocation,
and retry decisions. The private example project (`fai test -C packages llm-examples`)
covers persistence, replay chunks, and local-provider scenarios. The
integration fixture uses local model servers for both protocols through JIT and
AOT, including real file/command tools and SQLite. Unix PTY checks cover the live
assistant and terminal restoration. No live provider credentials are needed for
CI; the Generate example provides an opt-in live smoke test.

Library sources depend on json/http-client/sse. The package CI dependency list
also includes the CLI, TUI, process and database packages used by examples.

```sh
fai fmt --check -C packages llm
fai check -C packages llm
fai test -C packages llm
```
