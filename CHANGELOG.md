# Changelog

All notable changes to BoltR, a pure Rust implementation of the Bolt v5.x wire protocol (server framework and client).

## [0.5.1] - 2026-12-21

Server hooks release: a RESET, or a disconnect without GOODBYE, reaches the backend while a statement runs, a `neo4j://` driver can be routed to the address it connected to, and PULL writes its records in batches. No API breaks; a client that sends messages between a running statement and its RESET now gets IGNORED for them, as from Neo4j.

### Added

- **`BoltBackend::interrupt` stops a running statement**: the connection calls it when the client sends RESET, or disconnects without GOODBYE (a write followed by GOODBYE still finishes), while `execute` or `begin_transaction` runs, so a backend can cancel the work and return an error, as Neo4j does with `Neo.ClientError.Transaction.Terminated`; the default does nothing. The interrupt is for the session and can come before the call starts or after it returns, so a backend records it on the session, checks it when the call starts and clears it in `reset_session` or `close_session`.
- **`routing_address(routing_context)` gives the address a driver connected to**: the host and port of its `neo4j://` URI, for a `route` answer in place of a bind address such as `0.0.0.0:7687`, which sends drivers nowhere.
- **`RoutingTable::single_server(address, db)` builds a single-server routing table**: the address in the WRITE, READ and ROUTE roles, with a TTL of 300 seconds.
- **A hand-built `Connection` can set its limits**: `set_auth_deadline` and `set_max_unauthenticated_message_size` are public, as `set_version` is, so a server with its own accept loop applies the same limits as `BoltServer`.
- **`ChunkReader::read_message` is cancel-safe**: a read dropped in a `tokio::select!` loses no bytes, and the next call continues the message.

### Changed

- **Messages before a RESET are IGNORED**: a message the client sent between a running statement and its RESET is answered with IGNORED, not run, as Neo4j does. While a statement runs, the connection reads ahead to find the RESET until 64 messages or 256 KiB are waiting, so at most 256 KiB plus one message of up to `max_message_size`.
- **PULL writes its records in batches**: records go out with the closing SUCCESS, or every 64 KiB over TCP, TLS and WebSocket, in place of one write per record; 1000 records take 4 writes (was 1004).
- **`execute` and `begin_transaction` run on a task of their own**: so `interrupt` reaches a call that holds its thread (`block_in_place`). A `tokio::task_local!` value set around `Connection::run` is not visible inside them.
- **`TlsConfig::from_pem` uses the installed crypto provider**: the process default when one is installed, else aws-lc-rs, without the builder that rustls 0.23.49 deprecates.

## [0.5.0] - 2026-12-20

Error codes release: BoltR speaks Bolt 5.6 and 5.7, so current Neo4j drivers read a GQLSTATUS on every FAILURE, and a timeout has its own Neo4j code. A driver that offers 5.7 (such as the neo4j Python driver 6.x) now gets it instead of 5.4: its FAILURE names the code `neo4j_code`, and a `notifications` entry a backend adds to a result summary is not read on 5.6 and later (drivers read `statuses`). Breaking for code that names the type of `version::SUPPORTED_VERSIONS`: it is `[(u8, u8); 6]` (was `[(u8, u8); 4]`).

### Added

- **FAILURE carries a GQLSTATUS on Bolt 5.7 and later**: `neo4j_code`, `message`, `gql_status`, `description` and a `diagnostic_record` with `_classification`, with the GQLSTATUS Neo4j sends for the code: `42001` for a syntax error, `25N11` for `Neo.TransientError.Transaction.Outdated`, `25N14` for a timeout, `08N09` for an unavailable database, `42NFF` for a failed authentication or permission, `08N06` for an invalid request and `50N42` for any other code. Drivers showed `50N42` (unexpected error) for every code before.
- **A timeout has a code**: `status::TRANSACTION_TIMED_OUT` is `Neo.ClientError.Transaction.TransactionTimedOut`, Neo4j's code for a transaction that ran past its timeout. It is a client error, so managed transactions do not retry it, as they retry `status::TRANSACTION_OUTDATED`.
- **`boltr::status` names the Neo4j codes BoltR sends**: `SYNTAX_ERROR`, `TRANSACTION_OUTDATED`, `DATABASE_UNAVAILABLE`, `FORBIDDEN` and the others, with `status::gql_status(code)` for the GQLSTATUS and description of one.
- **`BoltError::to_failure_metadata_for(version)`** builds the FAILURE of a Bolt version, and `Connection::set_version` gives a hand-built connection the version its handshake negotiated. `to_failure_metadata()` keeps the form of Bolt 5.6 and earlier.

### Changed

- **The handshake prefers Bolt 5.7**: then 5.6, then 5.4 down to 5.1; 5.5 is left out, as no Neo4j server negotiates it. The BoltR client still offers 5.4 to 5.1.

## [0.4.1] - 2026-12-15

Maintenance release: updates the dependencies this package ships. The last full release is [0.4.0](https://github.com/GrafeoDB/boltr/releases/tag/v0.4.0).

### Dependencies

- **Locked dependencies are refreshed**: bytes 1.12.2, tokio 1.54.2 and uuid 1.29.3 in `Cargo.lock`, which this repository's builds and tests use. Crate users resolve their own versions.

## [0.4.0] - 2026-11-15

Audit and toolchain release: an `AuthValidator` learns the address a LOGON comes from, and BoltR needs Rust 1.100 or newer. Breaking for every `AuthValidator` implementation: `validate` takes a second argument, `&AuthContext` (ignore it with `_context` where it is not needed). Stay on 0.3.1 for an older Rust.

### Added

- **`AuthContext` tells the validator where a LOGON comes from**: `context.peer_addr` is the connection's TCP peer, for TCP, TLS and WebSocket alike and for a LOGON that fails as well as one that succeeds, so a server can log the source of a failed attempt. The struct is non-exhaustive; `AuthContext::new(peer_addr)` builds one, for example in a validator's tests.

### Changed

- **`AuthValidator::validate` takes the connection's `AuthContext`**: `validate(&self, credentials, context)` replaces `validate(&self, credentials)`.
- **Rust 1.100 is the minimum** (was 1.91): `rust-version = "1.100.0"`, the same as grafeo, grafeo-server and gwp for their next releases.

### Dependencies

- **Semver-compatible updates**: rustls-pki-types 1.16.0, bumpalo 3.20.4, const-oid 0.10.3 and errno 0.3.15.

## [0.3.1] - 2026-11-14

Latency release: a Bolt round trip no longer waits about 40 ms for a delayed ACK, and dependencies are updated. Nothing else changes, so every 0.3.0 user can upgrade in place.

### Fixed

- **Round trips take under a millisecond again, not 40 ms or more** ([#8](https://github.com/GrafeoDB/boltr/issues/8)): the server sets `TCP_NODELAY` on every accepted socket (before TLS or WebSocket) and `BoltConnection::connect` sets it on its own, so the second small write of an exchange no longer waits for the peer's delayed ACK. Measured on Linux: 41 ms per RUN and PULL before, well under 15 ms after (the new latency tests).

### Dependencies

- **Semver-compatible updates**: uuid 1.29.2, syn 3.0.10 (through thiserror and tokio-macros), aws-lc-rs 1.19 (through rustls and rcgen), log 0.4.35 and wasm-bindgen 0.2.130.

## [0.3.0] - 2026-10-24

Security release: closes an authentication bypass through RESET after a failed LOGON, a process abort on deeply nested values and a memory exhaustion before authentication, so every server on 0.2 should upgrade. Servers and clients built on 0.2 notice that any failure before authentication closes the connection, invalid messages get FAILURE instead of IGNORED, PULL and DISCARD refuse `n = 0`, a connection must authenticate within 30 s (`handshake_timeout`) and messages before LOGON are capped at 64 KiB (`max_unauthenticated_message_size`). The `ws` feature moves to `tokio-tungstenite` 0.30, and the client refuses a handshake answer with a version it did not propose.

### Added

- `BoltServer::handshake_timeout(Duration)`: a new connection must complete the TLS and WebSocket handshakes (when enabled), the Bolt handshake, HELLO and LOGON within this time or it is closed. Defaults to `DEFAULT_HANDSHAKE_TIMEOUT` (30 s); `Duration::ZERO` disables it.
- `BoltServer::serve_listener(TcpListener)` and `BoltServer::ws_serve_listener(TcpListener)` to serve an already bound listener (for example one bound to port 0 in tests).
- `BoltServer::max_unauthenticated_message_size(bytes)` and `DEFAULT_MAX_UNAUTHENTICATED_MESSAGE_SIZE` (64 KiB): the message size limit before authentication, capped by `max_message_size`.
- Several open results per explicit transaction (Bolt 4.0+ `qid`): RUN inside a transaction answers with a `qid` in its SUCCESS, a new RUN is accepted while earlier results are still open, and PULL and DISCARD select a result with `{"qid": n}` (`-1` or no `qid` means the most recent RUN). Drivers rely on this once a result in a transaction exceeds their fetch size. No backend change is needed: results are buffered by the server framework (at most 1024 open per transaction).
- `boltr::client::Counters`, with `QueryResult::counters()` and `Counters::from_summary()`: typed write counters read from the summary `stats` (Neo4j key names, missing keys read as zero) plus `contains_updates()` and `contains_system_updates()`.
- `boltr::client::QueryResult` is now exported (it was returned by `BoltSession::run` but could not be named).
- `ConnectionState::is_authenticated()` and `ConnectionState::after_protocol_violation()`.
- `version::proposals_cover()` and `packstream::decode::MAX_NESTING_DEPTH`.
- Tests: PackStream property tests (proptest) over every value type and message, exact wire bytes at every integer and size boundary, chunk framing at the 65535 byte limit, state machine transitions for every state, and end-to-end tests of full sessions over TCP, WebSocket and TLS (certificate generated with rcgen), including interleaved results by `qid`, malformed input, disconnects, timeouts and the regressions above. A counting allocator checks the memory an unauthenticated client can cause.
- A cargo-fuzz harness in `fuzz/` (PackStream values, messages, server connection). It is not run in CI.
- The `driver_server` example (a minimal backend for testing official drivers) and a CI job that reads several open results in one transaction past the fetch size with the neo4j Python driver 6.1.0 (`tests/drivers/python/multiple_results.py`, run with `uv run`): PULL and DISCARD by `qid`, then COMMIT, and ROLLBACK with results open.

### Changed

- `ConnectionState::transition_failure` returns `Defunct` for any failure before authentication, and `transition_success` no longer maps RESET to `Ready` from `Negotiation` or `Authentication`.
- Connections that do not authenticate within the handshake timeout (30 s by default) are closed. This also applies to `ws::server::accept_ws` and `ws::server::handle_ws`, as does the 64 KiB message limit before authentication (also applied by `Connection::new`).
- `TxStreaming` accepts RUN (another result) and ROLLBACK (which discards the open results); COMMIT is still only accepted once every result is consumed.
- `ChunkWriter::write_message` frames the message in memory and writes it with a single `write_all` (one TLS record per message instead of one write per chunk header), and `ChunkReader` no longer holds a 64 KiB buffer per connection.
- The server moves records out of the buffered result on PULL instead of cloning them.
- The client HELLO user agent is `boltr-client/<crate version>` (it was hard-coded to `0.2.0`).

### Fixed

- **Session leak on disconnect**: when a write failed (client gone mid-response), the connection returned before its cleanup, so the session stayed registered in the `SessionManager` and was never closed in the backend. With `max_sessions`, a few such disconnects locked every client out. Cleanup (roll back an open transaction, close the backend session) now runs however the connection ends.
- **Backend session leak** when `max_sessions` rejected a HELLO: the session created by the backend was never closed.
- **DISCARD** ignored `n` (it always discarded everything) and dropped the result summary, so drivers lost `stats` and the bookmark when consuming a partly read result. It now honours `n`, and its final SUCCESS carries the summary, like PULL.
- PULL and DISCARD reject `n = 0` and non-integer `n`; only `-1` or a positive count is valid.
- Messages that are not valid in the current state are answered with FAILURE (`Neo.ClientError.Request.Invalid`) instead of IGNORED. IGNORED is only sent in the `Failed` state, as specified.
- Only RUN refreshed a session's idle timer, so a client paging through a result was reaped while active. Every message now counts as activity.
- `idle_timeout(Duration::ZERO)` panicked the idle reaper.
- PackStream structure field counts were not validated, so a structure declaring too few fields silently consumed the following values of the message.
- Declared list and dictionary sizes were reserved up front (bounded only by the message size times the size of a `BoltValue`); pre-allocation is now capped and containers grow as elements are decoded.
- Decode errors embedded the offending value, so a malformed multi-megabyte value produced a multi-megabyte error message (echoed back in FAILURE). They now name the value type only.
- Message decoding accepted any first byte as a structure marker.
- The server closed connections while client input was still unread, which makes the operating system send a reset that can discard the final FAILURE before the client reads it (drivers then report a retryable connection error instead of, for example, an authentication error). The server now shuts down its write side and drains input for up to a second before closing.
- An oversized message is now answered with a FAILURE before the connection closes.
- `WsStream` treated an empty binary WebSocket frame as the end of the stream.
- The accept loop spun at full CPU on persistent `accept()` errors (for example when out of file descriptors); it now backs off for 100 ms.
- Metadata `hints` returned by `BoltBackend::get_server_info` are no longer overwritten in the HELLO response.
- Client: `BoltConnection::send` did not flush, so over WebSocket nothing was sent and `BoltSession::connect_ws` hung.
- Client: NOOP keep-alive chunks, which Neo4j sends during long-running queries, were decoded as messages and failed.
- Client: the handshake accepted any server answer as the negotiated version; it now requires one of the proposed versions, so connecting to a non-Bolt port fails immediately with a clear error.
- Clippy `chunks_exact_to_as_chunks` lint (Rust 1.98) in version negotiation.

### Security

- **Authentication bypass**: a failed LOGON (or a failed HELLO, or an undecodable message before LOGON) moved the connection to `Failed`, from which RESET reached `Ready` without authenticating, so a client with wrong credentials could run queries. Any failure before authentication now closes the connection (`Defunct`), as the Bolt specification requires, and the connection also tracks on its own whether LOGON succeeded before dispatching any other message.
- **Process abort on deeply nested values**: PackStream decoding recursed without a limit, so one message of nested one-element lists overflowed the stack and aborted the whole server. Nesting is now limited to `packstream::decode::MAX_NESTING_DEPTH` (128) levels.
- **Memory exhaustion before authentication**: a decoded value takes about 170 bytes per one-byte PackStream value, so a single 16 MiB HELLO could make the server allocate gigabytes before the client authenticated (a 1 MiB HELLO measured 254 MiB of peak heap). Messages before LOGON (and after LOGOFF) are now limited to `max_unauthenticated_message_size` (64 KiB by default, a few tens of MB decoded at worst); the general `max_message_size` applies once authenticated.

### Dependencies

- `ws` feature: `tokio-tungstenite` 0.30 (was 0.26). `WsStream::new`, `ws::server::handle_ws` and `From<tungstenite::Error>` take the 0.30 types, so applications that build the `WebSocketStream` themselves need `tokio-tungstenite` 0.30 too.
- Raised minimums: `tokio` 1.44.2 (RUSTSEC-2025-0023), `bytes` 1.11.1 (RUSTSEC-2026-0007), `tracing` 0.1.40 (RUSTSEC-2023-0078), `rustls-pki-types` 1.9 (first release with the `pem` API used for TLS) and `async-trait` 0.1.92 (older expansions fail clippy `double_must_use` on recent Rust). MSRV unchanged (1.91.0).
- Lockfile refreshed: `rustls` 0.23.46 and `rustls-webpki` 0.103.16 clear RUSTSEC-2026-0098, 0099, 0104, 0285, 0346, 0348, 0349 and 0382; `tokio` 1.54.1 replaces the yanked 1.54.0 (RUSTSEC-2026-0384, a race in `tokio::time::Interval`). Applications get these through their own lockfile.
- CI: GitHub Actions updated (`actions/checkout` v7, `codecov/codecov-action` v7).

## [0.2.0] - 2026-04-11

Authentication release: LOGON now hands the authenticated identity to the backend. `AuthValidator::validate()` returns `AuthInfo` instead of `()`, so every validator needs a change before upgrading.

### Added

- `AuthInfo` struct with `principal: String` field, representing the authenticated identity from LOGON validation.
- `BoltBackend::set_session_auth()` default method, called after successful LOGON to pass `AuthInfo` to the backend.

### Changed

- **Breaking**: `AuthValidator::validate()` return type changed from `Result<(), BoltError>` to `Result<AuthInfo, BoltError>`. The `AuthInfo` flows from LOGON validation to the backend via `set_session_auth()`.

## [0.1.2] - 2026-03-14

Hardening and WebSocket release: replaces the unmaintained `rustls-pemfile` (RUSTSEC-2025-0134), caps the memory a malicious length declaration can reserve, and adds Bolt over WebSocket (`ws` feature). Messages over 16 MiB are now refused by default (`BoltServer::max_message_size()`).

### Added

- **WebSocket transport** (`ws` feature): Bolt-over-WebSocket support via `tokio-tungstenite`.
- **`WsStream` adapter**: wraps `WebSocketStream` as `AsyncRead + AsyncWrite` for seamless integration with existing Bolt framing.
- **`BoltServer::ws_serve(addr)`**: standalone Bolt-over-WebSocket server (with WSS when combined with the `tls` feature).
- **`ws::server::accept_ws()` and `handle_ws()`**: accept pre-upgraded WebSocket connections for integration with HTTP servers (e.g., Axum).
- **`BoltConnection::connect_ws(url)`**: client WebSocket connection supporting `ws://` and `wss://` URLs.
- **`BoltSession::connect_ws()` and `connect_ws_basic()`**: high-level client convenience methods.
- **Max message size**: `ChunkReader` enforces a configurable limit (default 16 MiB), preventing multi-GB message accumulation. Exposed via `BoltServer::max_message_size()`.
- `Display` implementations for `ConnectionState`, `ClientMessage`, and `ServerMessage`.
- Crate root re-exports: `BoltError`, `BoltValue`, `BoltBackend`, `BoltServer`, `BoltSession`, and more.
- `#[must_use]` annotations on `BoltValue::as_str()`, `BoltValue::as_int()`, `QueryResult`, and `ConnectionState` transition methods.

### Changed

- `BoltConnection` internals refactored to trait objects (`Box<dyn AsyncRead/Write>`) for transport flexibility.

### Removed

- Vestigial `needless_for_each` clippy lint allow from `Cargo.toml`.

### Fixed

- **RUSTSEC-2025-0134**: replaced unmaintained `rustls-pemfile` with `rustls-pki-types` for TLS PEM parsing.
- **Unbounded memory allocation**: capped PackStream list/dict pre-allocation to prevent OOM from malicious length declarations.
- **PULL handler panic**: replaced `.unwrap()` with safe pattern match, reject invalid negative `n` values per Bolt spec.
- **LOGOFF session leak**: LOGOFF now rolls back pending transactions and resets the backend session.
- **Idle reaper desync**: connections detect when their session has been reaped and shut down cleanly.
- **TLS accept loop**: fixed `tls_acceptor` moved-in-loop compile error when `tls` feature is enabled.

## [0.1.1] - 2026-03-01

Driver compatibility release: ROUTE and TELEMETRY for cluster-aware drivers, TLS (`tls` feature), bookmark helpers and more client calls. `BoltConnection::rollback()`, `BoltSession::commit()` and `BoltSession::rollback()` now return the metadata dict (`Result<BoltDict, BoltError>`), so callers that expected `()` need a change.

### Added

- **ROUTE message** (0x66): Full encode/decode and server-side handler for cluster-aware Neo4j drivers. `RoutingTable` and `RoutingServer` types with `BoltBackend::route()` trait method (default: "not supported").
- **TELEMETRY message** (0x54): Bolt 5.4+ driver telemetry acknowledgment (no-op SUCCESS response).
- **TLS support**: Feature-gated (`tls`) via `tokio-rustls`. `TlsConfig::from_pem()` for certificate loading, `BoltServer::tls()` builder method. Connection handler is stream-generic, so TLS wraps seamlessly.
- **Bookmark utilities**: `extract_bookmarks()` helper to parse bookmarks from Bolt extra dicts. Documented bookmark flow (BEGIN/RUN bookmarks in, COMMIT bookmark out).
- **Client `logoff()`**: Re-authenticate without reconnecting (Bolt 5.1+).
- **Client `pull_n(n)`**: Fetch a specific number of records for batched/incremental pulling.
- **Client `discard_all()`** / **`BoltSession::discard()`**: Skip remaining records in a result stream.
- State machine now accepts `Route` and `Telemetry` in the Ready state.
- Round-trip tests for ROUTE and TELEMETRY messages.

### Changed

- **`BoltConnection::rollback()`** now returns `Result<BoltDict, BoltError>` instead of `Result<(), BoltError>`, symmetric with `commit()`.
- **`BoltSession::commit()`** now returns `Result<BoltDict, BoltError>` instead of `Result<(), BoltError>`, exposing bookmark metadata for causal consistency.
- **`BoltSession::rollback()`** now returns `Result<BoltDict, BoltError>` for symmetry with `commit()`.

### Fixed

- Clippy `approx_constant` warning in PackStream float round-trip test (use `std::f64::consts::PI`).

## [0.1.0] - 2026-02-20

First release: a Bolt 5.1 to 5.4 server framework and client in pure Rust, with the full PackStream type system and message set.

### Added

- Bolt v5.x wire protocol: PackStream encode/decode, chunked transport, message framing.
- Full PackStream type system: all 23 Bolt types including scalars, collections, graph structures, temporal, and spatial types.
- Full message set: HELLO, LOGON, LOGOFF, GOODBYE, RESET, RUN, PULL, DISCARD, BEGIN, COMMIT, ROLLBACK.
- Server framework: `BoltServer` builder with auth, idle timeout, max sessions, and shutdown signal.
- Connection state machine with proper Bolt lifecycle transitions (Negotiation, Authentication, Ready, Streaming, TxReady, TxStreaming, Failed, Defunct).
- Session management with idle reaping.
- `BoltBackend` trait for pluggable server implementations.
- `AuthValidator` trait for pluggable authentication.
- Client library (feature-gated behind `client`): `BoltConnection` for low-level I/O and `BoltSession` for high-level query API.
- Version negotiation supporting Bolt 5.1 through 5.4.
- 61 unit tests covering PackStream encoding, message round-trips, chunk framing, version negotiation, state machine transitions, and session management.
- CI pipeline: formatting, clippy, tests (Linux/Windows/macOS), coverage, and security audit.
- Dual-licensed under MIT and Apache-2.0.

---

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

[0.3.0]: https://github.com/GrafeoDB/boltr/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/GrafeoDB/boltr/compare/v0.1.2...v0.2.0
[0.1.2]: https://github.com/GrafeoDB/boltr/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/GrafeoDB/boltr/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/GrafeoDB/boltr/releases/tag/v0.1.0
