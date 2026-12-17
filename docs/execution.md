# Execution and risk controls

## Eligibility gates

The worker trades primary subaccount 0. Each configured contract must be active, binary, $1 notional, outside multivariate collections, and have usable prices and an active exchange shard. A synchronized book and a valid tick schedule are required. Missing or malformed incentive terms prevent new purchases. A healthy market without an active program may still have permitted sales.

`exchange::no_fee` accepts the standard `quadratic` model, with an event override taking precedence over the series. It rejects other or unknown models and applies a 330-second guard to scheduled changes. A failed series lookup leaves the event unverified. An unverified ticker loses **all** its bot quotes, including sales. Other verified tickers continue. A failure of shared account, exchange, feed or metadata collection can require portfolio-wide withdrawal. Fee metadata is periodically refreshed. An unannounced change during the cache interval remains a risk.

The bot assumes a direct Kalshi membership with $0.0001 balance precision. At a whole-cent price even a 0.01-contract fill has an exact four-place dollar value. This avoids the sub-cent partial-fill issue described in [fee rounding](https://docs.kalshi.com/getting_started/fee_rounding). Do not deploy on an intermediary account with coarser rounding. An observed taker fill, nonzero execution fee or unexpected execution price is a safety incident. The bot halts and retains unresolved exposure for investigation.

## Isolation and accounting

- A manual resting order on a watched ticker or a signed position inconsistent with bot lots blocks that ticker and withdraws its bot orders. A long YES position is positive and a long NO position negative. Paper mode expects zero real exposure on its test markets. Historical manual activity with no current position or open order does not by itself block trading.
- Never trade configured markets manually while the bot runs. Exchange reads and submissions cannot be atomic. [Kalshi's order API](https://docs.kalshi.com/api-reference/orders/create-order-v2) restricts reduce-only to immediate-or-cancel orders. The bot enforces sale limits in its own ledger. A manual sale racing a bot sale could still produce opposite exposure.
- Inventory is reserved at acquisition cost. Add outstanding and pending purchases at their full limit price. Selling orders reserve contracts and release no dollars until filled. Deduct confirmed FIFO disposals or finalized settlement. A cap reduction can leave inventory above the new cap. This suppresses new purchases until room exists. The bot never liquidates below cost to meet a cap.
- Live funding requires cash after a conservative allowance for non-bot orders to cover working purchases. Cash plus invested cost must cover the smaller of the global limit and summed enabled market limits. The allowance can overestimate cash usage for manual closing orders. Insufficient funds trigger a persistent global halt and withdrawal. Keep adequate free capital for the full strategy.
- Sales are ordered cheapest first. Each sale must cover the maximum lot cost in the FIFO prefix through its cumulative size, plus any stricter configured price floor. Buying 20 at 30¢ and 10 at 40¢ permits selling 20 at 30¢ and 10 at 40¢. Selling 21 at 30¢ fails. The prefix rule remains safe if cheaper orders are canceled. Settlement can realize a loss.

## Order lifecycle

1. The worker keeps matching orders, shrinks quantities at the same price, and cancels incompatible orders. It initiates a new live evaluation after a cancellation or reduction before allocating released funds.
2. Before each create, verify the control latch, feed generation, best opposing price, evaluation age (ten seconds), inventory, working orders and caps. Commit a unique `klb-` client ID and full reservation to PostgreSQL before sending.
3. Use V2 event orders, YES book prices, `post_only`, `good_till_canceled`, self-trade prevention and `cancel_order_on_pause`. Expire after at most 300 seconds. Purchases also expire by the earliest active program end. Reduce and cancel address only known orders. No order sweeping by market or client prefix.
4. Preserve unknown outcomes after transport failure. Recover by exact client ID, ticker and exchange order ID. Reconcile cumulative fills from order-specific history in exchange time order. Apply only new fills, verify zero fees and prices, and commit ledger changes with their evidence. A smaller-than-expected cancel reduction can signal a fill. Reconcile before releasing that reservation.
5. Errors trigger best-effort withdrawal. Ambiguous submissions and execution anomalies latch a stop. A connection failure, process kill, failed database or rejection can leave orders resting until canceled or expired. Verify directly with Kalshi in an incident.

## Paper matching

The paper transport refuses exchange writes. The simulator initializes queue ahead from visible size at each quoted level. It consumes eligible subsequent public trades in price and time order, decrementing queue ahead first. It excludes block trades, trades preceding creation and trades after expiration. It cannot see exact cancellations ahead, recover missed trades, reproduce latency or model how the simulated orders would change the market. A paper fill is evidence about the simulator only.
