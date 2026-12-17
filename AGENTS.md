# Agent guide

This is an independent Docker Compose project for capturing Kalshi liquidity incentives. The Rust process has a single writer, one primary account, a persistent ledger and distinct paper, benchmark and live state. Work from this directory. Inspect `git status` before edits and preserve operator changes.

## Read the relevant guide first

| Task | Guide |
| --- | --- |
| Understand startup, modules, cache lifetimes and cycle ordering | [Architecture](docs/architecture.md) |
| Add a ticker, choose the outcome, size limits or sale policy | [Configuration](docs/configuration.md) |
| Explain reward estimates and compare candidate portfolios | [Optimizer](docs/optimizer.md) |
| Change order handling, identity, reconciliation or capital checks | [Execution](docs/execution.md) |
| Operate Compose, diagnose a halt or recover after failure | [Operations](docs/operations.md) |
| Investigate a trade, query stored evidence and reproduce a plan | [Audit and replay](docs/audit.md) |
| Maintain PostgreSQL, migrations, retention and Parquet | [Storage](docs/storage.md) |
| Run tests or repeat the five-second benchmark | [Testing](docs/testing.md) |

See the [README](README.md) for first installation.

## Working rules

- Treat this repository as public. Never paste keys, webhook URLs, local strategy files, account responses, trade histories or database exports into commits, issues or shared logs. Avoid `docker compose config` without `--quiet`. Never print `.env`. Only use synthetic fixtures in tests.
- Default to offline checks and paper mode. Live activation, resuming a live worker, and changing a running live strategy can place real orders. Obtain explicit operator direction for those actions. Verify the active mode before restarting anything. Never use production order placement as a test.
- Use `config.toml` for local strategy changes. Preserve the disabled examples in `config.example.toml`. Never guess an outcome, price ceiling, budget or permission to sell.
- Keep trading, accounting, and risk logic in Rust. Use integer prices and quantities for all enforcement. Keep the optimizer deterministic and free of I/O. Preserve post-only flags, client identity checks, fail-closed fee checks, FIFO coverage, and capital reservations before submission.
- Treat the ledger as financial records. Investigate read-only first. Never clear checkpoints to resolve uncertainty. Add an Alembic revision for deployed schema changes. Preserve replay compatibility or document a version boundary.
- After edits run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings` and `cargo test --locked`. Run the relevant Compose tests and update these guides when behavior changes. Link every new topic from this file.
