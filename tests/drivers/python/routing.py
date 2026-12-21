# /// script
# requires-python = ">=3.12"
# dependencies = ["neo4j==6.1.0"]
# ///
"""`neo4j://` routing with the official neo4j Python driver against the
`driver_server` example listening on all interfaces (0.0.0.0).

The routing table must name the address the driver connected to
(`routing_address`), not the bind address: the driver then runs its reads
and writes against `localhost`, where a table with `0.0.0.0` would send it.

Run from anywhere:

    uv run tests/drivers/python/routing.py
"""

import subprocess
import sys
from pathlib import Path

from neo4j import GraphDatabase

REPO = Path(__file__).resolve().parents[3]


def start_server() -> tuple[subprocess.Popen[str], str]:
    server = subprocess.Popen(
        ["cargo", "run", "--quiet", "--example", "driver_server", "--", "0.0.0.0:0"],
        cwd=REPO,
        stdout=subprocess.PIPE,
        text=True,
    )
    line = server.stdout.readline() if server.stdout else ""
    if not line.startswith("listening on "):
        server.kill()
        sys.exit(f"driver_server did not start: {line!r}")
    return server, line.removeprefix("listening on ").strip()


def main() -> None:
    server, address = start_server()
    port = address.rsplit(":", 1)[1]
    try:
        with GraphDatabase.driver(f"neo4j://localhost:{port}", auth=("user", "password")) as driver:
            for routing in ("r", "w"):
                records, _, _ = driver.execute_query("ROWS 3", routing_=routing)
                assert [record["i"] for record in records] == [0, 1, 2], records
            # The driver's own routing table (private API, stable in the pinned driver).
            table = driver._pool.routing_tables["neo4j"]
            for role in (table.routers, table.readers, table.writers):
                assert [(a.host, a.port) for a in role] == [("localhost", int(port))], role
            print(f"ok neo4j:// routes reads and writes to localhost:{port}, not {address}")
    finally:
        server.kill()
        server.wait()


if __name__ == "__main__":
    main()
