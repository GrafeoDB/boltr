//! Neo4j status codes that BoltR sends in FAILURE, and the GQLSTATUS each
//! one carries on Bolt 5.7+.
//!
//! The GQLSTATUS is the one Neo4j sends with the same Neo4j code (its
//! `ErrorGqlStatusObject` for that error); see Neo4j's lists of
//! [status codes](https://neo4j.com/docs/status-codes/current/errors/all-errors/)
//! and [GQLSTATUS codes](https://neo4j.com/docs/status-codes/current/errors/gql-errors/).

/// The statement has invalid or unsupported syntax.
pub const SYNTAX_ERROR: &str = "Neo.ClientError.Statement.SyntaxError";

/// The client provided an invalid request (such as a message in the wrong
/// state).
pub const REQUEST_INVALID: &str = "Neo.ClientError.Request.Invalid";

/// The client provided a request with missing fields or values that are not
/// allowed.
pub const REQUEST_INVALID_FORMAT: &str = "Neo.ClientError.Request.InvalidFormat";

/// Authentication failed.
pub const UNAUTHORIZED: &str = "Neo.ClientError.Security.Unauthorized";

/// An authenticated user attempted an action without permission.
pub const FORBIDDEN: &str = "Neo.ClientError.Security.Forbidden";

/// The statement or its transaction did not finish within the configured
/// timeout. A client error: drivers do not retry it, since running it again
/// would most likely time out again.
pub const TRANSACTION_TIMED_OUT: &str = "Neo.ClientError.Transaction.TransactionTimedOut";

/// BoltR's code for a transaction that could not start or end
/// ([`BoltError::Transaction`](crate::BoltError::Transaction)). Neo4j's own
/// code for a failed start is `Neo.DatabaseError.Transaction.TransactionStartFailed`.
pub const TRANSACTION_START_FAILED: &str = "Neo.ClientError.Transaction.TransactionStartFailed";

/// The transaction conflicted with a concurrent one and may succeed if
/// retried; drivers retry it in managed transactions.
pub const TRANSACTION_OUTDATED: &str = "Neo.TransientError.Transaction.Outdated";

/// The database is not available; retrying later may succeed.
pub const DATABASE_UNAVAILABLE: &str = "Neo.TransientError.General.DatabaseUnavailable";

/// The memory pool limit was exceeded.
pub const MEMORY_POOL_OUT_OF_MEMORY: &str = "Neo.TransientError.General.MemoryPoolOutOfMemoryError";

/// An unknown error occurred.
pub const UNKNOWN_ERROR: &str = "Neo.DatabaseError.General.UnknownError";

/// The GQLSTATUS and its description for a Neo4j status code, as Neo4j sends
/// them in a Bolt 5.7+ FAILURE.
///
/// A code without a known GQLSTATUS gets `50N42` (unexpected error), which
/// is also what drivers show when a server sends none.
///
/// ```
/// use boltr::status::{TRANSACTION_OUTDATED, gql_status};
///
/// assert_eq!(gql_status(TRANSACTION_OUTDATED).0, "25N11");
/// assert_eq!(gql_status("Neo.ClientError.Some.Other").0, "50N42");
/// ```
#[must_use]
pub fn gql_status(neo4j_code: &str) -> (&'static str, &'static str) {
    match neo4j_code {
        SYNTAX_ERROR => (
            "42001",
            "error: syntax error or access rule violation - invalid syntax",
        ),
        REQUEST_INVALID | REQUEST_INVALID_FORMAT => {
            ("08N06", "error: connection exception - protocol error")
        }
        UNAUTHORIZED | FORBIDDEN => (
            "42NFF",
            "error: syntax error or access rule violation - permission/access denied",
        ),
        TRANSACTION_TIMED_OUT => (
            "25N14",
            "error: invalid transaction state - transaction termination client error",
        ),
        TRANSACTION_START_FAILED | "Neo.DatabaseError.Transaction.TransactionStartFailed" => (
            "25N06",
            "error: invalid transaction state - transaction start failed",
        ),
        TRANSACTION_OUTDATED => (
            "25N11",
            "error: invalid transaction state - conflicting transaction state",
        ),
        DATABASE_UNAVAILABLE => (
            "08N09",
            "error: connection exception - database unavailable",
        ),
        MEMORY_POOL_OUT_OF_MEMORY => (
            "51N72",
            "error: system configuration or operation exception - memory pool out of memory",
        ),
        _ => (
            "50N42",
            "error: general processing exception - unexpected error",
        ),
    }
}

/// The GQL classification of a Neo4j status code (`CLIENT_ERROR`,
/// `TRANSIENT_ERROR` or `DATABASE_ERROR`), from its second part.
pub(crate) fn gql_classification(neo4j_code: &str) -> Option<&'static str> {
    match neo4j_code.split('.').nth(1)? {
        "ClientError" => Some("CLIENT_ERROR"),
        "TransientError" => Some("TRANSIENT_ERROR"),
        "DatabaseError" => Some("DATABASE_ERROR"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neo4j_codes_carry_neo4j_gql_statuses() {
        for (code, expected) in [
            (SYNTAX_ERROR, "42001"),
            (REQUEST_INVALID, "08N06"),
            (REQUEST_INVALID_FORMAT, "08N06"),
            (UNAUTHORIZED, "42NFF"),
            (FORBIDDEN, "42NFF"),
            (TRANSACTION_TIMED_OUT, "25N14"),
            (TRANSACTION_START_FAILED, "25N06"),
            (
                "Neo.DatabaseError.Transaction.TransactionStartFailed",
                "25N06",
            ),
            (TRANSACTION_OUTDATED, "25N11"),
            (DATABASE_UNAVAILABLE, "08N09"),
            (MEMORY_POOL_OUT_OF_MEMORY, "51N72"),
            (UNKNOWN_ERROR, "50N42"),
            ("Neo.ClientError.Some.Other", "50N42"),
            ("", "50N42"),
        ] {
            let (gql_status, description) = gql_status(code);
            assert_eq!(gql_status, expected, "{code}");
            assert!(description.starts_with("error: "), "{code}");
        }
    }

    #[test]
    fn classification_comes_from_the_second_part() {
        assert_eq!(gql_classification(SYNTAX_ERROR), Some("CLIENT_ERROR"));
        assert_eq!(
            gql_classification(TRANSACTION_OUTDATED),
            Some("TRANSIENT_ERROR")
        );
        assert_eq!(gql_classification(UNKNOWN_ERROR), Some("DATABASE_ERROR"));
        assert_eq!(gql_classification("Neo.Other.X.Y"), None);
        assert_eq!(gql_classification("garbage"), None);
    }
}
