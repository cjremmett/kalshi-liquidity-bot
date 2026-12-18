# Audit and replay

Start with a cycle ID from the log, a time window, ticker or client ID. Work locally. The database contains balances, positions and private strategy history. Use read-only queries. Include the exact mode, session, config hash, timestamps, market, observed facts and uncertainties in a report.

## Evidence map

| Object | Evidence |
| --- | --- |
| `bot_sessions`, `config_revisions` | Mode, package version, start/end time and canonical config keyed by SHA-256. Keep deployment Git SHAs separately. |
| `evaluation_cycles` | `inputs` is the complete normalized cycle. `plan` holds all evaluated alternatives and zero-based choices. `context` holds market responses, fees, programs, account observations, queue, exchange status, feed generation and portfolio before allocation. |
| `market_evaluations`, `orderbook_snapshots`, `incentive_programs` | Per-ticker normalized inputs, competitor depth and active program terms. |
| `candidate_allocations`, `portfolio_allocations` | All considered rows and the selected subset. |
| `journal` | Timestamped mode, cycle, ticker, kind and JSON payload. Failed cycles and administrative events can have no corresponding evaluation. Use journal ID for ordering within a batch. |
| `orders`, `order_events`, `order_decisions` | Durable intents, exchange or local changes, and proposed actions. A decision to create is insufficient evidence of submission. |
| `fills`, `lot_disposals`, `inventory_lots` | Fill IDs, client links, consumed FIFO lots and remaining lots. |
| `exchange_requests`, `risk_events`, `feed_events` | Request timing, method, path, write bodies, responses to writes and errors, operational controls, blocks and raw buffered messages. Successful read payloads are represented by the relevant cycle data. |
| `reward_estimates`, `reward_credits` | Per-program accrual and observed account incentive credits. Credits are queried hourly in live operation and can be unrelated to this strategy. Match by evidence and deduplicate by credit ID. |
| `state`, `controls`, `archive_manifest` | Latest checkpoint per mode, halt latch and checksums of cold files. |

**Units**. Internal `px` is dollars × 10,000. `qty`, `target`, `ahead` and `filled` are contracts × 100. Multiplication gives microdollars. Reserve, available capital, pool, cap, realized values and fees use microdollars. Candidate `rate` and per-program `buy` and `sell` are dollars per second. `projected` and `accrued` are dollars. `at`, `start`, `end` and `expires` use Unix seconds. Order `created` and `last_ms` use milliseconds. Raw API fields keep exchange units.

## Trace a decision

```sh
docker compose exec postgresql psql -X -U liquidity
```

In psql, start a bounded read-only investigation. Replace `benchmark` with `paper` or `live` for other runs. The first query sets the psql variable `cid`.

```sql
BEGIN READ ONLY;
SET LOCAL statement_timeout = '15s';
SELECT c.id AS cid FROM evaluation_cycles c JOIN bot_sessions s ON s.id=c.session_id
WHERE s.mode='benchmark' ORDER BY c.ts DESC LIMIT 1 \gset
SELECT c.ts,s.mode,c.session_id,c.config_id,c.elapsed_ms,
       c.inputs->>'available' AS available_micro_usd,c.context->>'metadata_at' AS metadata_at
FROM evaluation_cycles c JOIN bot_sessions s ON s.id=c.session_id WHERE c.id=:'cid';

SELECT ticker,src->>'blocked' AS block,src->'current' AS previous,
       candidates->choice->>'reason' AS reason,candidates->choice->'quotes' AS target
FROM market_evaluations WHERE id=:'cid';

SELECT ticker,selected,candidate->>'reason' AS reason,
       (candidate->>'reserve')::numeric/1000000 AS usd,
       (candidate->>'rate')::numeric AS usd_per_second,
       candidate->'scores' AS scores,candidate->'quotes' AS quotes
FROM candidate_allocations WHERE id=:'cid'
ORDER BY selected DESC,usd_per_second DESC LIMIT 20;

SELECT ts,id,ticker,kind,data FROM journal
WHERE cycle=:'cid' AND kind IN ('decision','risk','intent','order','requeue','fill','disposal')
ORDER BY id;
ROLLBACK;
```

A retained opening quote may subsequently generate a `requeue` journal event. The event records the client ID, contracts ahead and estimated contracts behind in hundredths. Verify an `order` cancellation with reason `opening_requeue`, then check the next evaluation and a new intent for a replacement. The optimizer replay covers quote selection. Queue actions also depend on the latest feed and the saved queue observation.

Trace an order across cycles. Replace the synthetic client ID with one from the intent. For an unchanged order, the decision's `extend_expiry` map records proposed deadlines by client ID. Look for a successful amend request and an `order` event with action `extend_expiry` before counting a renewal. The order keeps its original identity. A `stale_resting` journal entry records a reread or an exact stale row excluded after a confirmed cancellation.

```sql
SELECT ts,cycle,kind,data FROM journal
WHERE mode='live' AND ticker='EXAMPLE-A'
  AND coalesce(data->>'client',data->>'client_order_id')='klb-example'
ORDER BY id;

SELECT ts,mode,ticker,data FROM risk_events ORDER BY id DESC LIMIT 20;
SELECT mode,ticker,lots FROM inventory_lots;
SELECT ts,data FROM journal WHERE kind='daily' ORDER BY id DESC LIMIT 5;
SELECT DISTINCT ON (data->>'credit_id') ts,data FROM reward_credits
ORDER BY data->>'credit_id',id DESC;
```

When investigating a missing order, compare the block, candidate `reason`, program projection, competing market allocations and retention bonus. Look for cancel/reduce-only iterations, expired quotes, crossing checks and API failures. For a fill, join its client ID back to intent, then its fill ID to the consumed lots. Distinguish exchange-confirmed facts from simulated queue consumption and model estimates.

New cycles record `inputs.scoring = "WholeLevels"`. Replay interprets missing scoring versions as `LegacyClipped` to reproduce earlier allocations and candidate indices. The old calculation truncated the last qualifying price and placed competitors first. For forward estimates the worker starts a separate `whole_level_accrued` map in the checkpoint. It preserves the earlier `accrued` map for audit and excludes those estimates from eligibility and daily totals. This can understate partial-period earnings after an upgrade. Exchange credits and historical journal entries remain unchanged.

## Reproduce a decision

```sh
id=$(docker compose exec -T postgresql psql -U liquidity -Atc "SELECT id FROM evaluation_cycles ORDER BY ts DESC LIMIT 1")
docker compose exec -T bot bot replay "$id"
docker compose exec -T bot bot explain "$id" | docker compose exec -T bot bot replay-stdin
```

`explain` emits a JSON object with `inputs`, `plan` and `context`. Replay recalculates the chosen indices and compares the actual selected quotes. It sends no orders. A match does not validate every score, exchange execution, fee assumption or observed input. For older records use the binary version associated with that session. [Storage](storage.md) shows how to feed archived JSON to the same checker.
