//! The `BoltBackend` trait: core abstraction for Bolt server implementations.

use std::collections::HashMap;

use crate::error::BoltError;
use crate::server::auth::AuthInfo;
use crate::types::{BoltDict, BoltValue};

/// Opaque handle identifying a Bolt session (one per TCP connection).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionHandle(pub String);

/// Opaque handle identifying a transaction within a session.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TransactionHandle(pub String);

/// Configuration extracted from the HELLO message.
pub struct SessionConfig {
    pub user_agent: String,
    pub database: Option<String>,
}

/// A session property that can be modified.
pub enum SessionProperty {
    Database(String),
}

/// Transaction access mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessMode {
    Read,
    Write,
}

/// Authentication credentials extracted from HELLO/LOGON.
#[derive(Debug, Clone)]
pub struct AuthCredentials {
    pub scheme: String,
    pub principal: Option<String>,
    pub credentials: Option<String>,
}

/// A single row of query results.
#[derive(Debug, Clone)]
pub struct BoltRecord {
    pub values: Vec<BoltValue>,
}

/// Metadata about a query result set.
#[derive(Debug, Clone)]
pub struct ResultMetadata {
    pub columns: Vec<String>,
    pub extra: BoltDict,
}

/// A complete query result: metadata + records + summary.
#[derive(Debug, Clone)]
pub struct ResultStream {
    pub metadata: ResultMetadata,
    pub records: Vec<BoltRecord>,
    pub summary: BoltDict,
}

/// A server address with a role in the routing table.
#[derive(Debug, Clone)]
pub struct RoutingServer {
    pub addresses: Vec<String>,
    pub role: String,
}

/// Routing table returned by the ROUTE message handler.
#[derive(Debug, Clone)]
pub struct RoutingTable {
    /// Time-to-live in seconds for the routing table.
    pub ttl: i64,
    /// Database name.
    pub db: String,
    /// Server entries with roles (WRITE, READ, ROUTE).
    pub servers: Vec<RoutingServer>,
}

impl RoutingTable {
    /// The table of a single server that takes every role (WRITE, READ and
    /// ROUTE) at `address`, for the database `db`, valid for 300 seconds
    /// (Neo4j's default routing TTL; change `ttl` for another).
    ///
    /// ```
    /// use boltr::server::RoutingTable;
    ///
    /// let table = RoutingTable::single_server("db.example.com:7687", "neo4j");
    /// assert_eq!(table.ttl, 300);
    /// assert_eq!(table.servers.len(), 3);
    /// assert!(table.servers.iter().all(|s| s.addresses == ["db.example.com:7687"]));
    /// ```
    #[must_use]
    pub fn single_server(address: impl Into<String>, db: impl Into<String>) -> Self {
        let address = address.into();
        Self {
            ttl: 300,
            db: db.into(),
            servers: ["WRITE", "READ", "ROUTE"]
                .into_iter()
                .map(|role| RoutingServer {
                    addresses: vec![address.clone()],
                    role: role.to_string(),
                })
                .collect(),
        }
    }
}

/// The address the driver connected to: `address` in the routing context of
/// a ROUTE message.
///
/// Drivers put the host and port of the `neo4j://` URI the application used
/// there (`neo4j://db.example.com` gives `db.example.com:7687`), so a single
/// server can answer ROUTE with an address its clients reach whatever it is
/// bound to: `0.0.0.0`, a container port published under another number, a
/// TCP proxy. A server with a configured advertised address should prefer
/// that one, and fall back to this before its bind address.
///
/// ```
/// use boltr::server::routing_address;
/// use boltr::types::{BoltDict, BoltValue};
///
/// let context = BoltDict::from([(
///     "address".to_string(),
///     BoltValue::String("localhost:7687".to_string()),
/// )]);
/// assert_eq!(routing_address(&context), Some("localhost:7687"));
/// assert_eq!(routing_address(&BoltDict::new()), None);
/// ```
#[must_use]
pub fn routing_address(routing_context: &BoltDict) -> Option<&str> {
    routing_context.get("address").and_then(BoltValue::as_str)
}

/// Extracts bookmarks from a Bolt extra dict.
///
/// Drivers send bookmarks as `{"bookmarks": ["bk:1", "bk:2"]}` in the
/// extra field of BEGIN and RUN messages.
///
/// ```
/// use boltr::types::{BoltDict, BoltValue};
/// use boltr::server::extract_bookmarks;
///
/// let extra = BoltDict::from([
///     ("bookmarks".to_string(), BoltValue::List(vec![
///         BoltValue::String("bk:tx-1".to_string()),
///         BoltValue::String("bk:tx-2".to_string()),
///     ])),
/// ]);
/// let bookmarks = extract_bookmarks(&extra);
/// assert_eq!(bookmarks, vec!["bk:tx-1", "bk:tx-2"]);
///
/// // Returns empty vec when no bookmarks are present.
/// let empty = extract_bookmarks(&BoltDict::new());
/// assert!(empty.is_empty());
/// ```
pub fn extract_bookmarks(extra: &BoltDict) -> Vec<String> {
    match extra.get("bookmarks") {
        Some(BoltValue::List(list)) => list
            .iter()
            .filter_map(|v| match v {
                BoltValue::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The core backend trait that Bolt server implementations must provide.
///
/// One session maps to one TCP connection. The connection handler calls
/// these methods in response to Bolt messages.
///
/// # Bookmarks
///
/// Bookmarks enable causal consistency across transactions. Drivers send
/// bookmarks in the `extra` dict of BEGIN and RUN messages (key: `"bookmarks"`,
/// value: list of strings). Use [`extract_bookmarks`] to parse them.
///
/// After a successful COMMIT, the server should include `"bookmark"` in the
/// returned metadata dict. The driver will use this bookmark in subsequent
/// transactions to ensure causal ordering.
#[async_trait::async_trait]
pub trait BoltBackend: Send + Sync + 'static {
    // -- Session lifecycle --

    /// Create a new session. Called once during HELLO processing.
    async fn create_session(&self, config: &SessionConfig) -> Result<SessionHandle, BoltError>;

    /// Called after successful authentication to associate identity with a session.
    ///
    /// Backends can use this to scope session permissions based on the
    /// authenticated principal. Default implementation is a no-op.
    async fn set_session_auth(
        &self,
        _session: &SessionHandle,
        _auth_info: AuthInfo,
    ) -> Result<(), BoltError> {
        Ok(())
    }

    /// Close a session and release resources. Called on GOODBYE or disconnect.
    async fn close_session(&self, session: &SessionHandle) -> Result<(), BoltError>;

    /// Update a session property (e.g., switch database).
    async fn configure_session(
        &self,
        session: &SessionHandle,
        property: SessionProperty,
    ) -> Result<(), BoltError>;

    /// Reset session to clean state (default database, no transaction).
    async fn reset_session(&self, session: &SessionHandle) -> Result<(), BoltError>;

    // -- Query execution --

    /// Execute a query. The `extra` dict may contain `db`, `language`, `timeout`, etc.
    async fn execute(
        &self,
        session: &SessionHandle,
        query: &str,
        parameters: &HashMap<String, BoltValue>,
        extra: &BoltDict,
        transaction: Option<&TransactionHandle>,
    ) -> Result<ResultStream, BoltError>;

    // -- Transactions --

    /// Begin an explicit transaction.
    async fn begin_transaction(
        &self,
        session: &SessionHandle,
        extra: &BoltDict,
    ) -> Result<TransactionHandle, BoltError>;

    /// Commit the current explicit transaction.
    async fn commit(
        &self,
        session: &SessionHandle,
        transaction: &TransactionHandle,
    ) -> Result<BoltDict, BoltError>;

    /// Roll back the current explicit transaction.
    async fn rollback(
        &self,
        session: &SessionHandle,
        transaction: &TransactionHandle,
    ) -> Result<(), BoltError>;

    // -- Interruption --

    /// Stops the work `session` is doing: the client sent RESET, or
    /// disconnected without GOODBYE, while [`execute`](Self::execute) or
    /// [`begin_transaction`](Self::begin_transaction) ran for it.
    ///
    /// RESET is Bolt's "stop what you are doing", which drivers send to
    /// abandon a statement (and cypher-shell sends on Ctrl-C). A backend
    /// that can cancel running work should do it here and let the running
    /// call return an error (Neo4j answers with
    /// `Neo.ClientError.Transaction.Terminated`). The connection sends that
    /// answer, IGNORED for the messages the client sent before the RESET, and
    /// then handles the RESET as usual ([`reset_session`](Self::reset_session)).
    /// After a disconnect it cleans up as always: the open transaction is
    /// rolled back and the session closed. A GOODBYE does not interrupt: a
    /// driver that writes and then says GOODBYE expects the write to finish.
    ///
    /// An interrupt is for the session, not for one call: it can arrive
    /// before the call has started (a driver that sends RUN, PULL and RESET
    /// in one write) or after it has returned. Record it on the session,
    /// check it when `execute` or `begin_transaction` starts as well as while
    /// it runs, and clear it in [`reset_session`](Self::reset_session) or
    /// [`close_session`](Self::close_session): the connection calls one of
    /// them before the session's next `execute` or `begin_transaction`.
    ///
    /// Called at most once per call. The call runs on a task of its own, so
    /// `interrupt` reaches it even while it holds its thread (for example in
    /// `tokio::task::block_in_place`); `interrupt` runs on the connection's
    /// task and should return quickly. The default does nothing: the call
    /// runs to completion. A backend that wraps another should forward it.
    async fn interrupt(&self, _session: &SessionHandle) {}

    // -- Server info --

    /// Returns metadata to include in the HELLO SUCCESS response.
    async fn get_server_info(&self) -> Result<BoltDict, BoltError>;

    // -- Routing --

    /// Returns a routing table for cluster-aware drivers.
    ///
    /// The default implementation returns an error indicating that routing
    /// is not supported. Single-server backends should override this to
    /// return a table pointing to themselves, at an address the client can
    /// reach: a bind address such as `0.0.0.0:7687` sends `neo4j://` drivers
    /// nowhere. [`routing_address`] gives the address the client connected
    /// to and [`RoutingTable::single_server`] builds the table:
    ///
    /// ```rust,ignore
    /// async fn route(
    ///     &self,
    ///     routing_context: &BoltDict,
    ///     _bookmarks: &[String],
    ///     db: Option<&str>,
    /// ) -> Result<RoutingTable, BoltError> {
    ///     let address = self
    ///         .advertised_address // configured, if any
    ///         .as_deref()
    ///         .or_else(|| routing_address(routing_context))
    ///         .unwrap_or(&self.bind_address);
    ///     Ok(RoutingTable::single_server(address, db.unwrap_or("neo4j")))
    /// }
    /// ```
    async fn route(
        &self,
        _routing_context: &BoltDict,
        _bookmarks: &[String],
        _db: Option<&str>,
    ) -> Result<RoutingTable, BoltError> {
        Err(BoltError::Protocol("routing not supported".into()))
    }
}
