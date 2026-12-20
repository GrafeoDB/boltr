//! Error types for the Bolt protocol.

use std::collections::HashMap;

use crate::status;
use crate::types::BoltValue;

/// Errors that can occur during Bolt protocol operations.
#[derive(Debug, thiserror::Error)]
pub enum BoltError {
    #[error("protocol error: {0}")]
    Protocol(String),

    #[error("authentication error: {0}")]
    Authentication(String),

    #[error("session error: {0}")]
    Session(String),

    #[error("transaction error: {0}")]
    Transaction(String),

    #[error("query error {code}: {message}")]
    Query { code: String, message: String },

    #[error("resource exhausted: {0}")]
    ResourceExhausted(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Permission denied: authenticated but lacks required role/permission.
    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("backend error: {0}")]
    Backend(String),

    #[cfg(feature = "ws")]
    #[error("WebSocket error: {0}")]
    WebSocket(String),
}

impl BoltError {
    /// Wraps any displayable error as a backend error.
    ///
    /// ```
    /// use boltr::error::BoltError;
    ///
    /// let err = BoltError::backend("table not found");
    /// assert_eq!(err.to_string(), "backend error: table not found");
    /// ```
    pub fn backend(e: impl std::fmt::Display) -> Self {
        Self::Backend(e.to_string())
    }

    /// Converts this error into a Bolt FAILURE metadata dictionary, in the
    /// form of Bolt 5.6 and earlier.
    ///
    /// Returns a map with `"code"` and `"message"` keys matching the
    /// Neo4j status code format. For a connection that negotiated Bolt 5.7
    /// or later, use [`to_failure_metadata_for`](Self::to_failure_metadata_for).
    ///
    /// ```
    /// use boltr::error::BoltError;
    /// use boltr::types::BoltValue;
    ///
    /// let err = BoltError::Authentication("bad password".to_string());
    /// let meta = err.to_failure_metadata();
    ///
    /// assert_eq!(
    ///     meta.get("code"),
    ///     Some(&BoltValue::String("Neo.ClientError.Security.Unauthorized".to_string()))
    /// );
    /// assert_eq!(
    ///     meta.get("message"),
    ///     Some(&BoltValue::String("bad password".to_string()))
    /// );
    /// ```
    pub fn to_failure_metadata(&self) -> HashMap<String, BoltValue> {
        let (code, message) = self.code_and_message();
        failure_metadata(code, message, (5, 6))
    }

    /// Converts this error into the Bolt FAILURE metadata of the negotiated
    /// Bolt version.
    ///
    /// Up to Bolt 5.6 that is `code` and `message`. From Bolt 5.7 it is
    /// `neo4j_code`, `message`, the `gql_status` and `description` that
    /// [`status::gql_status`] gives for the code,
    /// and a `diagnostic_record` with its `_classification`.
    ///
    /// ```
    /// use boltr::error::BoltError;
    /// use boltr::status::TRANSACTION_OUTDATED;
    /// use boltr::types::BoltValue;
    ///
    /// let err = BoltError::Query {
    ///     code: TRANSACTION_OUTDATED.to_string(),
    ///     message: "write conflict".to_string(),
    /// };
    /// let meta = err.to_failure_metadata_for((5, 7));
    /// assert_eq!(meta.get("gql_status"), Some(&BoltValue::String("25N11".to_string())));
    /// assert_eq!(
    ///     meta.get("neo4j_code"),
    ///     Some(&BoltValue::String(TRANSACTION_OUTDATED.to_string()))
    /// );
    /// assert!(!meta.contains_key("code"));
    /// ```
    pub fn to_failure_metadata_for(&self, version: (u8, u8)) -> HashMap<String, BoltValue> {
        let (code, message) = self.code_and_message();
        failure_metadata(code, message, version)
    }

    /// The Neo4j status code and the message this error is sent with.
    fn code_and_message(&self) -> (&str, String) {
        match self {
            Self::Protocol(m) | Self::Session(m) => (status::REQUEST_INVALID, m.clone()),
            Self::Authentication(m) => (status::UNAUTHORIZED, m.clone()),
            Self::Transaction(m) => (status::TRANSACTION_START_FAILED, m.clone()),
            Self::Query { code, message } => (code.as_str(), message.clone()),
            Self::ResourceExhausted(m) => (status::MEMORY_POOL_OUT_OF_MEMORY, m.clone()),
            Self::Io(e) => (status::DATABASE_UNAVAILABLE, e.to_string()),
            Self::Forbidden(m) => (status::FORBIDDEN, m.clone()),
            Self::Backend(m) => (status::UNKNOWN_ERROR, m.clone()),
            #[cfg(feature = "ws")]
            Self::WebSocket(m) => (status::DATABASE_UNAVAILABLE, m.clone()),
        }
    }
}

/// FAILURE metadata for a Neo4j status code and message, in the form of the
/// negotiated Bolt version: Bolt 5.7 renamed `code` to `neo4j_code` and
/// added the GQL fields.
pub(crate) fn failure_metadata(
    code: &str,
    message: String,
    version: (u8, u8),
) -> HashMap<String, BoltValue> {
    if version < (5, 7) {
        return HashMap::from([
            ("code".to_string(), BoltValue::String(code.to_string())),
            ("message".to_string(), BoltValue::String(message)),
        ]);
    }
    let (gql_status, description) = status::gql_status(code);
    let mut metadata = HashMap::from([
        (
            "neo4j_code".to_string(),
            BoltValue::String(code.to_string()),
        ),
        ("message".to_string(), BoltValue::String(message)),
        (
            "gql_status".to_string(),
            BoltValue::String(gql_status.to_string()),
        ),
        (
            "description".to_string(),
            BoltValue::String(description.to_string()),
        ),
    ]);
    if let Some(classification) = status::gql_classification(code) {
        metadata.insert(
            "diagnostic_record".to_string(),
            BoltValue::Dict(HashMap::from([(
                "_classification".to_string(),
                BoltValue::String(classification.to_string()),
            )])),
        );
    }
    metadata
}

#[cfg(feature = "ws")]
impl From<tokio_tungstenite::tungstenite::Error> for BoltError {
    fn from(e: tokio_tungstenite::tungstenite::Error) -> Self {
        Self::WebSocket(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string<'a>(metadata: &'a HashMap<String, BoltValue>, key: &str) -> Option<&'a str> {
        metadata.get(key).and_then(BoltValue::as_str)
    }

    #[test]
    fn bolt_5_6_and_earlier_get_code_and_message() {
        let err = BoltError::Query {
            code: status::TRANSACTION_TIMED_OUT.to_string(),
            message: "timed out".to_string(),
        };
        for version in [(5, 1), (5, 4), (5, 6)] {
            let meta = err.to_failure_metadata_for(version);
            assert_eq!(meta.len(), 2, "{version:?}");
            assert_eq!(string(&meta, "code"), Some(status::TRANSACTION_TIMED_OUT));
            assert_eq!(string(&meta, "message"), Some("timed out"));
        }
        assert_eq!(
            err.to_failure_metadata(),
            err.to_failure_metadata_for((5, 4))
        );
    }

    #[test]
    fn bolt_5_7_gets_gql_fields() {
        let err = BoltError::Query {
            code: status::TRANSACTION_TIMED_OUT.to_string(),
            message: "timed out".to_string(),
        };
        let meta = err.to_failure_metadata_for((5, 7));
        assert!(!meta.contains_key("code"));
        assert_eq!(
            string(&meta, "neo4j_code"),
            Some(status::TRANSACTION_TIMED_OUT)
        );
        assert_eq!(string(&meta, "message"), Some("timed out"));
        assert_eq!(string(&meta, "gql_status"), Some("25N14"));
        assert_eq!(
            string(&meta, "description"),
            Some("error: invalid transaction state - transaction termination client error")
        );
        let Some(BoltValue::Dict(record)) = meta.get("diagnostic_record") else {
            panic!("no diagnostic_record in {meta:?}");
        };
        assert_eq!(string(record, "_classification"), Some("CLIENT_ERROR"));
    }

    #[test]
    fn every_error_has_a_gql_status_on_bolt_5_7() {
        for (err, gql_status) in [
            (BoltError::Protocol("p".into()), "08N06"),
            (BoltError::Session("s".into()), "08N06"),
            (BoltError::Authentication("a".into()), "42NFF"),
            (BoltError::Forbidden("f".into()), "42NFF"),
            (BoltError::Transaction("t".into()), "25N06"),
            (BoltError::ResourceExhausted("r".into()), "51N72"),
            (BoltError::Io(std::io::Error::other("io")), "08N09"),
            (BoltError::Backend("b".into()), "50N42"),
        ] {
            let meta = err.to_failure_metadata_for((5, 7));
            assert_eq!(string(&meta, "gql_status"), Some(gql_status), "{err}");
            assert!(meta.contains_key("neo4j_code"), "{err}");
            assert!(meta.contains_key("description"), "{err}");
        }
    }

    #[test]
    fn a_code_without_classification_has_no_diagnostic_record() {
        let err = BoltError::Query {
            code: "Custom.Code".to_string(),
            message: "m".to_string(),
        };
        let meta = err.to_failure_metadata_for((5, 7));
        assert_eq!(string(&meta, "gql_status"), Some("50N42"));
        assert!(!meta.contains_key("diagnostic_record"));
    }
}
