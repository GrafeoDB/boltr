# /// script
# requires-python = ">=3.12"
# dependencies = ["neo4j==6.1.0"]
# ///
"""The FAILURE codes of the `driver_server` example as the official neo4j
Python driver reads them over Bolt 5.7: the Neo4j code, its GQLSTATUS and
classification, and whether a managed transaction retries.

Run from anywhere:

    uv run tests/drivers/python/failure_codes.py
"""

import subprocess
import sys
from pathlib import Path

from neo4j import GraphDatabase
from neo4j.exceptions import Neo4jError

REPO = Path(__file__).resolve().parents[3]

# Neo4j code, GQLSTATUS, GQL classification, retryable.
CASES = [
    ("Neo.ClientError.Statement.SyntaxError", "42001", "CLIENT_ERROR", False),
    ("Neo.TransientError.Transaction.Outdated", "25N11", "TRANSIENT_ERROR", True),
    ("Neo.ClientError.Transaction.TransactionTimedOut", "25N14", "CLIENT_ERROR", False),
    ("Neo.TransientError.General.DatabaseUnavailable", "08N09", "TRANSIENT_ERROR", True),
    ("Neo.ClientError.Security.Forbidden", "42NFF", "CLIENT_ERROR", False),
]


def start_server() -> tuple[subprocess.Popen[str], str]:
    server = subprocess.Popen(
        ["cargo", "run", "--quiet", "--example", "driver_server", "--", "127.0.0.1:0"],
        cwd=REPO,
        stdout=subprocess.PIPE,
        text=True,
    )
    line = server.stdout.readline() if server.stdout else ""
    if not line.startswith("listening on "):
        server.kill()
        sys.exit(f"driver_server did not start: {line!r}")
    return server, line.removeprefix("listening on ").strip()


def failure(driver, code: str) -> Neo4jError:
    with driver.session() as session:
        try:
            session.run(f"FAIL {code}").consume()
        except Neo4jError as error:
            return error
    sys.exit(f"FAIL {code} did not fail")


def attempts(driver, code: str) -> int:
    """How often a managed transaction runs a statement that fails with `code`."""
    count = 0

    def work(tx) -> None:
        nonlocal count
        count += 1
        tx.run(f"FAIL {code}").consume()

    with driver.session() as session:
        try:
            session.execute_write(work)
        except Neo4jError:
            pass
    return count


def main() -> None:
    server, address = start_server()
    try:
        with GraphDatabase.driver(
            f"bolt://{address}", auth=("user", "password"), max_transaction_retry_time=0.5
        ) as driver:
            version = driver.get_server_info().protocol_version
            assert version == (5, 7), version
            for code, gql_status, classification, retryable in CASES:
                error = failure(driver, code)
                assert error.code == code, (code, error.code)
                assert error.gql_status == gql_status, (code, error.gql_status)
                assert error.gql_classification == classification, (code, error.gql_classification)
                assert error.is_retryable() == retryable, code
                print(f"ok {code}: {gql_status}")
            assert attempts(driver, "Neo.TransientError.Transaction.Outdated") > 1
            assert attempts(driver, "Neo.ClientError.Transaction.TransactionTimedOut") == 1
            print("ok managed transactions retry Outdated, not TransactionTimedOut")
    finally:
        server.kill()
        server.wait()


if __name__ == "__main__":
    main()
