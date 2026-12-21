//! Per-TCP-connection Bolt handler.

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::BytesMut;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::Instant;

use crate::chunk::reader::DEFAULT_MAX_MESSAGE_SIZE;
use crate::chunk::{ChunkReader, ChunkWriter};
use crate::error::{BoltError, failure_metadata};
use crate::message::decode::decode_client_message;
use crate::message::encode::encode_server_message;
use crate::message::request::ClientMessage;
use crate::message::response::ServerMessage;
use crate::message::sig;
use crate::packstream::marker::TINY_STRUCT_NIBBLE;
use crate::server::auth::AuthValidator;
use crate::server::backend::{
    AuthCredentials, BoltBackend, BoltRecord, SessionConfig, SessionHandle, SessionProperty,
    TransactionHandle,
};
use crate::server::builder::DEFAULT_MAX_UNAUTHENTICATED_MESSAGE_SIZE;
use crate::server::session_manager::SessionManager;
use crate::server::state_machine::ConnectionState;
use crate::status;
use crate::types::{BoltDict, BoltValue};

/// How long a closing connection keeps draining client input (see
/// `Connection::close_gracefully`).
const CLOSE_LINGER: Duration = Duration::from_secs(1);

/// Maximum number of results a transaction may keep open at once. Each one
/// buffers its records until it is pulled or discarded.
const MAX_OPEN_RESULTS: usize = 1024;

/// RECORDs of a PULL are queued and written together, at the SUCCESS that
/// ends the batch or once this many bytes are queued, so a result streams in
/// few writes (and TCP packets or TLS records) instead of one per record.
const WRITE_BATCH: usize = 64 * 1024;

/// Messages, and their bytes, read ahead while a backend call runs (see
/// `interruptible`): the connection stops reading once this many are waiting,
/// until the call returns. Thresholds, not caps: the last read can add one
/// message of up to the maximum message size.
const MAX_READ_AHEAD: usize = 64;
const MAX_READ_AHEAD_BYTES: usize = 256 * 1024;

/// Buffered query results waiting for PULL/DISCARD.
struct PendingResult {
    records: Vec<BoltRecord>,
    offset: usize,
    summary: BoltDict,
}

/// Results of RUN statements that have not been fully pulled or discarded.
///
/// Inside an explicit transaction several results can be open at once
/// (Bolt 4.0+): every RUN gets a query id (`qid`, reported in its SUCCESS),
/// and PULL or DISCARD select a result with `{"qid": n}`, where `-1` (the
/// default) means the most recent RUN. In auto-commit mode at most one result
/// is open.
#[derive(Default)]
struct OpenResults {
    /// Open results keyed by qid.
    results: BTreeMap<i64, PendingResult>,
    /// qid of the most recent RUN, which `qid: -1` refers to.
    last_qid: Option<i64>,
    /// qid of the next RUN in the current transaction.
    next_qid: i64,
}

impl OpenResults {
    /// Forgets every open result and restarts qids at 0.
    fn clear(&mut self) {
        *self = Self::default();
    }

    fn is_empty(&self) -> bool {
        self.results.is_empty()
    }

    fn ensure_capacity(&self) -> Result<(), BoltError> {
        if self.results.len() >= MAX_OPEN_RESULTS {
            return Err(BoltError::Protocol(format!(
                "too many open results in this transaction (limit {MAX_OPEN_RESULTS}); \
                 pull or discard some first"
            )));
        }
        Ok(())
    }

    /// Registers the result of a RUN and returns its qid.
    fn open(&mut self, result: PendingResult) -> i64 {
        let qid = self.next_qid;
        self.next_qid = self.next_qid.saturating_add(1);
        self.results.insert(qid, result);
        self.last_qid = Some(qid);
        qid
    }

    /// Finds the result a PULL or DISCARD refers to.
    fn select(
        &mut self,
        extra: &BoltDict,
        message: &str,
    ) -> Result<(i64, &mut PendingResult), BoltError> {
        let qid = match extra.get("qid") {
            None | Some(BoltValue::Integer(-1)) => self
                .last_qid
                .filter(|qid| self.results.contains_key(qid))
                .ok_or_else(|| {
                    BoltError::Protocol(format!(
                        "no pending result to {}",
                        message.to_ascii_lowercase()
                    ))
                })?,
            Some(BoltValue::Integer(qid)) if *qid >= 0 => *qid,
            Some(BoltValue::Integer(qid)) => {
                return Err(BoltError::Protocol(format!(
                    "invalid {message} qid: {qid}, must be -1 or a query id"
                )));
            }
            Some(other) => {
                return Err(BoltError::Protocol(format!(
                    "{message} qid must be an Integer, got {}",
                    other.type_name()
                )));
            }
        };
        let result = self
            .results
            .get_mut(&qid)
            .ok_or_else(|| BoltError::Protocol(format!("no open result with qid {qid}")))?;
        Ok((qid, result))
    }
}

/// Handles a single Bolt TCP connection.
pub struct Connection<R, W, B: BoltBackend> {
    reader: ChunkReader<R>,
    writer: ChunkWriter<W>,
    backend: Arc<B>,
    session_manager: Arc<SessionManager>,
    auth_validator: Option<Arc<dyn AuthValidator>>,
    state: ConnectionState,
    /// Set only by a successful LOGON and cleared by LOGOFF. Checked
    /// independently of `state` before any message that needs an
    /// authenticated connection is dispatched.
    authenticated: bool,
    /// How long an unauthenticated connection may stay open.
    auth_timeout: Option<Duration>,
    /// When the current unauthenticated phase must end (see `auth_timeout`).
    auth_deadline: Option<Instant>,
    session: Option<SessionHandle>,
    transaction: Option<TransactionHandle>,
    results: OpenResults,
    /// Reads done while a backend call ran, handled before reading on.
    read_ahead: VecDeque<Result<BytesMut, BoltError>>,
    peer_addr: SocketAddr,
    /// The negotiated Bolt version, which decides the form of FAILURE.
    version: (u8, u8),
    /// Set once reading failed (the peer closed or the stream broke).
    peer_gone: bool,
    /// Message size limit once authenticated.
    max_message_size: usize,
    /// Message size limit before authentication (HELLO, LOGON). A decoded
    /// message can take far more memory than its encoded size, so this keeps
    /// what an unauthenticated client can make the server allocate small.
    max_unauthenticated_message_size: usize,
}

impl<R, W, B> Connection<R, W, B>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    B: BoltBackend,
{
    pub fn new(
        reader: R,
        writer: W,
        backend: Arc<B>,
        session_manager: Arc<SessionManager>,
        auth_validator: Option<Arc<dyn AuthValidator>>,
        peer_addr: SocketAddr,
        max_message_size: Option<usize>,
    ) -> Self {
        let max_message_size = max_message_size.unwrap_or(DEFAULT_MAX_MESSAGE_SIZE);
        let max_unauthenticated_message_size = DEFAULT_MAX_UNAUTHENTICATED_MESSAGE_SIZE;
        let mut chunk_reader = ChunkReader::new(reader);
        chunk_reader.set_max_message_size(max_unauthenticated_message_size.min(max_message_size));
        Self {
            reader: chunk_reader,
            writer: ChunkWriter::new(writer),
            backend,
            session_manager,
            auth_validator,
            state: ConnectionState::Negotiation,
            authenticated: false,
            auth_timeout: None,
            auth_deadline: None,
            session: None,
            transaction: None,
            results: OpenResults::default(),
            read_ahead: VecDeque::new(),
            peer_addr,
            version: (5, 4),
            peer_gone: false,
            max_message_size,
            max_unauthenticated_message_size,
        }
    }

    /// Sets the Bolt version the handshake negotiated (the one
    /// [`server_handshake`](crate::server::handshake::server_handshake)
    /// returns). FAILURE takes its form: from Bolt 5.7 it carries
    /// `neo4j_code` and `gql_status` instead of `code`. Without this call the
    /// connection sends the Bolt 5.4 form.
    pub fn set_version(&mut self, version: (u8, u8)) {
        self.version = version;
    }

    /// Sets the message size limit that applies before authentication
    /// (capped by the general maximum message size), as
    /// [`BoltServer::max_unauthenticated_message_size`](crate::server::BoltServer::max_unauthenticated_message_size)
    /// does for the connections it accepts. Without this call it is
    /// [`DEFAULT_MAX_UNAUTHENTICATED_MESSAGE_SIZE`].
    pub fn set_max_unauthenticated_message_size(&mut self, bytes: usize) {
        self.max_unauthenticated_message_size = bytes;
        self.apply_message_size_limit();
    }

    /// Applies the message size limit for the current authentication state.
    fn apply_message_size_limit(&mut self) {
        let limit = if self.authenticated {
            self.max_message_size
        } else {
            self.max_unauthenticated_message_size
                .min(self.max_message_size)
        };
        self.reader.set_max_message_size(limit);
    }

    /// Closes the connection if it has not authenticated by `deadline`, and
    /// again if it stays unauthenticated for `timeout` after a LOGOFF.
    ///
    /// [`BoltServer::handshake_timeout`](crate::server::BoltServer::handshake_timeout)
    /// does this for the connections it accepts, with `deadline` measured
    /// from the accept: for a connection built by hand, pass the moment it
    /// was accepted plus `timeout`. Without this call an unauthenticated
    /// connection may stay open indefinitely.
    pub fn set_auth_deadline(&mut self, timeout: Duration, deadline: Instant) {
        self.auth_timeout = Some(timeout);
        self.auth_deadline = Some(deadline);
    }

    /// Runs the connection lifecycle: message loop, then cleanup.
    ///
    /// The Bolt handshake is performed before constructing the `Connection`,
    /// so it starts in the `Negotiation` state waiting for HELLO. Cleanup
    /// (rolling back an open transaction and closing the backend session)
    /// runs however the loop ends, including on write errors.
    pub async fn run(&mut self) -> Result<(), BoltError> {
        let result = self.message_loop().await;
        if result.is_err() {
            // A write failed: the peer is unreachable.
            self.peer_gone = true;
        }
        self.cleanup().await;
        self.close_gracefully().await;
        result
    }

    /// Ends a connection the server decided to close (GOODBYE, a fatal
    /// FAILURE, an oversized message, a timeout) without losing the last
    /// response.
    ///
    /// Closing a socket that still has unread input makes the operating
    /// system send a reset, which can destroy a FAILURE the client has not
    /// read yet. So the write side is shut down first (the client sees the
    /// end of the stream after the FAILURE) and pending input is drained for
    /// up to [`CLOSE_LINGER`].
    async fn close_gracefully(&mut self) {
        if self.peer_gone {
            return;
        }
        if self.writer.get_mut().shutdown().await.is_err() {
            return;
        }
        let reader = self.reader.get_mut();
        let drain = async {
            let mut sink = [0u8; 4096];
            while let Ok(read) = reader.read(&mut sink).await {
                if read == 0 {
                    break;
                }
            }
        };
        let _ = tokio::time::timeout(CLOSE_LINGER, drain).await;
    }

    async fn message_loop(&mut self) -> Result<(), BoltError> {
        while self.state != ConnectionState::Defunct {
            let Some(msg_bytes) = self.next_message().await else {
                break;
            };

            if let Some(ref session) = self.session {
                // Detect if idle reaper closed our session.
                if !self.session_manager.contains(&session.0) {
                    tracing::debug!(%self.peer_addr, "session reaped by idle timeout");
                    self.session = None;
                    self.transaction = None;
                    break;
                }
                // Any message, not only RUN, counts as activity.
                self.session_manager.touch(&session.0);
            }

            if msg_bytes.is_empty() {
                // NOOP / keep-alive.
                continue;
            }

            if !is_signal(&msg_bytes, sig::RESET)
                && self
                    .read_ahead
                    .iter()
                    .flatten()
                    .any(|m| is_signal(m, sig::RESET))
            {
                // A RESET read while the backend worked interrupts every
                // message before it that has not started (Bolt's INTERRUPTED
                // state).
                self.send_ignored().await?;
                continue;
            }

            let msg = match decode_client_message(&msg_bytes) {
                Ok(msg) => msg,
                Err(e) => {
                    tracing::warn!(%self.peer_addr, error = %e, "decode error");
                    self.send_failure(status::REQUEST_INVALID_FORMAT, &e.to_string())
                        .await?;
                    self.state = self.state.after_protocol_violation();
                    continue;
                }
            };

            if !self.state.accepts(&msg) {
                tracing::debug!(
                    %self.peer_addr,
                    state = %self.state,
                    msg = message_name(&msg),
                    "message not allowed in current state",
                );
                if matches!(msg, ClientMessage::Goodbye) {
                    self.state = ConnectionState::Defunct;
                    break;
                }
                if self.state == ConnectionState::Failed {
                    // Spec: in FAILED everything but RESET and GOODBYE is IGNORED.
                    self.send_ignored().await?;
                } else {
                    let message = format!(
                        "message {} cannot be handled in state {}",
                        message_name(&msg),
                        self.state
                    );
                    self.send_failure(status::REQUEST_INVALID, &message).await?;
                    self.state = self.state.after_protocol_violation();
                }
                continue;
            }

            if !self.authenticated && requires_authentication(&msg) {
                // Unreachable through the state machine; fail closed anyway.
                tracing::warn!(
                    %self.peer_addr,
                    msg = message_name(&msg),
                    "message before authentication",
                );
                self.send_failure(status::UNAUTHORIZED, "authentication required")
                    .await?;
                self.state = ConnectionState::Defunct;
                break;
            }

            // Handlers change the state only once they succeed.
            let state_on_failure = self.state.transition_failure(&msg);
            if let Err(e) = self.handle_message(msg).await {
                tracing::debug!(%self.peer_addr, error = %e, "handler error");
                let meta = e.to_failure_metadata_for(self.version);
                self.send_message(&ServerMessage::Failure { metadata: meta })
                    .await?;
                self.state = state_on_failure;
            }

            if let Some(ref session) = self.session {
                self.session_manager.touch(&session.0);
            }
        }
        Ok(())
    }

    /// Reads the next message, or returns `None` when the connection should
    /// close (peer closed, I/O error, framing violation or authentication
    /// timeout). Reads done ahead while a backend call ran come first.
    async fn next_message(&mut self) -> Option<BytesMut> {
        let read = if let Some(read) = self.read_ahead.pop_front() {
            read
        } else if let (false, Some(deadline)) = (self.authenticated, self.auth_deadline) {
            if let Ok(result) = tokio::time::timeout_at(deadline, self.reader.read_message()).await
            {
                result
            } else {
                tracing::debug!(%self.peer_addr, "authentication timed out");
                return None;
            }
        } else {
            self.reader.read_message().await
        };

        match read {
            Ok(bytes) => Some(bytes),
            Err(BoltError::Io(e)) => {
                tracing::debug!(%self.peer_addr, error = %e, "read error");
                self.peer_gone = true;
                None
            }
            Err(e) => {
                // Framing violation (for example an oversized message). The
                // stream position is unknown now, so report and close.
                tracing::warn!(%self.peer_addr, error = %e, "framing error");
                let _ = self
                    .send_failure(status::REQUEST_INVALID, &e.to_string())
                    .await;
                None
            }
        }
    }

    /// Rolls back any open transaction and closes the backend session,
    /// unless the idle reaper already did.
    async fn cleanup(&mut self) {
        self.results.clear();
        let transaction = self.transaction.take();
        let Some(session) = self.session.take() else {
            return;
        };
        if !self.session_manager.remove_if_present(&session.0) {
            // Reaped while this connection was waiting: already closed.
            return;
        }
        if let Some(tx) = transaction
            && let Err(e) = self.backend.rollback(&session, &tx).await
        {
            tracing::debug!(%self.peer_addr, error = %e, "rollback on disconnect failed");
        }
        if let Err(e) = self.backend.close_session(&session).await {
            tracing::debug!(%self.peer_addr, error = %e, "close_session failed");
        }
    }

    async fn handle_message(&mut self, msg: ClientMessage) -> Result<(), BoltError> {
        match msg {
            ClientMessage::Hello { extra } => self.handle_hello(&extra).await,
            ClientMessage::Logon { auth } => self.handle_logon(&auth).await,
            ClientMessage::Logoff => self.handle_logoff().await,
            ClientMessage::Goodbye => {
                self.state = ConnectionState::Defunct;
                Ok(())
            }
            ClientMessage::Reset => self.handle_reset().await,
            ClientMessage::Run {
                query,
                parameters,
                extra,
            } => self.handle_run(query, parameters, extra).await,
            ClientMessage::Pull { extra } => self.handle_pull(&extra).await,
            ClientMessage::Discard { extra } => self.handle_discard(&extra).await,
            ClientMessage::Begin { extra } => self.handle_begin(extra).await,
            ClientMessage::Commit => self.handle_commit().await,
            ClientMessage::Rollback => self.handle_rollback().await,
            ClientMessage::Route {
                routing,
                bookmarks,
                extra,
            } => self.handle_route(&routing, &bookmarks, &extra).await,
            ClientMessage::Telemetry { .. } => self.handle_telemetry().await,
        }
    }

    async fn handle_hello(&mut self, extra: &BoltDict) -> Result<(), BoltError> {
        let user_agent = extra
            .get("user_agent")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();

        let config = SessionConfig {
            user_agent,
            database: None,
        };

        let session = self.backend.create_session(&config).await?;
        if let Err(e) = self
            .session_manager
            .register(session.clone(), self.peer_addr)
        {
            // Do not leak the backend session when the session limit is hit.
            let _ = self.backend.close_session(&session).await;
            return Err(e);
        }
        self.session = Some(session);

        let mut metadata = self.backend.get_server_info().await.unwrap_or_default();
        metadata
            .entry("connection_id".into())
            .or_insert_with(|| BoltValue::String(uuid::Uuid::new_v4().to_string()));
        // Connection hints (Bolt 5.1+); the backend may provide its own.
        metadata
            .entry("hints".into())
            .or_insert_with(|| BoltValue::Dict(BoltDict::new()));

        self.send_message(&ServerMessage::Success { metadata })
            .await?;
        self.state = self.state.transition_success(&ClientMessage::Hello {
            extra: BoltDict::new(),
        });
        Ok(())
    }

    async fn handle_logon(&mut self, auth: &BoltDict) -> Result<(), BoltError> {
        let auth_info = if let Some(ref validator) = self.auth_validator {
            let creds = AuthCredentials {
                scheme: auth
                    .get("scheme")
                    .and_then(|v| v.as_str())
                    .unwrap_or("none")
                    .to_string(),
                principal: auth
                    .get("principal")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                credentials: auth
                    .get("credentials")
                    .and_then(|v| v.as_str())
                    .map(String::from),
            };
            let context = crate::server::auth::AuthContext::new(self.peer_addr);
            Some(validator.validate(&creds, &context).await?)
        } else {
            None
        };

        let credentials_expired = auth_info
            .as_ref()
            .is_some_and(|info| info.credentials_expired);

        if let (Some(session), Some(info)) = (&self.session, auth_info) {
            self.backend.set_session_auth(session, info).await?;
        }

        let mut metadata = BoltDict::new();
        if credentials_expired {
            metadata.insert("credentials_expired".into(), BoltValue::Boolean(true));
        }

        self.send_message(&ServerMessage::Success { metadata })
            .await?;
        self.authenticated = true;
        self.apply_message_size_limit();
        self.state = self.state.transition_success(&ClientMessage::Logon {
            auth: BoltDict::new(),
        });
        Ok(())
    }

    async fn handle_logoff(&mut self) -> Result<(), BoltError> {
        // Clear any in-flight state: abort pending transaction, discard results.
        if let (Some(session), Some(tx)) = (&self.session, self.transaction.take()) {
            let _ = self.backend.rollback(session, &tx).await;
        }
        self.results.clear();

        // Notify the backend that the session is de-authenticated.
        if let Some(ref session) = self.session {
            self.backend.reset_session(session).await?;
        }

        self.send_message(&ServerMessage::Success {
            metadata: BoltDict::new(),
        })
        .await?;
        self.authenticated = false;
        self.apply_message_size_limit();
        // A new LOGON must arrive within the authentication timeout.
        self.auth_deadline = self.auth_timeout.map(|timeout| Instant::now() + timeout);
        self.state = self.state.transition_success(&ClientMessage::Logoff);
        Ok(())
    }

    async fn handle_reset(&mut self) -> Result<(), BoltError> {
        // Abort any pending transaction.
        if let (Some(session), Some(tx)) = (&self.session, self.transaction.take()) {
            let _ = self.backend.rollback(session, &tx).await;
        }
        self.results.clear();

        if let Some(ref session) = self.session {
            self.backend.reset_session(session).await?;
        }

        self.send_message(&ServerMessage::Success {
            metadata: BoltDict::new(),
        })
        .await?;
        // RESET never authenticates: without a completed LOGON there is no
        // READY state to return to.
        self.state = if self.authenticated {
            ConnectionState::Ready
        } else {
            ConnectionState::Defunct
        };
        Ok(())
    }

    async fn handle_run(
        &mut self,
        query: String,
        parameters: BoltDict,
        extra: BoltDict,
    ) -> Result<(), BoltError> {
        let session = self
            .session
            .clone()
            .ok_or_else(|| BoltError::Session("no active session".into()))?;

        // Switch database if requested.
        if let Some(BoltValue::String(db)) = extra.get("db") {
            self.backend
                .configure_session(&session, SessionProperty::Database(db.clone()))
                .await?;
        }

        let in_transaction = self.transaction.is_some();
        if in_transaction {
            self.results.ensure_capacity()?;
        }

        let (backend, transaction) = (Arc::clone(&self.backend), self.transaction.clone());
        let call_session = session.clone();
        let execute = async move {
            backend
                .execute(
                    &call_session,
                    &query,
                    &parameters,
                    &extra,
                    transaction.as_ref(),
                )
                .await
        };
        let result = self.interruptible(&session, execute).await?;

        let mut meta = BoltDict::new();
        meta.insert(
            "fields".into(),
            BoltValue::List(
                result
                    .metadata
                    .columns
                    .into_iter()
                    .map(BoltValue::String)
                    .collect(),
            ),
        );
        meta.insert("t_first".into(), BoltValue::Integer(0));

        // Buffer results for PULL. Auto-commit mode has a single result.
        if !in_transaction {
            self.results.clear();
        }
        let qid = self.results.open(PendingResult {
            records: result.records,
            offset: 0,
            summary: result.summary,
        });
        if in_transaction {
            // Lets the client PULL or DISCARD this result later by qid.
            meta.insert("qid".into(), BoltValue::Integer(qid));
        }

        self.send_message(&ServerMessage::Success { metadata: meta })
            .await?;

        let transition_msg = ClientMessage::Run {
            query: String::new(),
            parameters: BoltDict::new(),
            extra: BoltDict::new(),
        };
        self.state = self.state.transition_success(&transition_msg);
        Ok(())
    }

    async fn handle_pull(&mut self, extra: &BoltDict) -> Result<(), BoltError> {
        let n = requested_count(extra, "PULL")?;
        let (qid, pending) = self.results.select(extra, "PULL")?;

        let total = pending.records.len();
        let start = pending.offset.min(total);
        let end = n.map_or(total, |n| start.saturating_add(n).min(total));
        pending.offset = end;

        // Each record is sent exactly once, so move it out instead of cloning.
        let batch: Vec<Vec<BoltValue>> = pending.records[start..end]
            .iter_mut()
            .map(|record| std::mem::take(&mut record.values))
            .collect();

        for data in batch {
            self.queue_record(data).await?;
        }

        // Its SUCCESS writes the queued records.
        self.finish_stream_batch(qid, end < total).await
    }

    async fn handle_discard(&mut self, extra: &BoltDict) -> Result<(), BoltError> {
        let n = requested_count(extra, "DISCARD")?;
        let (qid, pending) = self.results.select(extra, "DISCARD")?;

        let total = pending.records.len();
        let start = pending.offset.min(total);
        let end = n.map_or(total, |n| start.saturating_add(n).min(total));
        pending.offset = end;
        for record in &mut pending.records[start..end] {
            record.values = Vec::new();
        }

        self.finish_stream_batch(qid, end < total).await
    }

    /// Sends the SUCCESS that ends a PULL or DISCARD batch. When the result
    /// is exhausted it carries the result summary (bookmark, stats, ...), and
    /// once no result is open the connection leaves the streaming state.
    async fn finish_stream_batch(&mut self, qid: i64, has_more: bool) -> Result<(), BoltError> {
        let mut meta = BoltDict::new();
        meta.insert("has_more".into(), BoltValue::Boolean(has_more));
        if !has_more && let Some(pending) = self.results.results.remove(&qid) {
            meta.extend(pending.summary);
        }

        self.send_message(&ServerMessage::Success { metadata: meta })
            .await?;
        if self.results.is_empty() {
            self.state = self.state.complete_streaming();
        }
        Ok(())
    }

    async fn handle_begin(&mut self, extra: BoltDict) -> Result<(), BoltError> {
        let session = self
            .session
            .clone()
            .ok_or_else(|| BoltError::Session("no active session".into()))?;

        // Switch database if requested.
        if let Some(BoltValue::String(db)) = extra.get("db") {
            self.backend
                .configure_session(&session, SessionProperty::Database(db.clone()))
                .await?;
        }

        let backend = Arc::clone(&self.backend);
        let call_session = session.clone();
        let begin = async move { backend.begin_transaction(&call_session, &extra).await };
        let tx = self.interruptible(&session, begin).await?;
        self.transaction = Some(tx);
        self.results.clear();

        self.send_message(&ServerMessage::Success {
            metadata: BoltDict::new(),
        })
        .await?;
        self.state = self.state.transition_success(&ClientMessage::Begin {
            extra: BoltDict::new(),
        });
        Ok(())
    }

    async fn handle_commit(&mut self) -> Result<(), BoltError> {
        let session = self
            .session
            .as_ref()
            .ok_or_else(|| BoltError::Session("no active session".into()))?;
        let tx = self
            .transaction
            .take()
            .ok_or_else(|| BoltError::Transaction("no active transaction".into()))?;

        let metadata = self.backend.commit(session, &tx).await?;

        self.send_message(&ServerMessage::Success { metadata })
            .await?;
        self.state = self.state.transition_success(&ClientMessage::Commit);
        Ok(())
    }

    async fn handle_rollback(&mut self) -> Result<(), BoltError> {
        let session = self
            .session
            .as_ref()
            .ok_or_else(|| BoltError::Session("no active session".into()))?;
        let tx = self
            .transaction
            .take()
            .ok_or_else(|| BoltError::Transaction("no active transaction".into()))?;

        // ROLLBACK may arrive while results are still open.
        self.results.clear();
        self.backend.rollback(session, &tx).await?;

        self.send_message(&ServerMessage::Success {
            metadata: BoltDict::new(),
        })
        .await?;
        self.state = self.state.transition_success(&ClientMessage::Rollback);
        Ok(())
    }

    async fn handle_route(
        &mut self,
        routing: &BoltDict,
        bookmarks: &[String],
        extra: &BoltDict,
    ) -> Result<(), BoltError> {
        let db = extra.get("db").and_then(|v| v.as_str());

        let table = self.backend.route(routing, bookmarks, db).await?;

        let servers: Vec<BoltValue> = table
            .servers
            .iter()
            .map(|s| {
                BoltValue::Dict(BoltDict::from([
                    (
                        "addresses".into(),
                        BoltValue::List(
                            s.addresses
                                .iter()
                                .map(|a| BoltValue::String(a.clone()))
                                .collect(),
                        ),
                    ),
                    ("role".into(), BoltValue::String(s.role.clone())),
                ]))
            })
            .collect();

        let rt = BoltDict::from([
            ("ttl".into(), BoltValue::Integer(table.ttl)),
            ("db".into(), BoltValue::String(table.db)),
            ("servers".into(), BoltValue::List(servers)),
        ]);

        let metadata = BoltDict::from([("rt".into(), BoltValue::Dict(rt))]);

        self.send_message(&ServerMessage::Success { metadata })
            .await?;
        self.state = self.state.transition_success(&ClientMessage::Route {
            routing: BoltDict::new(),
            bookmarks: vec![],
            extra: BoltDict::new(),
        });
        Ok(())
    }

    async fn handle_telemetry(&mut self) -> Result<(), BoltError> {
        // Telemetry is a no-op acknowledgment (Bolt 5.4+).
        self.send_message(&ServerMessage::Success {
            metadata: BoltDict::new(),
        })
        .await?;
        self.state = self
            .state
            .transition_success(&ClientMessage::Telemetry { api: 0 });
        Ok(())
    }

    // -- Helpers --

    /// Sends `msg`, after any queued records, and flushes.
    async fn send_message(&mut self, msg: &ServerMessage) -> Result<(), BoltError> {
        let mut buf = BytesMut::new();
        encode_server_message(&mut buf, msg);
        self.writer.write_message(&buf).await?;
        self.writer.flush().await?;
        Ok(())
    }

    /// Queues a RECORD for the next `send_message`, writing the queue out
    /// once it holds [`WRITE_BATCH`] bytes.
    async fn queue_record(&mut self, data: Vec<BoltValue>) -> Result<(), BoltError> {
        let mut buf = BytesMut::new();
        encode_server_message(&mut buf, &ServerMessage::Record { data });
        self.writer.queue_message(&buf);
        if self.writer.queued_len() >= WRITE_BATCH {
            self.writer.write_queued().await?;
            // WebSocket sends what was written as one message only on flush.
            self.writer.flush().await?;
        }
        Ok(())
    }

    async fn send_failure(&mut self, code: &str, message: &str) -> Result<(), BoltError> {
        let metadata = failure_metadata(code, message.to_string(), self.version);
        self.send_message(&ServerMessage::Failure { metadata })
            .await
    }

    async fn send_ignored(&mut self) -> Result<(), BoltError> {
        self.send_message(&ServerMessage::Ignored).await
    }

    /// Runs a backend call for `session` while reading on, so a RESET or a
    /// client that went away is noticed before the call ends.
    ///
    /// The call runs on a task of its own: a backend may block its thread
    /// (`block_in_place`), and this task must still read. A RESET, the end
    /// of the input or a read error calls [`BoltBackend::interrupt`] (once),
    /// whether the call has started yet or has already returned: the backend
    /// keeps it for the session until `reset_session` or `close_session`.
    /// Every read goes to `read_ahead`, which the message loop handles after
    /// the call, in order (see [`can_read_ahead`] for when reading stops).
    async fn interruptible<T: Send + 'static>(
        &mut self,
        session: &SessionHandle,
        call: impl Future<Output = Result<T, BoltError>> + Send + 'static,
    ) -> Result<T, BoltError> {
        let mut call = AbortOnDrop(tokio::spawn(call));
        loop {
            tokio::select! {
                joined = &mut call.0 => {
                    return match joined {
                        Ok(output) => output,
                        Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
                        Err(e) => Err(BoltError::backend(e)),
                    };
                }
                read = self.reader.read_message(), if can_read_ahead(&self.read_ahead) => {
                    if read.as_ref().is_ok_and(BytesMut::is_empty) {
                        continue; // NOOP
                    }
                    let interrupt = read.as_ref().map_or(true, |message| is_signal(message, sig::RESET));
                    self.read_ahead.push_back(read);
                    if interrupt {
                        self.backend.interrupt(session).await;
                    }
                }
            }
        }
    }
}

/// Aborts a backend call when the connection stops waiting for it (its
/// future is dropped), as dropping the call itself would.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Whether to read on while a backend call runs: not after a RESET (it
/// already interrupted), a GOODBYE (the end of input after it is an orderly
/// close, so the statements before it finish) or an error, nor once
/// [`MAX_READ_AHEAD`] messages or [`MAX_READ_AHEAD_BYTES`] are waiting.
fn can_read_ahead(read_ahead: &VecDeque<Result<BytesMut, BoltError>>) -> bool {
    let ended = read_ahead.back().is_some_and(|read| {
        read.as_ref().map_or(true, |message| {
            is_signal(message, sig::RESET) || is_signal(message, sig::GOODBYE)
        })
    });
    let bytes: usize = read_ahead.iter().flatten().map(BytesMut::len).sum();
    !ended && read_ahead.len() < MAX_READ_AHEAD && bytes < MAX_READ_AHEAD_BYTES
}

/// Whether `message` is the fieldless message `signature` (RESET, GOODBYE).
fn is_signal(message: &[u8], signature: u8) -> bool {
    message == [TINY_STRUCT_NIBBLE, signature]
}

/// Parses the `n` entry of a PULL or DISCARD extra dictionary.
///
/// Returns `None` for "all remaining" (`-1`, or no `n` at all) and the
/// requested batch size otherwise. Zero, other negative values and
/// non-integers are rejected, as in the Bolt specification.
fn requested_count(extra: &BoltDict, message: &str) -> Result<Option<usize>, BoltError> {
    match extra.get("n") {
        None | Some(BoltValue::Integer(-1)) => Ok(None),
        Some(BoltValue::Integer(n)) if *n > 0 => {
            Ok(Some(usize::try_from(*n).unwrap_or(usize::MAX)))
        }
        Some(BoltValue::Integer(n)) => Err(BoltError::Protocol(format!(
            "invalid {message} n value: {n}, must be -1 or positive"
        ))),
        Some(other) => Err(BoltError::Protocol(format!(
            "{message} n must be an Integer, got {}",
            other.type_name()
        ))),
    }
}

/// Whether a message may only be processed on an authenticated connection.
fn requires_authentication(msg: &ClientMessage) -> bool {
    !matches!(
        msg,
        ClientMessage::Hello { .. } | ClientMessage::Logon { .. } | ClientMessage::Goodbye
    )
}

/// The message name without its payload (unlike `Display`, which includes
/// the query text of a RUN).
fn message_name(msg: &ClientMessage) -> &'static str {
    match msg {
        ClientMessage::Hello { .. } => "HELLO",
        ClientMessage::Logon { .. } => "LOGON",
        ClientMessage::Logoff => "LOGOFF",
        ClientMessage::Goodbye => "GOODBYE",
        ClientMessage::Reset => "RESET",
        ClientMessage::Run { .. } => "RUN",
        ClientMessage::Pull { .. } => "PULL",
        ClientMessage::Discard { .. } => "DISCARD",
        ClientMessage::Begin { .. } => "BEGIN",
        ClientMessage::Commit => "COMMIT",
        ClientMessage::Rollback => "ROLLBACK",
        ClientMessage::Route { .. } => "ROUTE",
        ClientMessage::Telemetry { .. } => "TELEMETRY",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extra_n(n: BoltValue) -> BoltDict {
        BoltDict::from([("n".to_string(), n)])
    }

    #[test]
    fn reading_ahead_stops_at_reset_goodbye_errors_and_the_limits() {
        let message = |bytes: &[u8]| Ok(BytesMut::from(bytes));
        let run = [0xB1, sig::RUN, 0x80];
        let mut read_ahead = VecDeque::new();
        assert!(can_read_ahead(&read_ahead));
        read_ahead.push_back(message(&run));
        assert!(can_read_ahead(&read_ahead));

        for end in [
            message(&[TINY_STRUCT_NIBBLE, sig::RESET]),
            message(&[TINY_STRUCT_NIBBLE, sig::GOODBYE]),
            Err(BoltError::Io(std::io::ErrorKind::UnexpectedEof.into())),
        ] {
            let ended = VecDeque::from([message(&run), end]);
            assert!(!can_read_ahead(&ended));
        }

        let full: VecDeque<_> = (0..MAX_READ_AHEAD).map(|_| message(&run)).collect();
        assert!(!can_read_ahead(&full));
        let large = VecDeque::from([message(&vec![0; MAX_READ_AHEAD_BYTES])]);
        assert!(!can_read_ahead(&large));
    }

    #[test]
    fn requested_count_accepts_all_and_positive() {
        assert_eq!(requested_count(&BoltDict::new(), "PULL").unwrap(), None);
        assert_eq!(
            requested_count(&extra_n(BoltValue::Integer(-1)), "PULL").unwrap(),
            None
        );
        assert_eq!(
            requested_count(&extra_n(BoltValue::Integer(1)), "PULL").unwrap(),
            Some(1)
        );
        assert_eq!(
            requested_count(&extra_n(BoltValue::Integer(i64::MAX)), "PULL").unwrap(),
            Some(usize::try_from(i64::MAX).unwrap_or(usize::MAX))
        );
    }

    #[test]
    fn requested_count_rejects_zero_negative_and_non_integers() {
        for bad in [
            BoltValue::Integer(0),
            BoltValue::Integer(-2),
            BoltValue::Integer(i64::MIN),
            BoltValue::String("10".into()),
            BoltValue::Float(1.0),
            BoltValue::Null,
        ] {
            assert!(
                requested_count(&extra_n(bad.clone()), "DISCARD").is_err(),
                "{bad:?}"
            );
        }
    }
}
