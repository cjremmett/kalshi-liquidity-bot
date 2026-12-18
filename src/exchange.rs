use crate::{api::Api, model::*, store::*};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;
pub fn epoch(v: &Value) -> Result<i64> {
    Ok(chrono::DateTime::parse_from_rfc3339(v.as_str().context("missing date")?)?.timestamp())
}
pub fn string(v: &Value) -> Result<String> {
    Ok(v.as_str().context("missing text field")?.into())
}

pub struct Meta {
    pub fees: Map<Value>,
    pub programs: Map<Vec<Value>>,
    pub refreshed: i64,
}
impl Meta {
    pub async fn refresh(api: &mut Api, tickers: &[String]) -> Result<Self> {
        let mut fees = Map::new();
        let mut programs: Map<Vec<Value>> = Map::new();
        let now = chrono::Utc::now().timestamp();
        let rows = api
            .get(&format!("/markets?tickers={}", tickers.join(",")))
            .await?;
        let et: BTreeSet<_> = rows["markets"]
            .as_array()
            .context("market lookup")?
            .iter()
            .map(|m| string(&m["event_ticker"]))
            .collect::<Result<_>>()?;
        let events = api
            .pages(
                &format!(
                    "/events?tickers={}",
                    et.into_iter().collect::<Vec<_>>().join(",")
                ),
                "events",
            )
            .await?;
        let sch = api.get("/series/fee_changes").await?;
        let ech = api
            .pages("/events/fee_changes", "event_fee_changes")
            .await?;
        for e in events {
            let id = string(&e["event_ticker"])?;
            let series = string(&e["series_ticker"])?;
            let Ok(s) = api.get(&format!("/series/{series}")).await else {
                continue;
            };
            let changes: Vec<_> = sch["series_fee_change_arr"]
                .as_array()
                .context("fee changes missing")?
                .iter()
                .filter(|v| v["series_ticker"] == series)
                .chain(ech.iter().filter(|v| v["event_ticker"] == id))
                .collect();
            fees.insert(
                id,
                json!({"series":s["series"],"event":e,"changes":changes}),
            );
        }
        // The confirmed endpoint is paginated independently for each status.
        for status in ["upcoming", "active"] {
            let rows = api
                .pages(
                    &format!("/incentive_programs?limit=10000&type=liquidity&status={status}"),
                    "incentive_programs",
                )
                .await?;
            for r in rows {
                if let Some(t) = r["market_ticker"].as_str()
                    && tickers.iter().any(|x| x == t)
                    && r["incentive_type"] == "liquidity"
                {
                    let group = programs.entry(t.to_string()).or_default();
                    group.retain(|q| q["id"] != r["id"]);
                    group.push(r);
                }
            }
        }
        Ok(Self {
            fees,
            programs,
            refreshed: now,
        })
    }
}
pub fn no_fee(f: &Value, now: i64) -> bool {
    let kind = if f["event"]["fee_type_override"].is_null() {
        &f["series"]["fee_type"]
    } else {
        &f["event"]["fee_type_override"]
    };
    kind == "quadratic"
        && f["changes"].as_array().is_some_and(|a| {
            a.iter()
                .all(|v| epoch(&v["scheduled_ts"]).is_ok_and(|ts| ts > now + 330))
        })
}
pub fn programs(raw: &[Value], state: &State, now: i64) -> Result<Vec<Program>> {
    let mut out = vec![];
    for r in raw {
        let start = epoch(&r["start_date"])?;
        let end = epoch(&r["end_date"])?;
        if now < start || end <= now {
            continue;
        }
        let id = string(&r["id"])?;
        let target = num(&r["target_size_fp"], 2)?;
        let discount = r["discount_factor_bps"].as_i64().context("no discount")?;
        let pool = r["period_reward"].as_i64().context("no reward")?;
        ensure!(
            (1..=100_000_000).contains(&target)
                && (1..=10000).contains(&discount)
                && (1..=1_000_000_000_000).contains(&pool),
            "unsupported program terms"
        );
        out.push(Program {
            start,
            end,
            accrued: *state.accrued.get(&id).unwrap_or(&0.),
            id,
            pool: pool * 100,
            target,
            discount,
            cap: r["max_reward_per_account"].as_i64().map(|a| a * 100),
        });
    }
    Ok(out)
}
pub fn ticks(m: &Value, o: Outcome) -> Result<Vec<i64>> {
    let mut grid = BTreeSet::new();
    for r in m["price_ranges"]
        .as_array()
        .context("missing tick schedule")?
    {
        let (a, b, s) = (
            num(&r["start"], 4)?,
            num(&r["end"], 4)?,
            num(&r["step"], 4)?,
        );
        ensure!(a >= 0 && b <= ONE && a < b && s > 0, "bad tick schedule");
        for p in (a..=b).step_by(s as usize) {
            if p > 0 && p < ONE {
                grid.insert(if o == Outcome::YES { p } else { ONE - p });
            }
        }
    }
    ensure!(!grid.is_empty(), "no ticks");
    Ok(grid.into_iter().collect())
}

pub struct Account {
    pub cash: i64,
    pub resting: Vec<Value>,
    pub positions: Map<i64>,
    pub conflicts: BTreeSet<String>,
    pub queue: Value,
}

impl State {
    // A smaller reduction may mean a fill raced the DELETE. Leave the entire
    // reservation in place for reconciliation unless the full remainder is gone.
    pub fn confirm_cancel(&mut self, client: &str, response: &Value, at_ms: i64) -> bool {
        let Some(o) = self.orders.get(client) else {
            return false;
        };
        if o.client != client
            || o.exchange
                .as_deref()
                .is_none_or(|id| id.is_empty() || response["order_id"] != id)
            || response.get("client_order_id").is_some_and(|v| v != client)
            || num(&response["reduced_by"], 2).ok() != Some(o.quote.qty)
        {
            return false;
        }
        let order = self.orders.remove(client).unwrap();
        self.recent_cancels
            .insert(client.into(), ConfirmedCancel { order, at_ms });
        true
    }

    pub(crate) fn prune_cancels(&mut self, now_ms: i64) {
        self.recent_cancels
            .retain(|_, c| (0..10_000).contains(&now_ms.saturating_sub(c.at_ms)));
    }

    pub(crate) fn stale_resting(&self, r: &Value) -> bool {
        let Some(client) = r["client_order_id"].as_str() else {
            return false;
        };
        let Some(c) = self.recent_cancels.get(client) else {
            return false;
        };
        let o = &c.order;
        let (side, px) = o.quote.wire(o.outcome);
        !self.orders.contains_key(client)
            && o.client == client
            && o.exchange
                .as_deref()
                .is_some_and(|id| !id.is_empty() && r["order_id"] == id)
            && r["ticker"] == o.ticker
            && r["status"] == "resting"
            && r["book_side"] == side
            && num(&r["yes_price_dollars"], 4).ok() == Some(px)
            && num(&r["remaining_count_fp"], 2).ok() == Some(o.quote.qty)
            && num(&r["fill_count_fp"], 2).ok() == Some(o.filled)
    }
}

pub async fn account(
    api: &mut Api,
    tickers: &[String],
    s: &mut State,
    live: bool,
) -> Result<Account> {
    const RESTING: &str = "/portfolio/orders?subaccount=0&status=resting&limit=200";
    let mut raw = api.pages(RESTING, "orders").await?;
    if live && !s.recent_cancels.is_empty() {
        s.prune_cancels(chrono::Utc::now().timestamp_millis());
        // REST can trail the matching engine. Retry the read once under the
        // normal rate limiter. Never retry the DELETE or match by prefix.
        if raw.iter().any(|r| s.stale_resting(r)) {
            api.journal
                .push(event("stale_resting", "", json!({"action":"reread"})));
            raw = api.pages(RESTING, "orders").await?;
            s.prune_cancels(chrono::Utc::now().timestamp_millis());
        }
    }
    let mut resting = vec![];
    let mut conflicts = BTreeSet::new();
    let mut manual = 0;
    for r in raw {
        let t = string(&r["ticker"])?;
        if live && s.stale_resting(&r) {
            api.journal.push(event("stale_resting", &t, r));
            continue;
        }
        if !live
            || !s
                .orders
                .contains_key(r["client_order_id"].as_str().unwrap_or(""))
        {
            if tickers.contains(&t) {
                conflicts.insert(t.clone());
            }
            if live {
                let price = match r["book_side"].as_str() {
                    Some("bid") => num(&r["yes_price_dollars"], 4)?,
                    Some("ask") => num(&r["no_price_dollars"], 4)?,
                    _ => ONE,
                };
                manual += num(&r["remaining_count_fp"], 2)? * price;
            }
        }
        if tickers.contains(&t) {
            resting.push(r);
        }
    }
    let mut positions = Map::new();
    for p in api
        .pages(
            "/portfolio/positions?subaccount=0&count_filter=position",
            "market_positions",
        )
        .await?
    {
        let t = string(&p["ticker"])?;
        if tickers.contains(&t) {
            positions.insert(t, num(&p["position_fp"], 2)?);
        }
    }
    let balance = api.get("/portfolio/balance?subaccount=0").await?;
    let cash = num(&balance["balance_dollars"], 6)? - manual;
    let queue = if live && !s.orders.is_empty() {
        api.get(&format!(
            "/portfolio/orders/queue_positions?subaccount=0&market_tickers={}",
            tickers.join(",")
        ))
        .await
        .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    Ok(Account {
        cash,
        resting,
        positions,
        conflicts,
        queue,
    })
}

pub async fn reconcile(
    api: &mut Api,
    state: &mut State,
    a: &Account,
    events: &mut Vec<Event>,
) -> Result<()> {
    // Stage all fills in exchange time order, then commit the complete batch.
    let mut fills = vec![];
    let mut done = vec![];
    for (key, o) in &mut state.orders {
        let mut current = a
            .resting
            .iter()
            .find(|r| r["client_order_id"] == *key)
            .cloned();
        if current.is_none() {
            current = if let Some(id) = &o.exchange {
                Some(api.get(&format!("/portfolio/orders/{id}")).await?["order"].clone())
            } else {
                api.pages(
                    &format!(
                        "/portfolio/orders?ticker={}&subaccount=0&min_ts={}",
                        o.ticker,
                        o.created / 1000 - 60
                    ),
                    "orders",
                )
                .await?
                .into_iter()
                .find(|r| r["client_order_id"] == *key)
            };
        }
        let r = current.context("unresolved submission, retaining reservation")?;
        ensure!(
            r["ticker"] == o.ticker && r["client_order_id"] == *key,
            "order identity mismatch"
        );
        let id = string(&r["order_id"])?;
        let (book_side, yes_px) = o.quote.wire(o.outcome);
        ensure!(
            o.exchange.as_ref().is_none_or(|x| *x == id)
                && r["book_side"] == book_side
                && num(&r["yes_price_dollars"], 4)? == yes_px,
            "unexpected order modification"
        );
        let recovered = o.exchange.is_none();
        o.exchange = Some(id.clone());
        let total = num(&r["fill_count_fp"], 2)?;
        if total != o.filled {
            let mut all = api
                .pages(
                    &format!("/portfolio/fills?subaccount=0&order_id={id}"),
                    "fills",
                )
                .await?;
            all.sort_by_key(|f| (f["created_time"].to_string(), f["fill_id"].to_string()));
            let mut seen = 0;
            for f in all {
                ensure!(
                    f["order_id"] == id && f["is_taker"] == false,
                    "unverified maker execution"
                );
                let qty = num(&f["count_fp"], 2)?;
                seen += qty;
                if seen <= o.filled {
                    continue;
                }
                let px = num(
                    &f[if o.outcome == Outcome::YES {
                        "yes_price_dollars"
                    } else {
                        "no_price_dollars"
                    }],
                    4,
                )?;
                let fee = num(&f["fee_cost"], 6)?;
                ensure!(
                    px == o.quote.px && fee == 0,
                    "unexpected fee or execution price"
                );
                fills.push((
                    string(&f["created_time"])?,
                    string(&f["fill_id"])?,
                    key.clone(),
                    Quote {
                        sell: o.quote.sell,
                        qty,
                        px,
                    },
                    fee,
                ));
            }
            ensure!(seen == total, "incomplete fill history");
        }
        if r["status"] == "resting" {
            ensure!(
                num(&r["remaining_count_fp"], 2)? + total == o.quote.qty + o.filled,
                "unexplained quantity change"
            )
        } else {
            ensure!(
                r["status"] == "canceled" || r["status"] == "executed",
                "unrecognized order status"
            );
            done.push(key.clone());
        }
        if !a.resting.contains(&r) || total != o.filled || recovered {
            events.push(event("order", &o.ticker, r));
        }
    }
    fills.sort();
    for (_, id, key, q, fee) in fills {
        state.apply(&key, q, fee, id, events)?
    }
    for k in done {
        state.orders.remove(&k);
    }
    Ok(())
}

pub fn conflict(t: &str, s: &State, a: &Account, live: bool) -> bool {
    let expected = if live {
        s.inventory.get(t).map_or(0, |i| {
            if i.outcome == Some(Outcome::NO) {
                -i.qty()
            } else {
                i.qty()
            }
        })
    } else {
        0
    };
    a.conflicts.contains(t) || a.positions.get(t).copied().unwrap_or(0) != expected
}
pub fn paper_trades(state: &mut State, trades: &[Value], events: &mut Vec<Event>) -> Result<()> {
    for trade in trades {
        if trade["is_block_trade"] == true {
            continue;
        }
        let side = match trade["taker_book_side"].as_str() {
            Some("bid") => "ask",
            Some("ask") => "bid",
            _ => continue,
        };
        let px = num(&trade["yes_price_dollars"], 4)?;
        let ts = trade["ts_ms"].as_i64().unwrap_or(0);
        let mut volume = num(&trade["count_fp"], 2)?;
        let mut keys: Vec<_> = state
            .orders
            .iter()
            .filter_map(|(k, o)| {
                let (b, p) = o.quote.wire(o.outcome);
                (b == side
                    && trade["market_ticker"] == o.ticker
                    && ts > o.created
                    && ts < o.expires * 1000
                    && if b == "bid" { p >= px } else { p <= px })
                .then(|| (if b == "bid" { -p } else { p }, o.created, k.clone()))
            })
            .collect();
        keys.sort();
        for (_, _, key) in keys {
            let o = state.orders.get_mut(&key).unwrap();
            let ahead = volume.min(o.ahead);
            o.ahead -= ahead;
            volume -= ahead;
            let n = volume.min(o.quote.qty);
            if n > 0 {
                let q = Quote {
                    qty: n,
                    ..o.quote.clone()
                };
                state.apply(&key, q, 0, uid(), events)?;
                volume -= n;
            }
        }
        state.orders.retain(|_, o| o.quote.qty > 0);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn input(
    m: &Market,
    raw: &Value,
    exchange: &Value,
    meta: &Meta,
    state: &State,
    a: &Account,
    mut book: Book,
    live: bool,
    now: i64,
) -> Result<Input> {
    let t = &m.ticker;
    let inv = state.inventory.get(t).cloned().unwrap_or_default();
    let current = state.quotes(t);
    let event = raw["event_ticker"].as_str().unwrap_or("");
    let fee = meta.fees.get(event);
    let index = raw["exchange_index"].as_i64();
    let active = exchange["trading_active"] == true
        && exchange["exchange_active"] == true
        && index.is_some()
        && exchange["exchange_index_statuses"]
            .as_array()
            .is_some_and(|a| {
                a.iter().any(|s| {
                    s["exchange_index"].as_i64() == index
                        && s["trading_active"] == true
                        && s["exchange_active"] == true
                })
            });
    let mut blocked = if !m.enabled {
        Some("disabled")
    } else if !active
        || raw["status"] != "active"
        || raw["market_type"] != "binary"
        || raw["notional_value_dollars"] != "1.0000"
        || raw.get("mve_collection_ticker").is_some()
    {
        Some("closed_or_unsupported")
    } else if !fee.is_some_and(|f| no_fee(f, now)) {
        Some("maker_fee_or_unknown")
    } else if inv.qty() > 0 && inv.outcome != Some(m.outcome) {
        Some("outcome_change_with_inventory")
    } else if conflict(t, state, a, live) {
        Some("external_activity")
    } else {
        None
    }
    .map(str::to_string);
    if live && blocked.is_none() {
        for q in &current {
            let (side, p) = q.wire(m.outcome);
            let no = side == "ask";
            if book
                .delta(no, if no { ONE - p } else { p }, -q.qty)
                .is_err()
            {
                blocked = Some("own_depth_unconfirmed".into());
                break;
            }
        }
    }
    let grid = ticks(raw, m.outcome).unwrap_or_default();
    if blocked.is_none()
        && (grid.is_empty()
            || book.yes.keys().next_back().unwrap_or(&0) + book.no.keys().next_back().unwrap_or(&0)
                >= ONE)
    {
        blocked = Some("invalid_book_or_ticks".into());
    }
    let ps = programs(
        meta.programs.get(t).map(Vec::as_slice).unwrap_or(&[]),
        state,
        now,
    )
    .unwrap_or_default();
    Ok(Input {
        market: m.clone(),
        book,
        programs: ps,
        ticks: grid,
        unit: if raw["fractional_trading_enabled"] == false {
            100
        } else {
            1
        },
        inventory: inv,
        current,
        blocked,
    })
}
