# PostgreSQL and archive lifecycle

## Retention

| Data | Retention |
| --- | --- |
| `evaluation_cycles` and journal kinds `decision`, `reward`, `http` | 30 days hot, then Zstandard-compressed Parquet on the archive volume |
| `feed` journal batches | Seven days hot, then deleted |
| Order intents and events, fills, lot disposals, credits, daily records, risks, configs, controls, sessions and manifest | Kept in PostgreSQL indefinitely |
| Current checkpoint | One replaceable row per mode, atomically updated with the corresponding journal events |

`archive.py --loop` runs hourly. Its advisory lock is 103880145. Feed expiry runs independently of the NAS guard. Tiering requires a pre-existing bind directory, a `.liquidity-archive` marker and at least 5 GiB free at the start of the pass. The default host directory is `/nas/kalshi-liquidity-bot`. Check the real mount before creating the marker. Restrict access to the NAS, including its backups. Avoid creating a fallback local directory under a missing mount.

Each transaction selects up to 250 eligible rows with row locks, writes a temporary file, syncs, renames, syncs the directory and checks SHA-256 and decoded equality. Only then does it record a manifest entry and delete the matching source rows in the same transaction. A failed verification preserves the hot rows. An interrupted commit can leave orphan files. Treat only manifest-listed files as authoritative. The `date=` path is the first row's date. A file may straddle midnight.

## Inspect storage

```sh
df -h /nas
docker compose logs --tail 50 archiver
docker compose exec -T postgresql psql -U liquidity -c "SELECT pg_size_pretty(pg_database_size(current_database()))"
docker compose exec -T postgresql psql -U liquidity -c "SELECT relation_name,count(*),sum(rows),max(archived_at) FROM archive_manifest GROUP BY 1"
```

Monitor growth over a representative week, including the raw feed. The short [benchmark](testing.md) gives an initial sizing estimate. PostgreSQL can retain allocated pages after deletes. Factor in WAL, indexes, permanent records, backups and catch-up space. A broken archive leaves older evaluations in PostgreSQL, increasing disk demand. Restore the mount, verify the marker, recreate the archiver if needed and check the manifest before considering any cleanup.

## Replay an archived cycle

Run locally with the archive mounted. The following example runs inside the existing archiver container. It retrieves files through the manifest and checks integrity before reading, newest batches first. For a large history narrow the manifest query by time. JSONB columns are stored as text.

```sh
id='replace-with-archived-cycle-id'
docker compose exec -T archiver python - "$id" <<'PY' | docker compose exec -T bot bot replay-stdin
import json, sys
import psycopg
import pyarrow.parquet as pq
from archive import ROOT, digest

with psycopg.connect() as conn:
    for path, sha in conn.execute("SELECT path,sha256 FROM archive_manifest WHERE relation_name='evaluation_cycles' ORDER BY archived_at DESC"):
        file = ROOT / path
        if digest(file) != sha:
            raise RuntimeError("checksum mismatch")
        table = pq.ParquetFile(file).read(columns=["id","inputs","plan"])
        for row in table.to_pylist():
            if row["id"] == sys.argv[1]:
                print(json.dumps({key: json.loads(row[key]) for key in ("inputs","plan")}))
                sys.exit(0)
raise SystemExit("cycle absent from archive")
PY
```

## Migrations and recovery

`migrations/env.py` connects with the Compose `PG*` environment. Add numbered revisions under `migrations/versions` with explicit parents and tested upgrade and downgrade functions. The service runs `alembic upgrade head`. Use an isolated database for rollback tests. Downgrading the initial migration drops the ledger.

Keep a separate, access-controlled PostgreSQL backup and an independent backup of the NAS files. A Parquet archive alone cannot restore order identity, controls, active inventory or hot history. Example backup to an existing private directory outside the repository:

```sh
umask 077
docker compose exec -T postgresql pg_dump -U liquidity -Fc liquidity > "$HOME/liquidity-$(date +%s).dump"
```

Test a restore into an isolated database without trading keys. Verify manifest checksums, config revisions, outstanding client IDs and lot totals. After a real recovery keep the worker stopped until account differences have been reconciled. An old snapshot can lack more recent orders.
