# Architecture

## Components

`compose.yaml` builds one Rust executable and a separate Python maintenance image. PostgreSQL stores checkpoints and evidence in a named volume. Compose waits for database health and a successful `alembic upgrade head` before starting the worker and hourly archiver. There are no published ports. Only the worker receives Kalshi credentials.

| Source | Responsibility |
| --- | --- |
| `src/main.rs` | CLI, cadence, wakeups, signals, safety withdrawal and benchmark metrics |
| `src/model.rs` | Config parser, decimal conversion, book levels, lots, order-side conversion and replay inputs |
| `src/api.rs` | RSA-PSS signing, paginated REST, pacing, post-only order wire format and optional Discord |
| `src/feed.rs` | Authenticated WebSocket, snapshot and delta sequencing, raw batches, trade buffer and resync |
| `src/exchange.rs` | Market and program normalization, fee checks, account reads, fill reconciliation and paper matching |
| `src/optimizer.rs` | Pure function from `Cycle` to `Plan` |
| `src/engine.rs` | Coordinates state, plan, order changes, withdrawals and daily accounting |
| `src/store.rs` | Advisory lock, controls, config hashes, JSON checkpoints and journal transactions |
| `migrations/versions/001_core.py` | Tables, indexes and investigation views |
| `archive.py` | Storage lifecycle and checksummed Parquet batches |

A PostgreSQL session advisory lock (103880144) permits one writer across paper, live, benchmark and offline reconciliation. It protects processes sharing that database. Do not run a second stack against the same trading account. The archiver has its own lock. Redis adds no coordination benefit for this deployment. The process caches books and metadata in memory and spaces REST starts by 100 ms for ordinary reads, 150 ms for writes and 1050 ms for balance checks. A 429 delays its bucket. A failed write is never blindly retried.

## One iteration

1. Allocate a cycle ID, check the persistent halt control, and parse the strategy. A changed strategy withdraws existing quotes. Mode changes require a restart. Continue observing disabled tickers that still have inventory or orders.
2. Subscribe to book deltas, trades, fills, user orders and market lifecycle events. Require channel acknowledgements and a snapshot for each watched ticker. A sequence gap, negative depth, subscription error, full buffer or lost heartbeat invalidates the cache. Reconnect with a new generation. Generation checks protect submissions across reconnects.
3. Refresh active and upcoming incentive pages, series, event overrides and pending fee changes about once a minute. Read market status, exchange availability, resting orders, primary positions and balance each cycle. Live mode also requests queue positions when orders exist. These are sequential observations, so the snapshot can contain timing differences.
4. Reconcile exchange fills or simulate paper fills. Capture buffered messages, account for final settlement and check available capital. Remove known live liquidity from public depth before evaluating replacements. Store the observed context alongside the normalized inputs.
5. Estimate program accrual over at most one interval, generate the plan and persist it **before** acting. The journal distinguishes intended changes, actual attempts and confirmed results. See [execution](execution.md).
6. Wait for the remainder of the configured interval. Account changes, relevant lifecycle messages, resync, cancellations and reductions can prompt earlier checks. The worker checks control state during waits. Timing is best effort. A slow request or a large cancel batch can delay the next evaluation.

The feed pings every four seconds and checks for twelve seconds of inactivity. Unflushed messages are in memory. A crash, overflow or resync can leave gaps in raw history. A successful replay verifies the saved decision inputs. It cannot reconstruct missing exchange observations.
