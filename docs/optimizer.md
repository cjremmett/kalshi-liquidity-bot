# Optimizer and incentive estimates

`src/optimizer.rs` has no network, database or clock access. The input includes the evaluation time. Given the same normalized cycle and binary, the planner should reproduce the same selected quotes.

## Objective

Maximize estimated **payable incentive dollars per second** across configured markets under integer capital limits. The operator accepts ownership up to the specified purchase price. The planner assigns no probability to a contract outcome, future fill, or future resale. It excludes maker-fee markets and assumes zero execution fees. An incentive can be smaller than the eventual loss on a filled position.

## From depth to dollars

The model follows [Kalshi's liquidity program terms, pages 8–9](https://kalshi-public-docs.s3.amazonaws.com/regulatory/notices/Liquidity%20Incentive%20Program%20-%20July%2015%2C%202026%20Update.pdf#page=8). Review the applicable terms when rules change.

1. Select each interval with `start <= at < end`. Pool and account caps arrive in centi-cents. Multiply by 100 for microdollars. Deduplicate by program ID across upcoming and active pages. Preserve overlapping IDs separately.
2. Add a proposed quote set to competitor depth, after subtracting existing live bot orders. Selling the chosen outcome provides liquidity on the opposite side. Both sides must reach the target for a snapshot to earn anything.
3. Walk each side from best price downward. The reference is the first level where cumulative size reaches one fifth of target. At or above reference, each unit has weight 1. Below it use `(discount_bps / 10000)^ticks_away`. Rank using every exchange tick, including those the bot cannot quote.
4. Include **all orders** at each price, then stop once cumulative size reaches or exceeds the target. A tied order at the last qualifying price counts in full. Worse prices receive nothing. Execution queue rank affects fills and has no weight in the snapshot score. Divide the bot's weighted size by total counted weight for that side. Multiply each share by half the pool divided by the full period in seconds.
5. Limit the combined rate to the remaining account cap spread over remaining seconds. Estimate payout as accrued dollars plus that rate times seconds left. Accrual uses current orders and at most one observed interval. Startup, pauses and gaps do not backfill an entire outage.
6. A program contributes to the objective only when its own projection meets the configured floor. Two $0.60 estimates cannot be pooled. Purchases require positive qualifying buy contribution. Exits may continue at a zero rate. Estimates use floating point and the exchange can round final payouts down.

For example, with a target of 1,000 contracts, suppose the bot quotes 50 contracts alone at the best price and competitors quote 4,950 one tick worse. The second price sets the reference and both levels have full weight. The bot has 50 / 5,000 = 1% of that side. Quoting throughout a $100 program with the other side deep enough would project $0.50, below the $1 minimum.

In a $100 program over 100 seconds, a 20% YES share and zero NO share with both sides deep enough earn an estimated $0.10 per second. With eight seconds left and no accrual, $0.80 falls below the threshold. With $0.30 already estimated, the $1.10 projection qualifies.

## Candidate search and limits

- Construct the most competitive passive sale ladder consistent with inventory, FIFO prefix costs, configured floor and ticks. Merge the tail at the higher required price if the level limit binds. For each candidate bid, raise any conflicting offers to the next safe price. Skip bids that would displace sale quantity. Score both directions together. The planner favors offering permitted inventory even after the program ends.
- Explore up to eight top legal buy ticks under the ceiling, prices at and above up to twelve competitive levels, and retained prices. Test up to sixteen size fractions plus target, reference, existing size and minimum-unit breakpoints. When competing at a qualifying price, consider the full affordable size even if that price already meets target. Explore ladders that lead with reference depth. Include an exit-only or idle alternative.
- Validate integer commitments, tick membership, post-only separation and inventory coverage. Reject purchases lacking payable incentive or exceeding remaining capital. The recorded `reason` explains eligibility. The final portfolio may omit a locally attractive candidate because another market pays more per available dollar.
- A multiple-choice knapsack search combines one row per market. It removes dominated cost/utility points, sampling the frontier above 2,048 states. Stable quote sets receive the configured retention bonus while eligible. The bonus affects selection only. The recorded `rate` remains unadjusted.

This is a bounded search. A better unsampled ladder or a different exit price may exist. Static extrapolation assumes today's observed depth persists through the remaining period. Queue movement, fills, competition, delayed data, excluded snapshots, actual eligibility and changing rules can materially alter credits. Compare archived estimates with applied credits using [audit and replay](audit.md).
