# The stall protocol

**Status: version 1 is a draft until barn's first release.** The page records what
the plan fixes and names the open questions under "for a later slice to confirm".

A stall is a project's logic in its own child process: its request handlers, the
jobs it runs and the events it emits. barn starts it, restarts it, holds its
listeners, and gives it no network and no secrets. The two speak this protocol.
The plan is [wrkhse/barn#1](https://github.com/wrkhse/barn/issues/1).

## Launching a stall from tack

tack runs barn as a separate program; its only barn dependency is
`barn-stall`. tack launches one stall with:

```sh
barn stall start --plugin /abs/path/to/plugin \
  --program /abs/path/to/stall --daemon-pid 4321
```

`--plugin` is the absolute path of the plugin folder, `--program` is the
absolute path of the project's own stall binary, and `--daemon-pid` is the pid
of the tack daemon. tack finds the barn binary at `TACK_BARN_BIN`, or beside the
tack daemon when that is unset. It searches no `PATH`; when the binary is in
neither place, tack refuses with a named deny.

barn canonicalizes `--program`, resolving symlinks, and searches no `PATH` for
it. It refuses the launch, with the reason on the stdout line, when the program
is:

| Reason                             | The program is                      |
| ---------------------------------- | ----------------------------------- |
| `program path not absolute`        | given as a relative path            |
| `program missing`                  | not there                           |
| `program is not a file`            | not a regular file                  |
| `program not executable`           | a file without an execute bit       |
| `program has hard links`           | a file with more than one hard link |
| `program inside a writable folder` | in a folder the stall can write     |

barn runs these checks before launch and barn-exec execs the canonical path;
another principal that swaps the file, or a folder above it, between the check
and the exec is outside what the check covers.

The grant's executable is the canonical program. The plugin folder is the
program's first argument, names the stall, and is the only folder the grant
reads and writes; a program inside it is refused, since the stall could replace
it. barn launches the binary unsigned until signed stalls land in
[barn#113](https://github.com/wrkhse/barn/issues/113).

barn's state lives in `BARN_STATE_DIR`. tack sets it to `<tack state>/barn`;
a standalone barn defaults to `HOME/.local/state/barn`.

stdout carries exactly one newline-terminated JSON line, bounded by
`MAX_LAUNCH_LINE_BYTES`, and logs go only to stderr. On success the line is the
endpoint tack reads for the stall it just started:

<!-- prettier-ignore -->
```json
{"protocol":1,"socket_path":"/abs/path/run/<stall>/host.sock","token":"<single-use token>"}
```

On failure the line names the reason and barn exits non-zero:

<!-- prettier-ignore -->
```json
{"protocol":1,"error":"<named reason>"}
```

The tack-side reader that rejects unknown fields follows in a later slice.
Two plugin folders with the same file name do not collide: while a
`run/<stall>` folder is live, a second start for it is refused with a named
reason.

Barn starts the stall, prints the endpoint and accepts the stall on `proto.sock`.
Barn stays resident while tack owns the process, so the printed endpoint has a
live owner until tack ends it. barn brokers one host connection over `host.sock`
to the stall. When tack disconnects cleanly, barn drains the stall and exits 0.
On SIGTERM, once the stall has connected, barn drains it and exits 0,
removing the run directory; a failed drain is a named failure and exits
non-zero. Before the stall connects, a terminate signal ends the launch and
removes any run directory.
After a bad frame from the host, barn exits 1 without draining.

## Transport

- barn listens at `state_dir/run/<stall>/proto.sock`, a Unix socket with mode
  `0600` in a directory with mode `0700`. The stall's environment holds only
  `PATH`, `HOME`, `LANG`, the socket path in `BARN_SOCKET`, and the single-use
  token in `BARN_TOKEN`. Before binding the socket, barn removes only
  `proto.sock`, `host.sock` and `policy.json` from a stale run directory,
  leaving the stall's state folder intact. Any other entry in that directory makes the
  start fail with `removing stale stall run directory` (`DirectoryNotEmpty`).
- The socket path `state_dir/run/<stall>/proto.sock` must not exceed the Unix
  `sun_path` capacity in bytes: 103 on macOS and 107 on Linux, because one byte
  is reserved for the terminating NUL. `host.sock` in the same directory is one
  byte shorter. barn checks the final path before binding and refuses with
  `socket path is <len> bytes, over the <max>-byte limit: <path>`; the launch
  failure line carries the same message. No stall name is capped.
- barn also binds `state_dir/run/<stall>/host.sock` before spawning the
  stall, a Unix socket with mode `0600` in the same directory with mode
  `0700`. tack receives the socket's absolute path and a single-use host
  token when barn starts the stall; the stall binds nothing. barn removes
  `host.sock` on drain or exit. tack supplies its daemon pid at launch,
  connects and sends `host.start` as its first message, and that message must
  arrive within `HOST_HANDSHAKE_TIMEOUT` (2 seconds), whether the token is
  unspent or already spent. barn checks the peer pid against that pid and the
  peer uid against the socket owner, then spends the token. A missing or wrong
  peer, or a token at or past `TOKEN_TTL_SECS`, is a named deny: barn answers
  with the deny and closes the connection. A peer-identity denial leaves the
  token available for the real tack; every other handshake failure spends it,
  and no new token is issued without a restart. A body that is not valid
  base64 is denied as `bad frame`. Failures at this boundary are named
  denies, each in `data.reason` on a `DENIED_CODE` error; `barn-stall`'s
  `deny` module names every reason. tack launches barn as a
  separate program and reads the socket path and token from barn's stdout as
  one bounded JSON line, as "Launching a stall from tack" describes; there is
  no in-process carrier.
- The stall connects and sends `stall.start` as its first message. barn checks
  that the peer PID matches the child it spawned and that the peer UID owns
  the socket. A missing peer PID fails authentication. The stall declares its
  jobs by name in the message's `jobs` map; barn keeps them under those names
  and returns the map in the result.
  barn spends the token, then returns the absolute path of the stall's state
  folder, `state_dir/<stall>`, which it creates and grants the stall read-write
  access to. The stall-side client bounds the whole `stall.start` reply to 10
  seconds.
- The token expires `TOKEN_TTL_SECS` (30 seconds) after barn spawns the stall.
  A `stall.start` at or after that deadline is refused as `TokenExpired`: barn
  drops the token unspent and closes the connection without a reply, so only a
  restart issues a new one.
- One JSON-RPC 2.0 message per line, each terminated by `\n`. Reading a reply
  must stop at its newline: bytes that arrive after it are the next frame and
  must stay available to the frame reader, not be discarded with the handshake
  buffer. The stall-side client exposes `barn_stall::client::into_parts` to
  unwrap the reader with those bytes. `BufReader::into_inner()` must not be
  used on a handshake reader because it drops bytes after the reply line.
- A line is at most 8 MiB in bytes, its terminating newline included,
  `MAX_LINE_BYTES` in `barn-stall`. A longer request line is answered with
  `-32600` and an `id` of `null`, because the line was never parsed, and then the
  connection closes, as Chauffeur v2's socket server does. barn's `stall.start` reply
  is held to the same limit: a reply that would be longer is never sent, and
  the stall gets the same `-32600` line before the connection closes. The
  error line is fixed under "The messages fixed so far".
- Calls in flight are bounded. _For a later slice to confirm: the bound, and what a
  stall is sent when its answers would exceed it._
- Bodies are inline, and the cap counts decoded bytes: at most 4 MiB, the
  grant's `DEFAULT_MAX_BODY_BYTES` by default. A side that sends a body uses
  UTF-8 when the bytes are valid UTF-8 and the line still fits `MAX_LINE_BYTES`,
  and base64 otherwise, with `body_encoding` saying which. A body over the cap
  is refused: barn answers the stall with an error naming the cap, and a stall
  that sends one has broken the protocol. _For a later slice to confirm: that
  error's code._

## Versions

`protocol` is an integer, `1` (`PROTOCOL_VERSION` in `barn-stall`). barn speaks
the current version and the one before it. Fields are only added within a
version: a rename or a removal is a new version.

The stall-side client treats `protocol` as additive: a reply with no `protocol`
field is accepted as version 1 from an older barn. A present `protocol` that is
null, non-numeric or not the current version is a version mismatch: the client
rejects the reply before it reads `result` or `error`, including the oversize
error line.

The values `body_encoding` may carry are closed within a version: another
encoding is a new version, never a value added inside this one.

## Methods

| Method                        | Direction     | Purpose                                                                                                 |
| ----------------------------- | ------------- | ------------------------------------------------------------------------------------------------------- |
| `stall.start`                 | stall to barn | Authenticate the stall and return its state folder                                                      |
| `host.start`                  | host to barn  | Authenticate the host on `host.sock` and return the stall's name                                        |
| `stall.health`, `stall.drain` | barn to stall | Report health; drain finishes in-flight work in 500 ms or denies                                        |
| `request`, `cancel`           | barn to stall | A client request from a listener; a cancel or a closed connection                                       |
| `stream.send`, `stream.end`   | stall to barn | Write to a response stream, such as SSE                                                                 |
| `webhook`                     | barn to stall | A verified webhook delivery                                                                             |
| `job.run`                     | barn to stall | Run a declared job; barn keeps the timers and shows them in `barn stalls`                               |
| `net.request`                 | stall to barn | One HTTP request through the broker. Errors: `denied`, `budget` (with when to retry), `unknown_outcome` |
| `mcp.call`                    | stall to barn | Call a tool on an MCP server barn runs                                                                  |
| `log`                         | stall to barn | A structured log line                                                                                   |

`barn-stall`'s `method` module names every one of them.

## The messages fixed so far

A stall connects and receives its state folder:

```json
{"jsonrpc":"2.0","id":1,"method":"stall.start","params":{"protocol":1,"token":"…","jobs":{"poll":{"every":"15s"}}}}
{"jsonrpc":"2.0","id":1,"protocol":1,"result":{"state":"/var/lib/barn/sourcefed","jobs":{"poll":{"every":"15s"}}}}
```

tack's host authenticates on `host.sock` before it sends a framed request:

```json
{"jsonrpc":"2.0","id":21,"method":"host.start","params":{"protocol":1,"token":"…","pid":4321}}
{"jsonrpc":"2.0","id":21,"result":{"stall":"sourcefed"}}
```

A host whose peer pid differs from the pid barn was given is denied:

```json
{
  "jsonrpc": "2.0",
  "id": 22,
  "error": {
    "code": -32001,
    "message": "denied",
    "data": { "reason": "wrong peer pid" }
  }
}
```

The other named reasons are `wrong peer uid`, `token expired or spent`,
`token mismatch`, `protocol mismatch`, `oversize frame`, `bad frame`,
`closed socket`, `stall draining`, `stall unavailable`, `stall busy` and
`oversize reply`. Each travels in `data.reason` with `DENIED_CODE`;
`barn-stall`'s `deny` module names every reason.

A malformed or unmeasurable frame is denied as a bad frame:

```json
{
  "jsonrpc": "2.0",
  "id": 23,
  "error": {
    "code": -32001,
    "message": "denied",
    "data": { "reason": "bad frame" }
  }
}
```

A reply too long to fit is replaced by one error line:

<!-- prettier-ignore -->
```json
{"jsonrpc":"2.0","id":null,"protocol":1,"error":{"code":-32600,"message":"stall start message exceeds the protocol line limit"}}
```

barn sends `stall.health` on the authenticated connection every 10 seconds:

```json
{"jsonrpc":"2.0","id":2,"method":"stall.health"}
{"jsonrpc":"2.0","id":2,"result":null}
```

A successful JSON-RPC reply with the matching id within 2 seconds answers the
check. barn buffers non-health frames on the connection during the check.
A check without a matching success is missed. barn restarts the stall after
three consecutive misses.

barn sends `stall.drain` with no parameters. The stall finishes its in-flight
work and replies `null`:

```json
{"jsonrpc":"2.0","id":3,"method":"stall.drain"}
{"jsonrpc":"2.0","id":3,"result":null}
```

In-flight calls get `DRAIN_DEADLINE_MS` (500 ms) to finish. A call still running
at the deadline is answered with a named deny in `data.reason` on a
`DENIED_CODE` error, and barn proceeds with the drain.

The stall replies `null` only after every in-flight call has finished or been
denied with `stall draining`. The deny writes share one 500 ms deadline, not one
each. _For a later slice to confirm: the cap on calls in flight. This version
does not fix the exact bound on concurrent calls._

A stall asks the broker:

```json
{"jsonrpc":"2.0","id":7,"method":"net.request","params":{"plugin":"github-releases","method":"GET","url":"https://api.github.com/repos/wrkhse/rungs/releases","auth":{"secret":"github-token","as":"bearer"},"budget":"github"}}
{"jsonrpc":"2.0","id":7,"result":{"status":200,"headers":[["etag","v1"]],"body":"hello","body_encoding":"utf8"}}
{"jsonrpc":"2.0","id":8,"error":{"code":-32001,"message":"denied","data":{"reason":"host not granted","host":"evil.example"}}}
```

A POST with headers and a UTF-8 body, and its answer, which keeps a header that
repeats:

```json
{"jsonrpc":"2.0","id":11,"method":"net.request","params":{"plugin":"github","method":"POST","url":"https://api.github.com/graphql","headers":[["content-type","application/json"],["accept","application/json"]],"body":"{\"query\":\"{ viewer { login } }\"}","body_encoding":"utf8","auth":{"secret":"github-token","as":"bearer"},"budget":"github"}}
{"jsonrpc":"2.0","id":11,"result":{"status":200,"headers":[["set-cookie","a=1"],["set-cookie","b=2"],["etag","v1"]],"body":"hello","body_encoding":"utf8"}}
```

A body that is not UTF-8, carried as base64:

```json
{"jsonrpc":"2.0","id":12,"method":"net.request","params":{"method":"PUT","url":"https://uploads.example/","body":"aGk=","body_encoding":"base64"}}
{"jsonrpc":"2.0","id":12,"result":{"status":201,"headers":[],"body":"","body_encoding":"utf8"}}
```

These bodies are `barn-stall`'s types, and each one is checked against the JSON
on this page in that crate's tests, which read this file with `include_str!`:

| Body                     | Type                    |
| ------------------------ | ----------------------- |
| `stall.start` parameters | `StallStartParams`      |
| `stall.start` result     | `StallStartResult`      |
| `host.start` parameters  | `HostStartParams`       |
| `host.start` result      | `HostStartResult`       |
| the jobs by name         | `BTreeMap<String, Job>` |
| `net.request` parameters | `NetRequestParams`      |
| the secret to add        | `NetAuth`               |
| `net.request` result     | `NetResponse`           |
| the `denied` error code  | `DENIED_CODE`           |

The plan's sketch shows a response's headers as one JSON object and its body as
one string. Some things in HTTP cannot be carried that way, so these types go
past the sketch and a later slice confirms them:

- a response's headers are a list of name and value pairs, names lower-cased,
  so a name that repeats, such as `set-cookie`, keeps every value;
- a response's body is UTF-8 text, or base64 when `body_encoding` says
  `base64`;
- a request carries its headers the same way, lower-cased, and its body inline
  with a `body_encoding` of its own;
- either side may send a header name in any case; barn lower-cases names on the
  way in and on the way out, so a stall always sees lower-case names;
- a header whose value is not valid UTF-8 is dropped, and barn logs it once per
  request with its name; the request or response still goes through.

_For a later slice to confirm: whether a JSON-RPC id is an integer, a string or both,
and whether `net.request`'s `auth.as` has values beyond `bearer`._

## The framed hook and tool contract

tack sends a stall one JSON frame per line over the connection barn brokers: a
hook frame asks the stall to decide a tool call, and a tool frame asks it to run
one. The stall answers a hook with an outcome and a tool with content, or an
error with a reason. `barn-stall`'s `frames` module defines the types, and the
fixture `frames.jsonl` holds the shared examples.

This contract has its own version, `FRAMED_VERSION` (`1`). It is separate from
barn's stall-start protocol: `PROTOCOL_VERSION` versions the JSON-RPC messages
on `proto.sock`, and `FRAMED_VERSION` versions these frames.

A request carries `type`, `id` and `version`. A hook adds `hook` and `call`; a
tool adds `call` only. A reply repeats the `id` and carries one of `outcome`,
`content` or `error`. The `call` holds `tool`, `name`, a JSON `input` and an
optional `session_id`.

A tool's `content` is the tool result: either a JSON string, used as the text,
or a table with a `content` list. Every item in that list must have
`kind: "text"`. barn joins the items' `text` values in order, separated by a
newline, into the single `text` field of its own tool reply. An empty `content`
list yields empty text. A table with no `content` field, a result that is
neither a string nor a table, an item whose `kind` is not `text`, or an item
whose `text` is not a string is a named `invalid_result` error, never
stringified.

A hook's `outcome` is `allow`, `deny`, `rewrite`, `annotate` or `drop` (tack#89).
`deny` carries a `reason`. `rewrite` carries an `input`, JSON of any shape, that
replaces a call's input for any tool. `annotate` carries `fields`, a JSON object
keyed by name, such as `{"chauffeurTriaged": true}`, that travels with the
delivered event. `allow` and `drop` carry no payload.

A hook request may carry `_meta` with a W3C `traceparent` and `tracestate`. It is
data only: the stall learns where the call came from, and no field there grants
access to a tool or a session.

## Limits and constants

| Constant                 | Value     | Meaning                                  |
| ------------------------ | --------- | ---------------------------------------- |
| `PROTOCOL_VERSION`       | `1`       | the version barn speaks                  |
| `MAX_LINE_BYTES`         | `8388608` | 8 MiB per line, including the newline    |
| `MAX_LAUNCH_LINE_BYTES`  | `8192`    | 8 KiB for the launch line on stdout      |
| `DEFAULT_MAX_BODY_BYTES` | `4194304` | 4 MiB, the default body cap a grant sets |
| `DENIED_CODE`            | `-32001`  | the error code for `denied`              |
| `TOKEN_TTL_SECS`         | `30`      | seconds before a start token expires     |
| `DRAIN_DEADLINE_MS`      | `500`     | ms for in-flight calls to finish         |

## For a later slice to confirm

The plan fixes these methods' names and directions. These details remain open:

- `stall.health`: the short status its result carries.
- `request`: the method, params and connection id barn passes, and how a response
  stream is opened.
- `cancel`: what it names, and what a closed connection does to everything on it.
- `stream.send` and `stream.end`: their parameters, and the keepalive comments
  barn writes on SSE.
- `webhook`: the verified body and headers, and the named signature schemes,
  GitHub's HMAC-SHA256 and Slack's v0 with a 300 s window.
- `job.run`: its parameters, and whether a job carries anything but `every`.
- `mcp.call`: its parameters and result.
- `log`: the fields of a structured log line.
- the error codes for `budget` and `unknown_outcome`, with what data they carry.
- whether `Job.every` is a duration grammar, and which one.
- how barn reports an unsupported version: the stall sends its version in
  `stall.start`'s `protocol` field.
- the code of the error barn answers with when a body is over its cap.
- the payloads of the frames barn brokers between tack and the stall on
  `host.sock`, past the framed contract above.
