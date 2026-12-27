<picture>
  <source media="(max-width: 556px) and (prefers-color-scheme: dark), (min-width: 768px) and (max-width: 844px) and (prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/GrafeoDB/boltr/main/.github/readme/header-narrow-dark.svg">
  <source media="(max-width: 556px), (min-width: 768px) and (max-width: 844px)" srcset="https://raw.githubusercontent.com/GrafeoDB/boltr/main/.github/readme/header-narrow-light.svg">
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/GrafeoDB/boltr/main/.github/readme/header-dark.svg">
  <img alt="boltr: The Bolt v5 wire protocol in pure Rust, so Neo4j drivers can connect." src="https://raw.githubusercontent.com/GrafeoDB/boltr/main/.github/readme/header-light.svg" width="100%">
</picture>

A standalone, pure Rust implementation of the [Bolt v5.x wire protocol](https://neo4j.com/docs/bolt/current/) - the binary protocol used by Neo4j and other graph databases for client-server communication.

Any Bolt-compatible database engine can plug in via the `BoltBackend` trait. BoltR handles transport (TCP, WebSocket, TLS), PackStream encoding, session management, transactions, and the full Bolt type system over the wire.

## Features

- **Spec-faithful:** Full Bolt v5.x protocol (5.1-5.4, 5.6, 5.7), all PackStream types, all message types
- **Pure Rust:** No C/C++ dependencies
- **Lightweight:** Minimal deps: tokio, bytes, thiserror, tracing, async-trait, uuid
- **Fast:** Efficient PackStream encoding, chunked streaming
- **Embeddable:** Library-first design, usable by any Rust project
- **WebSocket:** Optional Bolt-over-WebSocket via `ws` feature flag (tokio-tungstenite)
- **TLS:** Optional TLS via `tls` feature flag (tokio-rustls), works with both TCP and WebSocket (WSS)
- **Auth:** Pluggable authentication via `AuthValidator` trait
- **Interruptible:** A RESET, or a disconnect without GOODBYE, reaches the backend while a statement runs (`BoltBackend::interrupt`)
- **Observability:** Structured tracing via `tracing` crate
- **Shutdown:** Stop accepting connections on signal (open connections run until their clients disconnect)

## Quick Start

Add to your `Cargo.toml`:

```toml
[dependencies]
boltr = "0.5"
```

### Implementing a Backend

Implement the `BoltBackend` trait to connect your database:

```rust
use boltr::server::{BoltBackend, SessionHandle, SessionConfig, ResultStream};
use boltr::error::BoltError;
use boltr::types::BoltDict;

struct MyDatabase { /* ... */ }

#[async_trait::async_trait]
impl BoltBackend for MyDatabase {
    async fn create_session(&self, config: &SessionConfig) -> Result<SessionHandle, BoltError> {
        Ok(SessionHandle("session-1".into()))
    }

    async fn close_session(&self, session: &SessionHandle) -> Result<(), BoltError> {
        Ok(())
    }

    // ... implement execute, begin_transaction, commit, rollback, etc.
}
```

Two optional methods matter for official drivers:

- `interrupt(session)` is called when the client sends RESET, or disconnects without GOODBYE, while `execute` or `begin_transaction` runs. Drivers send RESET to abandon a statement (cypher-shell does on Ctrl-C), so cancel the running statement there and let `execute` return an error. A GOODBYE does not interrupt: a driver that writes and then says GOODBYE expects the write to finish. The interrupt is for the session, not for one call: a driver that sends RUN, PULL and RESET in one write interrupts before `execute` has started, and an interrupt can also come just after it returned. So record it on the session, check it when `execute` or `begin_transaction` starts and while it runs, and clear it in `reset_session` or `close_session`, one of which comes before the session's next call. The call runs on a task of its own, so this works while `execute` holds its thread (`block_in_place`). Messages the client sent between the statement and the RESET are answered with IGNORED.
- `route(...)` answers `neo4j://` drivers. A single server returns itself in every role, at an address the client can reach: `routing_address(routing_context)` is the host and port the driver connected to, which still works when the server is bound to `0.0.0.0` or published under another port.

```rust
use boltr::server::{RoutingTable, routing_address};

async fn route(
    &self,
    routing_context: &BoltDict,
    _bookmarks: &[String],
    db: Option<&str>,
) -> Result<RoutingTable, BoltError> {
    let address = routing_address(routing_context).unwrap_or("localhost:7687");
    Ok(RoutingTable::single_server(address, db.unwrap_or("neo4j")))
}
```

### Starting the Server

```rust
use boltr::server::BoltServer;
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let backend = MyDatabase::new();
    let addr = "127.0.0.1:7687".parse()?;

    BoltServer::builder(backend)
        .idle_timeout(Duration::from_secs(300))
        .max_sessions(1000)
        .shutdown(async { tokio::signal::ctrl_c().await.unwrap() })
        .serve(addr)
        .await?;

    Ok(())
}
```

Connection limits:

- A new connection must finish the TLS/WebSocket upgrade, the Bolt handshake, HELLO and LOGON within 30 seconds or it is closed. Change it with `.handshake_timeout(Duration)`; `Duration::ZERO` disables it.
- A failed HELLO or LOGON closes the connection, as the Bolt specification requires.
- Messages larger than `.max_message_size(bytes)` (default 16 MiB) get a FAILURE and the connection is closed.
- Before LOGON the limit is `.max_unauthenticated_message_size(bytes)` (default 64 KiB): decoding can multiply a message's size in memory a few hundred times, so this keeps what an unauthenticated client can make the server allocate small.
- Inside an explicit transaction several results can be open at once: RUN answers with a `qid`, and PULL or DISCARD pick a result with `{"qid": n}`.
- `.serve_listener(listener)` serves an already bound `tokio::net::TcpListener`, for example one bound to port 0 in tests.

Errors reach the client as a FAILURE with the Neo4j status code of the `BoltError` (`BoltError::Query` carries its own, for example `boltr::status::TRANSACTION_TIMED_OUT` for a timeout or `TRANSACTION_OUTDATED` for a write conflict, which drivers retry). On Bolt 5.7 and later the FAILURE also carries the GQLSTATUS Neo4j sends with that code, such as `25N14` for a timeout, so drivers show it as `gql_status`; `boltr::status::gql_status(code)` gives it.

### Running Your Own Accept Loop

`BoltServer` covers the usual setup. A server that needs its own listener (to wrap each stream, for example) can run BoltR per connection: the handshake, then a `Connection`. Give the connection the negotiated version, or a Bolt 5.7 driver gets FAILUREs without a GQLSTATUS, and an authentication deadline, or an idle client may stay unauthenticated forever. `BoltServer` also turns Nagle off, reaps idle sessions (`SessionManager::reap_idle`) and backs off on accept errors; a custom loop has to do the same.

```rust
use std::sync::Arc;
use std::time::Duration;
use boltr::server::{SessionManager, connection::Connection, handshake::server_handshake};

let backend = Arc::new(MyDatabase::new());
let sessions = Arc::new(SessionManager::new(Some(1000)));
let timeout = Duration::from_secs(30);
loop {
    let (mut stream, peer_addr) = listener.accept().await?;
    stream.set_nodelay(true)?;
    let (backend, sessions) = (backend.clone(), sessions.clone());
    tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + timeout;
        let Ok(Ok(version)) = tokio::time::timeout_at(deadline, server_handshake(&mut stream)).await
        else {
            return;
        };
        let (reader, writer) = tokio::io::split(stream);
        let mut conn = Connection::new(reader, writer, backend, sessions, None, peer_addr, None);
        conn.set_version(version);
        conn.set_auth_deadline(timeout, deadline);
        let _ = conn.run().await;
    });
}
```

### Using the Client

Enable the `client` feature:

```toml
[dependencies]
boltr = { version = "0.5", features = ["client"] }
```

```rust
use boltr::client::BoltSession;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let addr = "127.0.0.1:7687".parse()?;
    let mut session = BoltSession::connect(addr).await?;

    let result = session.run("MATCH (n:Person) RETURN n.name").await?;
    println!("columns: {:?}", result.columns);

    for record in &result.records {
        println!("{record:?}");
    }

    session.close().await?;
    Ok(())
}
```

Write statements report Neo4j-style counters from the summary `stats`:

```rust
let result = session.run("CREATE (:Person {name: 'Ada'})").await?;
let counters = result.counters();
assert_eq!(counters.nodes_created, 1);
assert!(counters.contains_updates());
```

### WebSocket Transport

Enable the `ws` feature for Bolt-over-WebSocket:

```toml
[dependencies]
boltr = { version = "0.5", features = ["client", "ws"] }
```

**Client:**

```rust
use boltr::client::BoltSession;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut session = BoltSession::connect_ws("ws://127.0.0.1:7688/bolt").await?;
    let result = session.run("RETURN 1 AS n").await?;
    session.close().await?;
    Ok(())
}
```

**Server (standalone):**

```rust
use boltr::server::BoltServer;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let backend = MyDatabase::new();
    let addr = "127.0.0.1:7688".parse()?;

    BoltServer::builder(backend)
        .shutdown(async { tokio::signal::ctrl_c().await.unwrap() })
        .ws_serve(addr)
        .await?;

    Ok(())
}
```

**Server (pre-upgraded, e.g. Axum):**

```rust
use boltr::ws::server::accept_ws;

// Inside an Axum WebSocket handler:
async fn bolt_ws_handler(ws: WebSocketStream<impl AsyncRead + AsyncWrite + Unpin + Send>) {
    let backend = get_backend();
    accept_ws(ws, backend, config).await;
}
```

## Architecture

```text
Application (Cypher statements, parameters, results)
       |
       v
  Bolt Messages
  - Client: HELLO, LOGON, RUN, PULL, BEGIN, COMMIT, ROLLBACK, GOODBYE
  - Server: SUCCESS, RECORD, FAILURE, IGNORED
       |
       v
  PackStream Encoding
  - Full Bolt type system: scalars, graph elements, temporal, spatial
       |
       v
  Chunk Framing (2-byte length-prefixed)
       |
       v
  Transport (TCP | WebSocket | TLS/WSS)
       |
       v
  BoltBackend trait (your database plugs in here)
```

## Bolt Type Support

| Bolt Type | Wire Encoding |
| --------------------------------------------------------- | -------------------------------------------- |
| `NULL`, `BOOLEAN`, `INTEGER`, `FLOAT`, `STRING`, `BYTES` | PackStream native markers |
| `DATE`, `TIME`, `DATETIME`, `DURATION` | PackStream structures |
| `POINT2D`, `POINT3D` | PackStream structures with SRID |
| `LIST`, `DICT` | Recursive PackStream containers |
| `NODE` | ID + labels + properties + element_id |
| `RELATIONSHIP` | ID + type + start/end + properties + element_id |
| `PATH` | Alternating nodes and relationships |

## Modules

| Module | Description |
| ------------ | ---------------------------------------------------------------- |
| `packstream` | Binary encoding format (markers, encode, decode) |
| `types` | `BoltValue` enum and graph/temporal/spatial types |
| `chunk` | Message framing (length-prefixed chunks) |
| `message` | Client and server message types, encode/decode |
| `server` | `BoltBackend` trait, session/transaction management, TCP server |
| `client` | `BoltConnection`, `BoltSession` (feature-gated with `client`) |
| `ws` | WebSocket adapter and server (feature-gated with `ws`) |
| `error` | `BoltError` enum with Neo4j-compatible codes |

## Feature Flags

| Feature  | Default | Description |
| -------- | ------- | --------------------------------------------- |
| `client` | off | Client library (`BoltConnection`, `BoltSession`) |
| `ws` | off | WebSocket transport (`WsStream`, `ws_serve`) |
| `tls` | off | TLS support via `tokio-rustls` |

Enable all:

```toml
boltr = { version = "0.5", features = ["client", "ws", "tls"] }
```

## Requirements

- Rust 1.100.0+ (edition 2024)

## License

Licensed under either of [Apache License, Version 2.0](http://www.apache.org/licenses/LICENSE-2.0) or [MIT license](http://opensource.org/licenses/MIT) at your option.
