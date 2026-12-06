#!/usr/bin/env python3
"""Benchmark list_owned(with_file=true) in a fresh socket-only PostgreSQL cluster.

Requires initdb/pg_ctl on PATH and Python psycopg 3. Run as a non-root user.
Optional positional argument selects the repository.rs whose query is measured.
"""

import json
import math
from pathlib import Path
import platform
import re
import statistics
import subprocess
import sys
import tempfile
import time

import psycopg

ROOT = Path(__file__).resolve().parents[1]
MIG = ROOT / "crates/blinko-infra/migrations"
SOURCE = ROOT / "crates/blinko-infra/src/notes/repository.rs"
ARGS = "(1,false,false,NULL,NULL,NULL,false,true,NULL,NULL,false,false,NULL,20,0)"


def query(path):
    src = path.read_text()
    columns = re.search(r'const NOTE_COLUMNS: &str = r#"(.*?)"#;', src, re.S)[1]
    sql = re.search(r'r#"\s*(SELECT \{NOTE_COLUMNS\}.*?)"#', src, re.S)[1]
    return sql.format(
        NOTE_COLUMNS=columns, order_column='"updatedAt"', direction="DESC"
    )


def seed(conn):
    conn.execute("CREATE TABLE accounts (id integer PRIMARY KEY)")
    conn.execute("INSERT INTO accounts VALUES (1),(2)")
    for prefix in ("0003", "0005", "0008", "0009", "0019", "0035"):
        ddl = next(MIG.glob(prefix + "_*.sql")).read_text()
        if prefix == "0008":
            # This workload has no text filter. pg_trgm is optional for this fixture.
            ddl = ddl.split('CREATE INDEX IF NOT EXISTS "notes_content_trgm_idx"')[0]
            ddl = ddl.replace("CREATE EXTENSION IF NOT EXISTS pg_trgm;", "")
        conn.execute(ddl)
    conn.execute("""
        INSERT INTO notes (content,"accountId","updatedAt")
        SELECT repeat(md5(i::text),8), CASE WHEN i%5=0 THEN 2 ELSE 1 END,
               timestamp '2025-01-01' + i * interval '1 second'
        FROM generate_series(1,2000) i;
        INSERT INTO attachments ("noteId","accountId","storageState")
        SELECT id,"accountId",CASE WHEN id%15=0 THEN 'pending' ELSE 'ready' END
        FROM notes WHERE id%3=0 ORDER BY id;
        INSERT INTO note_attachments(note_id,attachment_id)
        SELECT "noteId",id FROM attachments WHERE id%2=0;
        INSERT INTO note_attachments(note_id,attachment_id)
        SELECT "noteId"-1,id FROM attachments WHERE id%4=0;
        INSERT INTO "noteInternalShare" ("noteId","accountId")
        SELECT id,1 FROM notes WHERE id%25=0;
        ANALYZE
    """)


def summary(samples):
    return dict(
        n=len(samples),
        p50_ms=round(statistics.median(samples), 3),
        p95_ms=round(sorted(samples)[math.ceil(0.95 * len(samples)) - 1], 3),
        samples_ms=[round(x, 3) for x in samples],
    )


def main():
    sql = query(Path(sys.argv[1]) if len(sys.argv) > 1 else SOURCE)
    direct = {i for i in range(3, 2001, 3) if i % 15}
    linked = {i - 1 for i in range(12, 2001, 12) if i % 15}
    expected = sorted(
        (i for i in direct | linked if i % 5 or i % 25 == 0), reverse=True
    )
    cold, warm = [], []
    with tempfile.TemporaryDirectory(prefix="blinko-list-") as tmp:
        data = Path(tmp) / "db"
        subprocess.run(
            [
                "initdb",
                "-D",
                data,
                "-U",
                "bench",
                "-A",
                "trust",
                "--no-locale",
                "-E",
                "UTF8",
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        ctl = ["pg_ctl", "-D", data, "-w"]
        for run in range(6):
            subprocess.run(
                ctl
                + [
                    "-l",
                    tmp + "/server.log",
                    "-o",
                    f"-k {tmp} -c listen_addresses=''",
                    "start",
                ],
                check=True,
                stdout=subprocess.DEVNULL,
            )
            try:
                with psycopg.connect(
                    host=tmp,
                    user="bench",
                    dbname="postgres",
                    port=5432,
                    autocommit=True,
                ) as conn:
                    if run == 0:
                        seed(conn)
                        continue
                    conn.execute("SET statement_timeout='60s'")
                    conn.execute("PREPARE listing AS " + sql)
                    for n in range(7):
                        start = time.perf_counter_ns()
                        rows = conn.execute(
                            "EXECUTE listing" + ARGS, prepare=False
                        ).fetchall()
                        elapsed = (time.perf_counter_ns() - start) / 1e6
                        if [r[0] for r in rows] != expected[:20]:
                            raise ValueError("Unexpected result IDs")
                        (warm if n else cold).append(elapsed)
                    # Also check the entire visible set, including link-only notes,
                    # duplicate associations, pending attachments and internal shares.
                    all_args = ARGS.replace(",20,0)", ",2000,0)")
                    all_ids = [
                        row[0] for row in conn.execute("EXECUTE listing" + all_args)
                    ]
                    if all_ids != expected:
                        raise ValueError("Full result differs from the fixture oracle")
                    if run == 5:
                        plan = conn.execute(
                            "EXPLAIN (ANALYZE, BUFFERS) EXECUTE listing" + ARGS
                        ).fetchall()
                        version = conn.info.server_version
            finally:
                subprocess.run(
                    ctl + ["stop", "-m", "fast"], check=True, stdout=subprocess.DEVNULL
                )
    print(
        json.dumps(
            dict(
                postgres=version,
                system=platform.platform(),
                python=platform.python_version(),
                psycopg=psycopg.__version__,
                restart_first=summary(cold),
                warm=summary(warm),
                expected_count=len(expected),
                first_page=expected[:20],
                plan=[r[0] for r in plan],
            ),
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
