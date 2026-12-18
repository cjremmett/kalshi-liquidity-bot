use crate::{
    api::{Api, notify},
    exchange::*,
    feed::Feed,
    model::*,
    optimizer::*,
    store::*,
};
use anyhow::{Context, Result, bail, ensure};
use chrono::Utc;
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc};
use tokio::sync::Notify;

pub struct Engine {
    pub db: Db,
    pub api: Api,
    pub state: State,
    pub config: Config,
    pub wake: Arc<Notify>,
    pub feed: Option<Feed>,
    pub meta: Option<Meta>,
    pub tickers: Vec<String>,
    pub path: String,
}
pub fn funding_ok(c: &Config, s: &State, cash: i64) -> bool {
    // Treat the reported account balance as gross of outstanding buy commitments.
    // The caller has already subtracted a conservative manual-order allowance.
    cash >= s.working() && cash + s.invested() >= c.required()
}

fn deadline(i: &Input, q: &Quote, now: i64) -> Result<i64> {
    let limit = now + 300;
    if q.sell {
        return Ok(limit);
    }
    Ok(limit.min(
        i.programs
            .iter()
            .map(|p| p.end)
            .min()
            .context("no program")?,
    ))
}

pub(crate) fn renewal(i: &Input, o: &Order, now: i64, interval: u64) -> Result<Option<i64>> {
    if o.expires > now + interval as i64 + 10 || o.expires <= now {
        return Ok(None);
    }
    let expires = deadline(i, &o.quote, now)?;
    Ok((expires > o.expires && expires > now + 2).then_some(expires))
}

// The persisted creation time survives expiry amendments and restarts. Every
// replacement starts its own five-minute wait, even at the same price.
pub(crate) fn opening_queue(
    i: &Input,
    o: &Order,
    queue: &Value,
    mode: Mode,
    at: i64,
) -> Option<(i64, i64)> {
    if o.quote.sell
        || o.ticker != i.market.ticker
        || o.outcome != i.market.outcome
        || o.created <= 0
        || at.checked_mul(1000)?.checked_sub(o.created)? < 300_000
        || o.expires <= at + 10
        || i.blocked.is_some()
        || i.current
            .iter()
            .filter(|q| !q.sell && q.px == o.quote.px)
            .count()
            != 1
    {
        return None;
    }
    // Input depth already excludes our own remaining contracts. Queue position
    // counts contracts ahead on this side at exactly this price.
    let depth = *i.book.side(o.outcome == Outcome::NO).get(&o.quote.px)?;
    let ahead = match mode {
        Mode::Paper => o.ahead,
        Mode::Live => {
            let id = o.exchange.as_deref().filter(|id| !id.is_empty())?;
            let mut rows = queue["queue_positions"]
                .as_array()?
                .iter()
                .filter(|r| r["order_id"] == id);
            let row = rows.next()?;
            if rows.next().is_some() || row["market_ticker"] != o.ticker {
                return None;
            }
            num(&row["queue_position_fp"], 2).ok()?
        }
    };
    (ahead >= 0 && depth > ahead).then(|| (ahead, depth - ahead))
}

impl Engine {
    fn live(&self) -> bool {
        self.config.bot.mode == Mode::Live
    }
    async fn flush(&mut self, mut events: Vec<Event>) -> Result<()> {
        events.append(&mut self.api.journal);
        self.db.save(&self.state, &events).await?;
        for e in &events {
            if e["kind"] == "fill" {
                notify(format!(
                    "{} fill {} {}",
                    self.db.namespace, e["ticker"], e["data"]["quote"]
                ))
                .await
            }
        }
        Ok(())
    }
    async fn cancel(&mut self, keys: &[String], reason: &str) -> Result<()> {
        let mut events = vec![];

        for k in keys {
            let Some(mut order) = self.state.orders.get(k).cloned() else {
                continue;
            };
            let confirmed = if self.live() {
                // If POST timed out, recover only by the exact client ID.
                // Never issue a broad cancellation, even on emergency stop.
                if order.exchange.is_none()
                    && let Ok(rows) = self
                        .api
                        .pages(
                            &format!(
                                "/portfolio/orders?subaccount=0&status=resting&ticker={}",
                                order.ticker
                            ),
                            "orders",
                        )
                        .await
                    && let Some(r) = rows
                        .iter()
                        .find(|r| r["client_order_id"] == *k && r["ticker"] == order.ticker)
                {
                    order.exchange = r["order_id"].as_str().map(str::to_owned);
                    self.state.orders.insert(k.clone(), order.clone());
                }
                if let Some(id) = &order.exchange {
                    self.api.cancel(id, &order.ticker).await.is_ok_and(|r| {
                        self.state
                            .confirm_cancel(k, &r, Utc::now().timestamp_millis())
                    })
                } else {
                    false
                }
            } else {
                self.state.orders.remove(k);
                true
            };
            events.push(event(
                "order",
                &order.ticker,
                json!({"action":"cancel","client":k,"reason":reason,"confirmed":confirmed}),
            ));
        }
        self.flush(events).await?;
        // A smaller reduction or 404 can indicate a fill during cancellation.
        // Retain the original reservation until the exact fill history is verified.
        if keys.iter().any(|k| self.state.orders.contains_key(k)) {
            let ts: Vec<_> = self
                .state
                .orders
                .values()
                .map(|o| o.ticker.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let a = account(&mut self.api, &ts, &mut self.state, true).await?;
            let mut next = self.state.clone();
            let mut events = vec![];
            reconcile(&mut self.api, &mut next, &a, &mut events).await?;
            self.state = next;
            self.flush(events).await?;
            ensure!(
                !keys.iter().any(|k| self.state.orders.contains_key(k)),
                "cancellation pending"
            );
        }
        Ok(())
    }
    pub async fn stop(&mut self, reason: &str) -> Result<()> {
        let keys = self.state.orders.keys().cloned().collect::<Vec<_>>();
        self.cancel(&keys, reason).await
    }
    async fn check_write(
        &self,
        t: &str,
        q: &Quote,
        outcome: Outcome,
        generation: u64,
        cycle_time: i64,
        expected_opening_depth: Option<i64>,
    ) -> Result<bool> {
        ensure!(self.db.halted().await?.is_none(), "operator stop");
        ensure!(
            Utc::now().timestamp() - cycle_time <= 10,
            "stale evaluation"
        );
        let g = self.feed.as_ref().context("feed")?.cache.lock().unwrap();
        ensure!(g.ready && g.generation == generation, "feed changed");
        let book = g.books.get(t).context("missing book")?;
        if let Some(depth) = expected_opening_depth
            && book.side(outcome == Outcome::NO).get(&q.px) != Some(&depth)
        {
            return Ok(false);
        }
        let (side, px) = q.wire(outcome);
        let opposite = book
            .side(side == "bid")
            .keys()
            .next_back()
            .copied()
            .unwrap_or(0);
        if opposite + if side == "bid" { px } else { ONE - px } >= ONE {
            self.wake.notify_one();
            return Ok(false);
        }
        Ok(true)
    }
    async fn submit(
        &mut self,
        i: &Input,
        q: &Quote,
        generation: u64,
        cycle_time: i64,
    ) -> Result<()> {
        let t = &i.market.ticker;
        let now = Utc::now().timestamp();
        if !self
            .check_write(t, q, i.market.outcome, generation, cycle_time, None)
            .await?
        {
            return Ok(());
        }
        let mut proposed = self.state.quotes(t);
        proposed.push(q.clone());
        ensure!(
            valid(i, &proposed)
                && (q.sell
                    || self.state.invested() + self.state.working() + q.cost()
                        <= self.config.cap()),
            "unsafe execution transition"
        );
        let expires = deadline(i, q, now)?;
        if expires <= now + 2 {
            return Ok(());
        }
        let client = format!("klb-{}", uid());
        let no = (i.market.outcome == Outcome::NO) ^ q.sell;
        let ahead = *i
            .book
            .side(no)
            .get(&if q.sell { ONE - q.px } else { q.px })
            .unwrap_or(&0);
        let mut order = Order {
            client: client.clone(),
            ticker: t.clone(),
            outcome: i.market.outcome,
            exchange: None,
            quote: q.clone(),
            expires,
            ahead,
            filled: 0,
            created: Utc::now().timestamp_millis(),
        };
        // Persist the full reservation before a packet can reach the exchange.
        self.state.orders.insert(client.clone(), order.clone());
        self.flush(vec![event("intent", t, json!(order))]).await?;
        if self.live() {
            let r = self
                .api
                .create(&order)
                .await
                .context("ambiguous submission")?;
            if r.get("rejected").is_some() {
                self.state.orders.remove(&client);
                self.flush(vec![event(
                    "order",
                    t,
                    json!({"client":client,"rejection":r}),
                )])
                .await?;
                bail!("order rejected by exchange ({})", r["rejected"])
            }
            ensure!(
                r["client_order_id"] == client,
                "exchange client ID mismatch"
            );
            order.exchange = Some(string(&r["order_id"])?);
            self.state.orders.insert(client.clone(), order.clone());
            self.flush(vec![event("order", t, r.clone())]).await?;
            ensure!(
                num(&r["fill_count"], 2)? == 0 && num(&r["remaining_count"], 2)? == q.qty,
                "reconcile immediate order change"
            );
        }
        Ok(())
    }
    async fn execute(&mut self, c: &Cycle, p: &Plan, generation: u64, queue: &Value) -> Result<()> {
        let mut cancel = vec![];
        let mut reduce = vec![];
        let mut renew = vec![];
        let mut requeue = vec![];
        let mut create = vec![];
        let mut actions = vec![];
        for (i, input) in c.inputs.iter().enumerate() {
            let t = &input.market.ticker;
            let row = &p.candidates[i][p.chosen[i]];
            let mut target = row.quotes.clone();
            let mut retained = vec![];
            let mut extensions = Map::new();
            for (key, o) in self.state.orders.iter().filter(|(_, o)| o.ticker == *t) {
                if let Some(pos) = target
                    .iter()
                    .position(|q| q == &o.quote && o.outcome == input.market.outcome)
                {
                    target.remove(pos);
                    retained.push(key.clone());
                    if let Some(expires) =
                        renewal(input, o, c.at, self.config.bot.evaluation_interval_seconds)?
                    {
                        extensions.insert(key.clone(), expires);
                    } else if let Some((ahead, behind)) =
                        opening_queue(input, o, queue, self.config.bot.mode, c.at)
                    {
                        requeue.push((key.clone(), ahead, behind));
                    }
                } else if let Some(pos) = target.iter().position(|q| {
                    q.px == o.quote.px
                        && q.sell == o.quote.sell
                        && q.qty < o.quote.qty
                        && o.outcome == input.market.outcome
                }) {
                    reduce.push((key.clone(), target.remove(pos).qty));
                } else {
                    cancel.push(key.clone());
                }
            }
            let reason = input.blocked.as_deref().unwrap_or(&row.reason);
            actions.push(event(
                "decision",
                t,
                json!({
                    "reason":reason, "choice":p.chosen[i], "keep":retained,
                    "extend_expiry":extensions, "create":target, "target":row.quotes
                }),
            ));
            renew.extend(extensions);
            if let Some(reason) = &input.blocked {
                if self.state.blocked.get(t) != Some(reason) {
                    self.state.blocked.insert(t.clone(), reason.clone());
                    actions.push(event("risk", t, json!({"blocked":reason})));
                    notify(format!("{t} blocked: {reason}")).await;
                }
            } else {
                self.state.blocked.remove(t);
            }
            for q in target {
                create.push((i, q))
            }
        }
        self.flush(actions).await?;
        if !cancel.is_empty() {
            self.cancel(&cancel, "reallocate").await?;
            // Re-read fills, available cash and positions before recycling live exposure.
            if self.live() {
                self.wake.notify_one();
                return Ok(());
            }
        }
        let reducing = !reduce.is_empty();
        for (k, n) in reduce {
            let o = self.state.orders[&k].clone();
            if self.live() {
                let id = o.exchange.as_deref().context("missing exchange order")?;
                let r = self.api.decrease(id, &o.ticker, o.quote.qty - n).await?;
                ensure!(
                    r["order_id"] == id && num(&r["remaining_count"], 2)? == n,
                    "concurrent execution during reduce"
                );
            }
            self.state.orders.get_mut(&k).unwrap().quote.qty = n;
            self.flush(vec![event(
                "order",
                &o.ticker,
                json!({"client":k,"action":"reduce","remaining":n}),
            )])
            .await?;
        }
        if reducing && self.live() {
            self.wake.notify_one();
            return Ok(());
        }
        for (key, expires) in renew {
            let o = &self.state.orders[&key];
            if o.expires <= Utc::now().timestamp()
                || !self
                    .check_write(&o.ticker, &o.quote, o.outcome, generation, c.at, None)
                    .await?
            {
                continue;
            }
            if self.live() {
                self.api
                    .extend_expiry(o, expires)
                    .await
                    .context("ambiguous expiry submission")?;
            }
            let o = self.state.orders.get_mut(&key).unwrap();
            o.expires = expires;
            let updated = event(
                "order",
                &o.ticker,
                json!({"action":"extend_expiry","client":key,"expires":expires}),
            );
            self.flush(vec![updated]).await?;
        }
        // Give required quote changes (especially exits) priority. Recheck
        // same-price depth because the queue and book are separate snapshots.
        if create.is_empty() && cancel.is_empty() && !reducing && !requeue.is_empty() {
            let mut keys = vec![];
            let mut events = vec![];
            for (key, ahead, behind) in requeue {
                let o = &self.state.orders[&key];
                let own = if self.live() { o.quote.qty } else { 0 };
                let expected = ahead + behind + own;
                if !self
                    .check_write(
                        &o.ticker,
                        &o.quote,
                        o.outcome,
                        generation,
                        c.at,
                        Some(expected),
                    )
                    .await?
                {
                    continue;
                }
                events.push(event(
                    "requeue",
                    &o.ticker,
                    json!({"client":key,"ahead":ahead,"behind":behind}),
                ));
                keys.push(key);
            }
            if !keys.is_empty() {
                self.flush(events).await?;
                self.cancel(&keys, "opening_requeue").await?;
                // Reconcile fills and replan before committing any replacement.
                self.wake.notify_one();
                return Ok(());
            }
        }
        for (i, q) in create {
            self.submit(&c.inputs[i], &q, generation, c.at).await?;
        }
        Ok(())
    }
    async fn setup(&mut self) -> Result<bool> {
        let cfg = Config::read(&self.path)?;
        ensure!(
            cfg.bot.mode == self.config.bot.mode,
            "mode changes require a restart"
        );
        if json!(cfg) != json!(self.config) {
            self.stop("configuration change").await?;
            self.config = cfg;
            self.meta = None;
            self.db.config(&self.config).await?;
        }
        // Recover orders for disabled or removed markets after a restart.
        let orphaned: Vec<_> = self
            .state
            .orders
            .iter()
            .filter(|(_, o)| {
                !self
                    .config
                    .markets
                    .iter()
                    .any(|m| m.enabled && m.ticker == o.ticker && m.outcome == o.outcome)
            })
            .map(|(k, _)| k.clone())
            .collect();
        if !orphaned.is_empty() {
            self.cancel(&orphaned, "market removed or changed").await?;
        }
        let mut ticks: BTreeSet<_> = self
            .config
            .markets
            .iter()
            .filter(|m| m.enabled)
            .map(|m| m.ticker.clone())
            .collect();
        ticks.extend(self.state.orders.values().map(|o| o.ticker.clone()));
        ticks.extend(
            self.state
                .inventory
                .iter()
                .filter(|(_, x)| x.qty() > 0)
                .map(|(k, _)| k.clone()),
        );
        let ts: Vec<_> = ticks.into_iter().collect();
        if ts.is_empty() {
            if !self.state.orders.is_empty() {
                self.stop("no enabled markets").await?;
            }
            self.feed = None;
            self.tickers.clear();
            return Ok(false);
        }
        if ts != self.tickers {
            self.tickers = ts.clone();
            self.feed = Some(Feed::new(self.api.key.clone(), ts, self.wake.clone()));
            self.meta = None;
        }
        Ok(true)
    }
    async fn collect(&mut self) -> Result<(Cycle, Value, u64)> {
        let live = self.live();
        let ts = self.tickers.clone();
        let now = Utc::now().timestamp();
        if self.meta.as_ref().is_none_or(|m| now - m.refreshed >= 60) {
            self.meta = Some(Meta::refresh(&mut self.api, &ts).await?);
        }

        let raw = self
            .api
            .get(&format!("/markets?tickers={}", ts.join(",")))
            .await?;
        let markets = raw["markets"].as_array().context("missing markets")?;
        let exchange = self.api.get("/exchange/status").await?;
        let a = account(&mut self.api, &ts, &mut self.state, live).await?;
        let mut events = vec![];
        if live {
            let mut next = self.state.clone();
            reconcile(&mut self.api, &mut next, &a, &mut events).await?;
            self.state = next;
            // A feed outage must never separate confirmed fills from their journal.
            self.flush(std::mem::take(&mut events)).await?;
        }
        let (books, generation, trades, feed) = {
            let mut g = self.feed.as_ref().unwrap().cache.lock().unwrap();
            ensure!(g.ready, "book feed not synchronized");
            (
                g.books.clone(),
                g.generation,
                std::mem::take(&mut g.trades),
                std::mem::take(&mut g.raw),
            )
        };
        if !feed.is_empty() {
            events.push(event("feed", "", json!(feed)))
        }
        if !live {
            paper_trades(&mut self.state, &trades, &mut events)?;
            self.state.orders.retain(|_, o| o.expires > now);
        }
        for m in markets {
            let t = string(&m["ticker"])?;
            if m["status"] == "finalized"
                && let Some(inv) = self.state.inventory.get_mut(&t)
                && inv.qty() > 0
            {
                let o = inv.outcome.context("missing outcome")?;
                let y = num(&m["settlement_value_dollars"], 4)?;
                let q = Quote {
                    sell: true,
                    px: if o == Outcome::YES { y } else { ONE - y },
                    qty: inv.qty(),
                };
                let lots = inv.apply(uid(), o, &q, 0)?;
                events.push(event("disposal", &t, json!({"settled":q,"lots":lots})));
            }
        }
        if live && now - self.state.credit_since > 3600 {
            let since = if self.state.credit_since == 0 {
                now - 86400
            } else {
                self.state.credit_since
            };
            if let Ok(credits) = self
                .api
                .pages(
                    &format!("/portfolio/credit_history?min_ts={since}"),
                    "credits",
                )
                .await
            {
                for r in credits {
                    if r["type"]
                        .as_str()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains("incentive")
                    {
                        events.push(event("credit", "", r));
                    }
                }
                self.state.credit_since = now;
            }
        }
        self.flush(events).await?;
        if live && !funding_ok(&self.config, &self.state, a.cash) {
            self.db.halt("insufficient funds").await?;
            bail!("insufficient funds")
        }
        let now = Utc::now().timestamp();
        let mut inputs = vec![];
        let meta = self.meta.as_ref().unwrap();
        for m in self.config.markets.iter().filter(|m| m.enabled) {
            let r = markets
                .iter()
                .find(|x| x["ticker"] == m.ticker)
                .context("market missing")?;
            inputs.push(input(
                m,
                r,
                &exchange,
                meta,
                &self.state,
                &a,
                books[&m.ticker].clone(),
                live,
                now,
            )?);
        }
        let context = json!({"markets":markets,"fees":meta.fees,"programs":meta.programs,"metadata_at":meta.refreshed,"balance_after_manual_reserve":a.cash,"positions":a.positions,"orders":a.resting,"queue":a.queue,"exchange":exchange,"generation":generation,"portfolio":self.state});
        let available = (self.config.cap() - self.state.invested()).max(0);
        Ok((
            Cycle {
                scoring: Scoring::WholeLevels,
                at: now,
                inputs,
                available,
                config: self.config.clone(),
            },
            context,
            generation,
        ))
    }
    pub async fn run_one(&mut self) -> Result<bool> {
        self.db.cycle = uid();
        if let Some(reason) = self.db.halted().await? {
            self.feed = None;
            self.tickers.clear();
            self.state.last_ms = 0;
            if !self.state.orders.is_empty() {
                self.stop(&reason).await?;
            }
            return Ok(false);
        }
        if !self.setup().await? {
            return Ok(false);
        }
        let (mut cycle, context, generation) = self.collect().await?;
        // Bound estimates to one healthy observation interval. Do not impute downtime.
        let ms = Utc::now().timestamp_millis();
        let dt = if self.state.last_ms == 0 {
            0.
        } else {
            (ms - self.state.last_ms)
                .clamp(0, self.config.bot.evaluation_interval_seconds as i64 * 1000)
                as f64
                / 1000.
        };
        self.state.last_ms = ms;
        let mut events = vec![];
        for i in &mut cycle.inputs {
            if i.blocked.is_some() {
                continue;
            }
            for j in 0..i.programs.len() {
                let p = &i.programs[j];
                let s = score(i, p, &i.current, cycle.at, 1., cycle.scoring);
                let earned = (s.buy + s.sell) * dt.min((cycle.at - p.start) as f64);
                let total = self.state.accrued.entry(p.id.clone()).or_default();
                *total += earned;
                events.push(event(
                    "reward",
                    &i.market.ticker,
                    json!({"program":p.id,"estimate":earned,"accrued":total}),
                ));
                i.programs[j].accrued = *total;
            }
        }
        let day = cycle.at / 86400;
        if self.state.last_report_day != day {
            let realized: i64 = self
                .state
                .inventory
                .values()
                .map(|x| x.realized - x.fees)
                .sum();
            let mut mark = 0;
            let mut cost = 0;
            for i in &cycle.inputs {
                let bid = i
                    .book
                    .side(i.market.outcome == Outcome::NO)
                    .keys()
                    .next_back()
                    .copied()
                    .unwrap_or_default();
                mark += bid * i.inventory.qty();
                cost += i.inventory.cost();
            }
            let summary = json!({"utc_day":day,"realized_micro_usd":realized,"configured_mark_micro_usd":mark,
              "configured_cost_micro_usd":cost,"estimated_accrued_usd":self.state.accrued.values().sum::<f64>()});
            events.push(event("daily", "", summary.clone()));
            if self.state.last_report_day > 0 {
                notify(format!("{} daily portfolio {summary}", self.db.namespace)).await;
            }
            self.state.last_report_day = day;
        }
        self.flush(events).await?;
        let plan = optimize(&cycle);
        self.db.decision(&cycle, &plan, &context).await?;
        self.execute(&cycle, &plan, generation, &context["queue"])
            .await?;
        Ok(true)
    }
}
