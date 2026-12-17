# Kalshi liquidity bot

A Rust trading worker for Kalshi liquidity incentives. It allocates a shared dollar budget across up to ten binary markets, buys only the specified outcome and can offer inventory for sale at or above FIFO cost. Every order is post-only. Every completed evaluation includes the inputs, candidate allocations and final plan for replay.

**Paper mode is the default.** It reads production data and simulates fills locally. The example has no enabled markets. Live mode can lose the cost of every contract purchased. Reward estimates do not predict contract value or guarantee a payout. Review [execution safeguards](docs/execution.md) before considering live use.

## Start in paper mode

Requires Docker with Compose v2 and access to a PostgreSQL data volume and an archive directory. Run from the repository root on a trusted host.

```sh
umask 077
cp -n .env.example .env
cp -n config.example.toml config.toml
chmod 600 .env
chmod 644 config.toml
mountpoint -q /nas && mkdir -p /nas/kalshi-liquidity-bot && touch /nas/kalshi-liquidity-bot/.liquidity-archive
```

Set a strong `POSTGRES_PASSWORD`, the read-only `KALSHI_API_KEY_ID` and `KALSHI_PRIVATE_KEY_BASE64` in `.env`. The latter is the base64 encoding of the entire PEM file on one line. Keep the keys private. For a different archive location set `ARCHIVE_DIR` in `.env` and create the marker there. Protect the project directory from other users. The unprivileged worker needs read access to the config file.

```sh
docker compose config --quiet
docker compose build
docker compose run --rm --no-deps -T bot validate
docker compose up -d
docker compose logs --tail 30 bot archiver
docker compose exec -T bot bot status
```

See [configuring a market](docs/configuration.md) for the next step. Use [operations](docs/operations.md) to pause, inspect and reconcile the worker. The bot stays idle until a market is enabled.

## Design and maintenance

Start at [AGENTS.md](AGENTS.md) for the topic index and contributor instructions. The [testing guide](docs/testing.md) covers Rust tests, migration tests and the real-data paper benchmark. The [audit guide](docs/audit.md) includes SQL and replay commands. All credentials, account data and strategy changes belong outside source control.
