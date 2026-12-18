# Test and benchmark guide

## Offline checks

From the project root with the Rust toolchain matching `Dockerfile`, run the following. Rust tests use synthetic data and loopback sockets. No database or Kalshi access is needed.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

`src/tests.rs` covers fixed-point parsing, invalid TOML, YES/NO routing, asymmetric tick schedules, sub-cent rounding avoidance, FIFO partials, sale policies, two-sided depth and discount, overlapping pools, program minimums, jointly priced bids and exits, global allocation against a small exhaustive search, manual activity, fees, pending funds, feed gaps, paper queue matching and replay. The local HTTP simulator checks signed post-only requests, rejection handling, recovery by client ID after a simulated crash, partial-fill deduplication, reduction and cancellation. The paper transport rejects writes before sending.

Reward tests cover the last qualifying price on both sides, the one-unit depth boundary, tied quotes, deep competing levels, historical replay and separation of old estimates. Opening queue tests cover both outcomes, exits, partial fills, the five-minute boundary, same-price depth, paper queue simulation, and absent, inconsistent or duplicate live queue rows. The cancellation tests cover stale account reads, a simultaneous manual order, partial reductions, exact identity checks and the ten-second cutoff. The amendment tests cover program deadlines, both outcomes and directions, total count after partial fills, nullable response counts, identity mismatches and rejected writes.

When changing risk code, add cases in both outcomes and include an unsafe boundary one unit away from a valid price or quantity. When changing the optimizer, test deterministic replay and compare a small portfolio to exhaustive enumeration. When changing an exchange payload, compare the current [Kalshi OpenAPI schema](https://docs.kalshi.com/openapi.yaml) with the adapter and its fixtures.

## Docker and storage integration

Configure a private paper environment using the [README](../README.md). The storage test creates a uniquely named database, exercises Alembic upgrade, downgrade and upgrade, and uses a temporary archive directory. It checks mount failure, raw expiry, Parquet readback, checksum and manifest, repeat execution and retention of financial records.

```sh
docker compose config --quiet
docker compose build
docker compose up -d postgresql
docker compose run --rm -T migrate
docker compose run --rm --no-deps -T -v "$PWD/tests:/tests:ro" migrate python /tests/storage.py
```

For a control smoke test use a paper worker with all markets disabled. Check `status`, `pause`, `status`, `resume` and `status` in that order. Expect the halt reason to appear and clear. Running another writer against the same database should fail the advisory lock. For each successful benchmark exercise both replay methods in [audit](audit.md).

## Read-only production benchmark

Prepare a private `local/bench.toml` with paper mode, up to ten enabled markets and a five-second interval. Never commit it. Use actual tickers with active programs, sufficient depth, no manual activity and verified zero maker fees. The benchmark uses production reads and a fresh simulated portfolio in the `benchmark` namespace. It shares PostgreSQL and the writer lock. Stop only an idle paper worker before running it. The authorizing production API key should be read-only.

```sh
docker compose stop bot
docker compose run --rm --no-deps -T -v "$PWD/local/bench.toml:/app/bench.toml:ro" bot --config /app/bench.toml validate --online
docker compose run --rm --no-deps -T --name klb-benchmark -v "$PWD/local/bench.toml:/app/bench.toml:ro" bot --config /app/bench.toml benchmark --cycles 26
docker compose up -d bot
```

Sample `docker stats` for the benchmark and PostgreSQL containers in a second terminal. Measure database size before and after. Inspect the final JSON and the session's request journal. A miss means the evaluation exhausted its interval. Check `writes = 0`, completeness, throttle count, errors and whether p95 leaves time for safety actions.

### Initial release measurements

Two short Docker runs with ten active markets and 26 cycles each, including metadata refreshes, produced the following results.

| Metric | First run | Repeat |
| --- | ---: | ---: |
| Median evaluation | 428 ms | 425 ms |
| p95 evaluation | 2,091 ms | 2,079 ms |
| REST reads over about 125.5 s | 166 | 166 |
| Exchange writes, HTTP 429s, errors and missed intervals | 0 | 0 |
| Peak sampled worker CPU | 12.07% | 11.81% |
| Peak sampled worker memory | 36.02 MiB | 35.35 MiB |
| Peak sampled PostgreSQL CPU | 6.84% | 6.87% |
| Peak sampled PostgreSQL memory | 42.08 MiB | 56.59 MiB |
| Stored cycle JSON bytes | 1,474,994 | 1,376,718 |

The repeat added about 2.0 MB to total database size. A linear extrapolation is roughly 38 GiB over 30 days. That figure is sensitive to message traffic, page allocation, retention, inventory and candidate counts. It excludes WAL and separate NAS growth. These short observations support starting at five seconds. Repeat with representative busy markets and inspect sustained growth. Live queue reads, fills, write latency, actual payouts and prolonged outages were outside this benchmark.
