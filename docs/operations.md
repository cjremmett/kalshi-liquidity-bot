# Operating the bot

Run these commands in the project root. `docker compose exec -T bot bot …` invokes the CLI inside the running service. When the service is stopped use `docker compose run --rm --no-deps -T bot …` with a healthy migrated database. Never share raw status or logs publicly.

## Routine checks

```sh
docker compose ps -a
docker compose logs --tail 40 bot archiver
docker compose exec -T bot bot validate
docker compose exec -T bot bot status
docker stats --no-stream
```

Use `validate --online` when at least one market is enabled. Cycle logs show ID, elapsed milliseconds, working order count, committed microdollars and cumulative REST counts. An idle worker waits for enabled markets or a cleared halt. Check the newest cycle time and `risk_events` as well as container health. A running process can be halted.

Optional `BOT_DISCORD_WEBHOOK_URL` accepts a Discord webhook URL. It receives best-effort startup, shutdown, risk, fill, archive failure and daily portfolio messages. Treat its destination as private. Daily accounting records cumulative realized values, configured holdings marked to top bid, and estimated accrual at the first successful cycle of each UTC day. The first observation initializes the baseline. Notifications can be lost on shutdown or network failure.

## Stop and recover

```sh
docker compose exec -T bot bot pause
docker compose exec -T bot bot status
```

Pause latches the current mode. For an incident use `docker compose exec -T bot bot emergency-stop` to latch both paper and live even if the strategy is invalid. A worker holding the writer lock performs the withdrawal. Otherwise the command attempts withdrawal itself for the configured mode. A latched stop is **not a cancellation confirmation**. Verify open orders in Kalshi and inspect `state.orders`. Unknown reservations must be investigated. Do not assume a container restart cleared them.

For maintenance, wait for verified withdrawal before stopping the writer. Keep the same strategy, credentials and database during recovery.

```sh
docker compose stop bot
docker compose run --rm --no-deps -T bot reconcile
docker compose run --rm --no-deps -T bot status
```

Reconciliation reads account state and updates the live ledger without placing orders. Inspect any manual conflict, unknown client ID, rejection, balance shortfall, or fee and price discrepancy. Use [audit queries](audit.md) and compare exchange history. If an intent cannot be resolved, keep the worker halted. Never delete a reservation merely because a resting order disappeared. Repair the cause before a deliberate resume.

```sh
docker compose up -d bot
docker compose exec -T bot bot status
# Only when authorized to restart trading in the configured mode
docker compose exec -T bot bot resume
```

Resume clears only the current mode's latch. An unpaused worker can trade immediately on startup. Graceful SIGTERM or Ctrl-C requests cancellation. Compose allows two minutes to stop. Hard kills bypass cleanup. Never run `docker compose down -v` on the deployment.

## Live activation checklist

1. Confirm operator authorization, direct membership, program eligibility, correct account, adequate funds, safe config, tested paper behavior and a recovery plan. Ensure no other process trades the configured markets.
2. Pause and stop the worker. Verify there are no outstanding live orders from a previous session. Keep the original read-only key. Supply a **distinct** trading key ID and base64 PEM via `KALSHI_TRADING_KEY_ID` and `KALSHI_TRADING_PRIVATE_KEY_BASE64` in the private environment.
3. Live requires both `mode = "live"` and `LIVE_TRADING=I_ACCEPT_LIVE_ORDERS`. Before starting the new worker, run the one-off `pause` command in the new mode to persist its latch. Run `validate --online` and `reconcile` and review status. The online check uses the read key. Reconciliation checks the trading-key account.
4. Recreate the container after changes to environment variables. Verify the halt, then resume only with authorization. Monitor first orders, fees, fills and limits. The development test suite uses a local simulator for writes.
5. To return to paper, pause live, verify cancellations, reconcile, and stop before removing trading credentials and restoring paper mode and `LIVE_TRADING=disabled`. Recreate the worker. Switching modes leaves live inventory and its separate ledger intact.

## Troubleshooting

| Observation | First checks |
| --- | --- |
| No evaluations | Enabled entries, file mount, halt status, DB lock and feed subscription errors |
| No purchases | Market block, program dates, both target depths, qualification, inventory, remaining capital and selected alternative |
| Repeated feed resync | Connectivity, sequence gaps, heartbeat, subscription error and unsupported or stale tickers |
| API throttling or missed deadlines | Read request mix in `exchange_requests`, check other clients, benchmark a longer interval in paper |
| Archive failure | Verify mount, marker, directory permissions, free space and archive manifest per [storage](storage.md) |
| Unexplained position | Stop activity on that ticker, compare ledger and exchange orders, fills and settlement before resuming |
