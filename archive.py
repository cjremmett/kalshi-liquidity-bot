"""Storage maintenance only. No Kalshi credentials or trading dependencies."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import time
import urllib.request
import uuid

import psycopg
import pyarrow as pa
import pyarrow.parquet as pq

ROOT = Path(os.environ.get("ARCHIVE_ROOT", "/archive"))
# These column lists deliberately keep the JSON representation PostgreSQL emits.
TABLES = {
    "evaluation_cycles": ("id, ts, session_id, config_id, inputs::text, plan::text, context::text, elapsed_ms", "true"),
    "journal": ("id, ts, mode, cycle, ticker, kind, data::text", "kind IN ('decision','reward','http')"),
}


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def archive_batch(conn, table):
    columns, condition = TABLES[table]
    with conn.transaction():
        cursor = conn.execute(
            f"SELECT {columns} FROM {table} WHERE {condition} AND ts < now()-interval '30 days' "
            "ORDER BY ts, id LIMIT 250 FOR UPDATE SKIP LOCKED"
        )
        rows = cursor.fetchall()
        if not rows:
            return False
        names = [col.name for col in cursor.description]
        data = pa.table({name: [r[i] for r in rows] for i, name in enumerate(names)})
        day = rows[0][1].date()
        directory = ROOT / table / f"date={day}"
        directory.mkdir(parents=True, exist_ok=True)
        path = directory / f"{uuid.uuid4()}.parquet"
        temp = path.with_suffix(".part")
        pq.write_table(data, temp, compression="zstd")
        with temp.open("rb") as f:
            os.fsync(f.fileno())
        sha = digest(temp)
        temp.replace(path)
        fd = os.open(directory, os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
        if digest(path) != sha or not pq.ParquetFile(path).read().equals(data):
            raise RuntimeError("archive verification failed")
        conn.execute(
            "INSERT INTO archive_manifest(path,relation_name,rows,sha256) VALUES (%s,%s,%s,%s)",
            (str(path.relative_to(ROOT)), table, len(rows), sha),
        )
        dropped = conn.execute(f"DELETE FROM {table} WHERE id=ANY(%s)", ([r[0] for r in rows],))
        if dropped.rowcount != len(rows):
            raise RuntimeError("archive row count changed")
        print("archived", path, len(rows))
    return True


def run():
    with psycopg.connect(autocommit=True) as conn:
        if not conn.execute("SELECT pg_try_advisory_lock(103880145)").fetchone()[0]:
            raise RuntimeError("archiver already running")
        conn.execute("DELETE FROM journal WHERE kind='feed' AND ts < now()-interval '7 days'")
        if not (ROOT / ".liquidity-archive").is_file():
            raise RuntimeError("archive destination marker missing")
        if shutil.disk_usage(ROOT).free < 5 * 1024**3:
            raise RuntimeError("low archive disk space")
        for table in TABLES:
            while archive_batch(conn, table):
                pass


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--loop", action="store_true")
    args = parser.parse_args()
    while True:
        try:
            run()
        except Exception as exc:
            print("archive failed", type(exc).__name__, flush=True)
            url = os.environ.get("BOT_DISCORD_WEBHOOK_URL", "")
            if url.startswith("https://discord.com/api/webhooks/"):
                try:
                    req = urllib.request.Request(url, json.dumps({"content": "Liquidity bot archive failed"}).encode(),
                                                 {"Content-Type": "application/json"})
                    urllib.request.urlopen(req, timeout=5).close()
                except Exception:
                    print("archive alert delivery failed")
            if not args.loop:
                raise
        if not args.loop:
            break
        time.sleep(3600)
