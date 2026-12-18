//! Pure planning. Dollars in the objective are estimates only. All feasibility
//! tests use integers, including the final portfolio check.
use crate::model::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Score {
    pub buy: f64,
    pub sell: f64,
    pub projected: f64,
    pub qualifies: bool,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Candidate {
    pub quotes: Vec<Quote>,
    pub reserve: i64,
    pub rate: f64,
    pub scores: Map<Score>,
    pub reason: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plan {
    pub chosen: Vec<usize>,
    pub candidates: Vec<Vec<Candidate>>,
}

// Kalshi adds every order at a price before testing the depth cutoff.
// Queue priority only affects fills. Keep clipped scoring for replay only.
fn share(i: &Input, p: &Program, qs: &[Quote], sell: bool, scoring: Scoring) -> Option<f64> {
    let no = (i.market.outcome == Outcome::NO) ^ sell;
    let mut levels: BTreeMap<i64, (i64, i64)> = BTreeMap::new();
    let mut depth = 0;
    for (&px, &qty) in i.book.side(no).iter().rev() {
        levels.insert(px, (qty, 0));
        depth += qty;
        if depth >= p.target {
            break;
        }
    }
    for q in qs.iter().filter(|q| q.sell == sell) {
        let px = if sell { ONE - q.px } else { q.px };
        levels.entry(px).or_default().1 += q.qty;
    }
    let mut cum = 0;
    let mut reference = None;
    for (&px, &(a, b)) in levels.iter().rev() {
        cum += a + b;
        if reference.is_none() && cum * 5 >= p.target {
            reference = Some(px)
        }
    }
    if cum < p.target {
        return None;
    }
    let rank = |px: i64| {
        let index = i
            .ticks
            .partition_point(|x| *x < if sell { ONE - px } else { px }) as i32;
        if sell { -index } else { index }
    };
    let r = rank(reference?);
    let (mut own, mut total, mut left) = (0., 0., p.target);
    for (&px, &(a, b)) in levels.iter().rev() {
        let w = (p.discount as f64 / 10000.).powi((r - rank(px)).max(0));
        let (credited, depth) = match scoring {
            Scoring::WholeLevels => (b, a + b),
            Scoring::LegacyClipped => ((left - a).max(0).min(b), left.min(a + b)),
        };
        own += w * credited as f64;
        total += w * depth as f64;
        left -= a + b;
        if left <= 0 {
            break;
        }
    }
    Some(if total > 0. { own / total } else { 0. })
}

pub fn score(
    i: &Input,
    p: &Program,
    qs: &[Quote],
    at: i64,
    minimum: f64,
    scoring: Scoring,
) -> Score {
    if !(p.start <= at && at < p.end) {
        return Score::default();
    }
    let (Some(b), Some(s)) = (
        share(i, p, qs, false, scoring),
        share(i, p, qs, true, scoring),
    ) else {
        return Score::default();
    };
    let mut unit = p.pool as f64 / USD as f64 / (p.end - p.start) as f64 / 2.;
    let remaining = (p.end - at) as f64;
    if let Some(cap) = p.cap {
        unit = unit.min(
            (cap as f64 / USD as f64 - p.accrued).max(0.) / remaining / (b + s).max(f64::EPSILON),
        )
    }
    let projected = p.accrued + unit * (b + s) * remaining;
    Score {
        buy: b * unit,
        sell: s * unit,
        projected,
        qualifies: projected >= minimum,
    }
}
pub fn valid(i: &Input, quotes: &[Quote]) -> bool {
    let o = i.market.outcome;
    let mut bid = 0;
    let mut ask = ONE;
    let mut reserve = 0;
    for q in quotes {
        if !(1..ONE).contains(&q.px)
            // Direct member balances settle to 1/10000 USD. Even a 0.01
            // contract partial fill must not require a rounding fee.
            || q.px % 100 != 0
            || q.qty <= 0
            || q.qty % i.unit != 0
            || i.ticks.binary_search(&q.px).is_err()
        {
            return false;
        }
        let (side, px) = q.wire(o);
        if i.book
            .side(side == "bid")
            .last_key_value()
            .is_some_and(|(x, _)| x + px_if_bid(side, px) >= ONE)
        {
            return false;
        }
        if q.sell {
            if i.market.sell_policy == Policy::Never {
                return false;
            }
            ask = ask.min(q.px)
        } else {
            if q.px > i.market.max() {
                return false;
            }
            bid = bid.max(q.px);
            reserve += q.cost()
        }
    }
    bid < ask
        && (reserve == 0 || reserve + i.inventory.cost() <= i.market.cap())
        && i.inventory.safe_sales(quotes, i.market.min())
}
fn px_if_bid(side: &str, px: i64) -> i64 {
    if side == "bid" { px } else { ONE - px }
}

fn exits(i: &Input, max: usize, highest_buy: i64) -> Vec<Quote> {
    if i.market.sell_policy == Policy::Never || i.inventory.qty() == 0 {
        return vec![];
    }
    let mut floor = i.market.min().max(highest_buy + 1).max(
        i.book
            .side(i.market.outcome == Outcome::NO)
            .keys()
            .next_back()
            .copied()
            .unwrap_or(0)
            + 1,
    );
    let mut out: Vec<Quote> = vec![];
    for l in &i.inventory.lots {
        floor = floor.max(l.px);
        let Some(&px) = i.ticks.iter().find(|&&x| x >= floor && x % 100 == 0) else {
            break;
        };
        if out.len() == max || out.last().is_some_and(|q| q.px == px) {
            let q = out.last_mut().unwrap();
            q.px = px;
            q.qty += l.qty;
        } else {
            out.push(Quote {
                sell: true,
                px,
                qty: l.qty,
            })
        }
    }
    out
}

fn choices(i: &Input, c: &Cycle) -> Vec<Candidate> {
    let mut all = vec![];
    if let Some(reason) = &i.blocked {
        return vec![Candidate {
            reason: reason.clone(),
            ..Default::default()
        }];
    }
    let max = c.config.strategy.max_price_levels_per_market;
    let minimum =
        fixed(&c.config.strategy.minimum_projected_reward_usd, 6).unwrap() as f64 / USD as f64;
    let asks = exits(i, max, 0);
    let mut seen = BTreeSet::new();
    let mut evaluate = |mut quotes: Vec<Quote>| {
        quotes.sort();
        if !seen.insert(quotes.clone()) {
            return;
        }
        let mut row = Candidate {
            reserve: quotes.iter().map(Quote::cost).sum(),
            quotes,
            ..Default::default()
        };
        if !valid(i, &row.quotes) {
            row.reason = "unsafe_or_crossing".into()
        } else {
            let mut buy = 0.;
            for p in &i.programs {
                let s = score(i, p, &row.quotes, c.at, minimum, c.scoring);
                if s.qualifies {
                    row.rate += s.buy + s.sell;
                    buy += s.buy
                }
                row.scores.insert(p.id.clone(), s);
            }
            if row.reserve > 0 && buy <= 0. {
                row.reason = "no_payable_buy_reward".into()
            } else if row.reserve > c.available {
                row.reason = "portfolio_limit".into()
            } else if row.quotes.is_empty() {
                row.reason = "idle".into()
            } else {
                row.reason = "eligible".into()
            }
        }
        all.push(row)
    };
    evaluate(asks.clone());
    if !valid(i, &asks) {
        evaluate(vec![]);
    }
    let room = (i.market.cap() - i.inventory.cost()).min(c.available);
    if room <= 0 || i.programs.is_empty() {
        return all;
    }
    let ceiling = i.market.max();
    let side = i.market.outcome == Outcome::NO;
    let best = i.book.side(side).keys().next_back().copied().unwrap_or(0);
    let offer = ONE - i.book.side(!side).keys().next_back().copied().unwrap_or(0);
    let mut ticks: BTreeSet<_> = i
        .ticks
        .iter()
        .copied()
        .filter(|p| *p <= ceiling && *p < offer && *p % 100 == 0)
        .rev()
        .take(8)
        .collect();
    for &v in i.book.side(side).keys().rev().take(12) {
        for k in [
            i.ticks.partition_point(|&x| x < v),
            i.ticks.partition_point(|&x| x <= v),
        ] {
            if let Some(&p) = i.ticks[k..].iter().find(|&&p| p % 100 == 0)
                && p <= ceiling
                && p < offer
            {
                ticks.insert(p);
            }
        }
    }
    for q in &i.current {
        if !q.sell && q.px <= ceiling && q.px < offer {
            ticks.insert(q.px);
        }
    }
    let ticks: Vec<_> = ticks.into_iter().rev().collect();
    let offers_for = |px| {
        if asks.first().is_some_and(|q| q.px <= px) {
            exits(i, max, px)
        } else {
            asks.clone()
        }
    };
    let offered = asks.iter().map(|q| q.qty).sum::<i64>();
    for (idx, &px) in ticks.iter().enumerate() {
        // A more competitive bid may justify raising an exit, but must
        // never displace inventory we could otherwise offer for sale.
        let asks = offers_for(px);
        if asks.iter().map(|q| q.qty).sum::<i64>() != offered {
            continue;
        }
        let through: i64 = i.book.side(side).range(px..).map(|(_, n)| n).sum();
        let better = through - i.book.side(side).get(&px).copied().unwrap_or(0);
        let round_up = |qty: i64| (qty.max(0) + i.unit - 1) / i.unit * i.unit;
        let mut sizes = BTreeSet::new();
        for p in &i.programs {
            let limit = match c.scoring {
                Scoring::LegacyClipped => (p.target - through).min(room / px),
                Scoring::WholeLevels => {
                    if better >= p.target {
                        continue;
                    }
                    // Once a level qualifies, extra size there can still
                    // improve our share unless we already own the entire side.
                    sizes.extend([
                        round_up((p.target + 4) / 5 - through),
                        round_up(p.target - through),
                        round_up(p.target - i.book.side(side).values().sum::<i64>()),
                    ]);
                    if through == 0 {
                        round_up(p.target).min(room / px)
                    } else {
                        room / px
                    }
                }
            };
            if limit <= 0 {
                continue;
            }
            for n in 1..=16 {
                sizes.insert(limit * n / 16);
            }
            if c.scoring == Scoring::LegacyClipped {
                sizes.extend([
                    p.target / 5 - through,
                    p.target - i.book.side(side).values().sum::<i64>(),
                ]);
            }
            sizes.insert(i.unit);
        }
        for q in &i.current {
            if !q.sell && q.px == px {
                sizes.insert(q.qty);
            }
        }
        for size in sizes {
            let qty = size / i.unit * i.unit;
            if qty <= 0 || qty * px > room {
                continue;
            }
            let mut qs = asks.clone();
            qs.push(Quote {
                sell: false,
                px,
                qty,
            });
            evaluate(qs);
        }
        // Explore ladders which use an expensive front level to establish
        // reference depth, then use lower-cost levels for remaining size.
        if px >= best || idx == 0 {
            for levels in 2..=max.min(ticks.len() - idx) {
                for p in &i.programs {
                    let mut qs = asks.clone();
                    let mut budget = room;
                    let (mut left, front) = match c.scoring {
                        Scoring::LegacyClipped => (p.target - through, p.target / 5 - through),
                        Scoring::WholeLevels => (
                            round_up(p.target - through),
                            round_up((p.target + 4) / 5 - through),
                        ),
                    };
                    for (j, &x) in ticks[idx..idx + levels].iter().enumerate() {
                        let size = if j == 0 {
                            front.max(i.unit)
                        } else {
                            left / (levels - j) as i64
                        };
                        let n = size.min(budget / x).min(left) / i.unit * i.unit;
                        if n <= 0 {
                            break;
                        }
                        qs.push(Quote {
                            sell: false,
                            px: x,
                            qty: n,
                        });
                        budget -= x * n;
                        left -= n;
                    }
                    evaluate(qs);
                }
            }
        }
    }
    let mut existing_sales: Vec<_> = i.current.iter().filter(|q| q.sell).cloned().collect();
    existing_sales.sort();
    if !i.current.is_empty()
        && existing_sales
            == offers_for(
                i.current
                    .iter()
                    .filter(|q| !q.sell)
                    .map(|q| q.px)
                    .max()
                    .unwrap_or(0),
            )
        && existing_sales.iter().map(|q| q.qty).sum::<i64>() == offered
        && i.current.iter().filter(|q| !q.sell).count() <= max
    {
        evaluate(i.current.clone());
    }
    all
}

fn utility(c: &Candidate, i: &Input, bps: u32) -> f64 {
    let mut existing = i.current.clone();
    existing.sort();
    let bonus = if c.quotes == existing {
        bps as f64 / 10000.
    } else {
        0.
    };
    c.rate * (1. + bonus)
}
pub fn optimize(c: &Cycle) -> Plan {
    let candidates: Vec<_> = c.inputs.iter().map(|i| choices(i, c)).collect();
    // Pareto frontier of cost and objective. Compress only when the exact
    // frontier grows beyond the beam. No rounded cost is used for feasibility.
    let mut frontier = vec![(0i64, 0f64, Vec::<usize>::new())];
    for (i, rows) in candidates.iter().enumerate() {
        let mut best = BTreeMap::<i64, (f64, usize)>::new();
        for (j, r) in rows.iter().enumerate() {
            if !matches!(r.reason.as_str(), "eligible" | "idle") && !r.quotes.is_empty() {
                continue;
            }
            let v = utility(r, &c.inputs[i], c.config.strategy.improvement_bps);
            let e = best.entry(r.reserve).or_insert((v, j));
            if v > e.0 {
                *e = (v, j)
            }
        }
        let mut next = vec![];
        let mut high = -1.;
        for (cost, (rate, j)) in best {
            if rate <= high {
                continue;
            }
            high = rate;
            for (idx, (spent, value, _)) in frontier.iter().enumerate() {
                if cost + spent > c.available {
                    break;
                }
                next.push((cost + spent, rate + value, idx, j));
            }
        }
        next.sort_unstable_by(|a, b| {
            a.0.cmp(&b.0)
                .then(b.1.total_cmp(&a.1))
                .then(a.2.cmp(&b.2))
                .then(a.3.cmp(&b.3))
        });
        high = -1.;
        next.retain(|r| {
            if r.1 > high {
                high = r.1;
                true
            } else {
                false
            }
        });
        let step = next.len().div_ceil(2048).max(1);
        frontier = next
            .iter()
            .enumerate()
            .filter(|(k, _)| k % step == 0 || k + 1 == next.len())
            .map(|(_, (cost, value, idx, j))| {
                let mut path = frontier[*idx].2.clone();
                path.push(*j);
                (*cost, *value, path)
            })
            .collect();
    }
    Plan {
        chosen: frontier.pop().unwrap().2,
        candidates,
    }
}
