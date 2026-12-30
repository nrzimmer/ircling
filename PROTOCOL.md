# Protocol

Clients talk to `irclingd` over a WebSocket at `/ws`, with one JSON object in each text frame. The types are in
`ircling-proto/src/lib.rs`, and `irclingd/tests/client.mjs` is a small client that uses only what a browser has.

Times are in milliseconds since 1970, in UTC. Every number fits in a JavaScript number.

## Frames

A client sends requests, with any `id` it wants:

```json
{"id": 1, "request": {"type": "hello", "version": 1, "token": "..."}}
```

The daemon answers each one with the same `id`, in order except for the ones [about the sessions](#sessions), and sends events at any time:

```json
{"type": "response", "id": 1, "response": {"type": "ok"}}
{"type": "error", "id": 1, "code": "not_found", "message": "No conversation 9"}
{"type": "event", "event": {"type": "read", "conversation": 3, "seq": 120}}
```

`hello` must be the first request. A wrong token or version closes the connection.

## Who may connect

- Programs send a `token` in `hello`: one made by `irclingd access add`, or the one in the file `token` of the data folder
  of the daemon.
- Pages in a browser, which are the requests with an `Origin`, must be in `allowed_origins`, and send `hello` without a
  token. What counts is the cookie of their session, that the browser sends when opening the WebSocket. A page gets it
  with `POST /login`, with `{"password": "..."}`, and erases it with `POST /logout`. Both answer 204, or another status
  with a text that tells the problem. After too many wrong passwords it is 429, with `Retry-After`.

A client whose token or session is revoked is disconnected in a few seconds, and gets the error `unauthorized` when it
tries again.

With `"only": true` in `/login`, the sessions of all the browsers end, and only the new one stays. The one of the cookie
that the page already had also ends, with its connections, so the page has to connect again.

Opening the WebSocket with the cookie of a valid session sets it again, so that it doesn't expire in who uses it.

## Sessions

- `sessions` tells who is `connected` to the daemon and the last ones that were, in `history`. Each one has the `name` of
  `irclingd access list`, `what` it is, its `address`, and the times `since` and `until`, which is null if the daemon
  stopped before it. The client that asks is the one with `own`.
- `log_out_pages` ends the sessions of all the browsers, even the one that asks, and answers how many they were.

A page has to send the `password` again in both. If it is wrong the error is `password`, with the same limits of the login.
Programs don't need it.

## State

The answer to `hello` has the whole state: `status`, `networks`, `conversations` and `members`. From then on, the
events tell every change, without gaps: what is not in the greeting comes as an event. A client that is too slow
is disconnected, and catches up when it comes back.

In `status`, `problem` tells what is wrong with the network. `warning`, only there when needed, tells that the disk of
the log is getting full or that lines were lost, and should always be visible.

## Conversations and lines

Every line sent or received belongs to one or more conversations: a channel, a private conversation, or the
conversation of the server, with what is in no other. A line has the original text and also `nick`, `command` and
`params`, already parsed. If the text is not valid UTF-8, `raw` has the bytes in base64.

Each conversation numbers its lines 1, 2, 3... in `seq`. **A numbered line never changes**, so a client can keep a
copy, and knows what is missing by the numbers.

`database` in the greeting identifies the log. If it changes, copies of the old one are useless.

## Reading the log

`log` returns lines of a conversation, in order and without gaps:

- `range`: `{"since": time}`, `{"before": seq}`, `{"after": seq}` or `{"between": {"from": seq, "to": seq}}`
- `limit`: the most lines wanted, or null

If there are more lines than the limit, the **newest** ones are returned. In the answer:

- `limited`: there are fewer lines than requested because of the limit of the daemon, which is in `max_lines`
- `end`: there is nothing older than these lines

## Checking a copy

The checksum of consecutive lines is the SHA-256, in hexadecimal, of the concatenation of this for each one:

```
<seq> <at> <in|out> <1 if complete, else 0> <nick if out, else -> <number of bytes>\n<bytes>\n
```

- `checksum` returns the checksums of several intervals, with up to 65536 lines in total. The ones of full blocks of
  256 lines (1 to 256, 257 to 512...) are stored, so asking for them is cheap.
- `sync` is for coming back: it has the checksum of the end of the copy. If it matches, `valid` is true and the
  answer has only what came later, optionally only since a time. If not, it has the lines from `from` on, to
  replace the wrong ones. Both follow the limits of `log`.

## Other requests

`connect`, `disconnect`, `set_network`, `join`, `part`, `query`, `close`, `send`, `nick`, `topic`, `raw` and
`mark_read`. For the ones that depend on the IRC server, `ok` means that the request was accepted. What it causes,
including the message itself after `send`, arrives as events.
