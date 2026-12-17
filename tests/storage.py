"""Run in the migrate image. Only touches an ephemeral database."""
import os
import subprocess
import sys
import tempfile
import uuid
from pathlib import Path

import psycopg
import pyarrow.parquet as pq

sys.path.insert(0, "/app")
import archive

with psycopg.connect(autocommit=True) as admin:
    name = "test_" + uuid.uuid4().hex
    admin.execute(f"CREATE DATABASE {name}")
    os.environ["PGDATABASE"] = name
    try:
        for action in [["upgrade", "head"], ["downgrade", "base"], ["upgrade", "head"]]:
            subprocess.run(["alembic", *action], check=True)
        with tempfile.TemporaryDirectory() as directory, psycopg.connect(autocommit=True) as conn:
            archive.ROOT = Path(directory)
            conn.execute("""
            INSERT INTO bot_sessions(id,mode,version) VALUES ('s','paper','test');
            INSERT INTO config_revisions(id,body) VALUES ('r','{}');
            INSERT INTO evaluation_cycles(id,ts,session_id,config_id,inputs,plan,context)
              VALUES ('c',now()-interval '32 days','s','r','{}','{}','{}');
            INSERT INTO journal(ts,mode,kind,data) VALUES
               (now()-interval '32 days','paper','decision','{}'),
               (now()-interval '32 days','paper','fill','{}'),
               (now()-interval '8 days','paper','feed','{}');
            """)
            try:
                archive.run()
            except RuntimeError as error:
                assert "marker" in str(error)
            else:
                raise AssertionError("missing mount guard")
            assert conn.execute("SELECT count(*) FROM evaluation_cycles").fetchone()[0] == 1
            (archive.ROOT / ".liquidity-archive").touch()
            archive.run()
            archive.run()
            assert conn.execute("SELECT count(*) FROM evaluation_cycles").fetchone()[0] == 0
            assert conn.execute("SELECT kind FROM journal").fetchall() == [("fill",)]
            files = conn.execute("SELECT path,sha256 FROM archive_manifest").fetchall()
            assert len(files) == 2
            for path, sha in files:
                assert archive.digest(archive.ROOT/path) == sha
                assert pq.ParquetFile(archive.ROOT/path).read().num_rows == 1
    finally:
        admin.execute(f"DROP DATABASE {name}")
