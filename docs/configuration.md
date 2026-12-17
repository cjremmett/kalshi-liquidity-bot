# Configuring a market

The default path is `config.toml`. The global `--config PATH` option takes precedence over `CONFIG`. Both files used in deployment, `.env` and `config.toml`, are ignored by Git and excluded from Docker builds. TOML contains strategy only. Keep secrets in the environment.

## Agent workflow

1. Confirm the operator's exact **market** ticker, outcome, maximum purchase price, per-market capital, and sale policy. Check the shared budget. An event or series ticker cannot identify a contract. Confirm the market title, rules and close time with Kalshi when selecting a contract. The screener in any other project has no effect here.
2. Check active mode, existing orders, inventory, and halt status per [operations](operations.md). Avoid competing with manual trades. An outcome change while inventory exists blocks that ticker.
3. Edit only the requested local entries. Example for a fictitious contract, deliberately disabled below.

```toml
[[markets]]
ticker = "EXAMPLE-NO"
enabled = false
outcome = "NO"
max_buy_price = "0.30"
max_capital_usd = "75.00"
sell_policy = "minimum_price"
min_sell_price = "0.36"
```

4. Validate the proposed file. For staged changes put a complete alternate strategy in `local/proposed.toml`, readable by container UID 65532. Set `enabled = true` on the tickers being checked. These commands only parse and read.

```sh
docker compose run --rm -T --no-deps -v "$PWD/local/proposed.toml:/app/proposed.toml:ro" bot --config /app/proposed.toml validate
docker compose run --rm -T --no-deps -v "$PWD/local/proposed.toml:/app/proposed.toml:ro" bot --config /app/proposed.toml validate --online
```

5. Online validation uses the read key, even for a proposed live config. Inspect each status, `zero_maker_verified` and active program count. Successful parsing alone cannot establish eligibility, funding, safe depth or payout. An enabled market without active incentives can still sell owned inventory.
6. Apply the validated file with the worker stopped if changing modes or replacing the file atomically. Compose bind-mounts a single file. A rename can leave a running container reading the old inode. Use `docker compose up -d --force-recreate bot` after replacement and verify the new revision in PostgreSQL. In-place edits are detected on the next iteration. Invalid edits cause withdrawal. A valid strategy change withdraws quotes across the portfolio and replans. Removing or disabling a ticker also stops its sales. Inventory remains counted until disposal.

## Settings and units

Use quoted decimal strings in dollars for prices, limits and rewards. Unknown keys, duplicate tickers and malformed decimals fail validation. All fields are required except `markets`, `improvement_bps` and the conditional sale floor.

| Field | Meaning |
| --- | --- |
| `bot.mode` | `paper` or `live`. Live needs separate activation. |
| `bot.evaluation_interval_seconds` | 1–120, example 5. A lower value increases API and storage demand. |
| `portfolio.max_capital_usd` | Positive global limit through $1,000,000. Up to six decimal places. |
| `strategy.minimum_projected_reward_usd` | Per-program estimated payout threshold, at least $1. |
| `strategy.max_price_levels_per_market` | 1–10 levels per direction, example 5. |
| `strategy.improvement_bps` | 0–10000. Example 25 gives unchanged quotes a 0.25% preference. Omission means zero. |
| `markets` | Up to ten entries including disabled examples. Remove unused examples as needed. |
| `ticker` and `enabled` | Unique ticker up to 128 ASCII letters, digits, hyphens, underscores or dots. Enable with a TOML boolean. |
| `outcome` | `YES` or `NO`. Applies to purchases and inventory sales. |
| `max_buy_price` | Inclusive ceiling for that outcome. Prices are strictly between $0 and $1, up to four decimal places. Execution uses permitted whole-cent ticks. |
| `max_capital_usd` | Same units and bounds as the portfolio limit, applied to this market. |
| `sell_policy` | `never` holds through settlement. `at_cost` offers at FIFO cost or higher. `minimum_price` also enforces `min_sell_price`. |
| `min_sell_price` | Required only for `minimum_price`. Same price units as the ceiling. |

For the example a purchase at 30¢ NO appears as a YES ask at 70¢. A sale at 36¢ NO appears as a YES bid at 64¢. The ceiling never authorizes buying YES. A zero or missing price is invalid. A ceiling below the first executable tick produces no bid.
