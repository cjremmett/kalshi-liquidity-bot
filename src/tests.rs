use super::*;
use crate::{
    exchange::*,
    optimizer::{optimize, score, valid},
    store::{Order, State},
};
fn q(sell: bool, px: i64, qty: i64) -> Quote {
    Quote { sell, px, qty }
}
fn config() -> Config {
    Config::read("config.example.toml").unwrap()
}
fn input0() -> Input {
    let mut market = config().markets.remove(0);
    market.enabled = true;
    market.max_buy_price = "0.45".into();
    Input {
        market,
        book: Book {
            yes: [(4000, 10000)].into(),
            no: [(5000, 10000)].into(),
        },
        programs: vec![Program {
            id: "program".into(),
            start: 0,
            end: 100,
            pool: 100 * USD,
            target: 10000,
            discount: 5000,
            cap: None,
            accrued: 0.,
        }],
        ticks: (1..100).map(|x| x * 100).collect(),
        unit: 1,
        inventory: Inventory::default(),
        current: vec![],
        blocked: None,
    }
}
fn cycle(inputs: Vec<Input>, available: i64) -> Cycle {
    Cycle {
        scoring: Scoring::WholeLevels,
        inputs,
        available,
        config: config(),
        at: 1,
    }
}
fn select(i: Input) -> Vec<Quote> {
    let p = optimize(&cycle(vec![i], 100 * USD));
    p.candidates[0][p.chosen[0]].quotes.clone()
}
fn order() -> Order {
    Order {
        client: "klb-example".into(),
        exchange: None,
        ticker: "EXAMPLE-A".into(),
        quote: q(false, 4000, 1000),
        outcome: Outcome::YES,
        expires: 1000,
        created: 0,
        ahead: 100,
        filled: 0,
    }
}
#[test]
fn exact_units() {
    assert_eq!(fixed("0.003", 4).unwrap(), 30);
    assert_eq!(fixed("-0.01", 2).unwrap(), -1);
    assert!(fixed("0.10001", 4).is_err());
    assert!(fixed("3e-1", 4).is_err());
    assert_eq!(count(1), "0.01");
    assert_eq!(price(4500), "0.4500")
}
#[test]
fn wire_both_sides() {
    for (o, s, side, p) in [
        (Outcome::YES, false, "bid", "0.3000"),
        (Outcome::YES, true, "ask", "0.3000"),
        (Outcome::NO, false, "ask", "0.7000"),
        (Outcome::NO, true, "bid", "0.7000"),
    ] {
        let mut a = order();
        a.outcome = o;
        a.quote = q(s, 3000, 250);
        let v = api::wire_order(&a);
        assert_eq!(v["price"], p);
        assert_eq!(v["side"], side);
        assert_eq!(v["post_only"], true);
        assert_eq!(v["count"], "2.50");
        assert_eq!(v["time_in_force"], "good_till_canceled");
        assert_eq!(v["cancel_order_on_pause"], true);
        assert_eq!(v["subaccount"], 0);
    }
}
#[test]
fn fifo_floor_after_partial() {
    let mut inv = Inventory::default();
    for (p, n) in [(3000, 2000), (4000, 1000), (2000, 500)] {
        inv.apply("lot".into(), Outcome::YES, &q(false, p, n), 0)
            .unwrap();
    }
    assert!(inv.safe_sales(&[q(true, 3000, 2000), q(true, 4000, 1500)], 0));
    assert!(!inv.safe_sales(&[q(true, 3000, 2001)], 0));
    assert!(!inv.safe_sales(&[q(true, 3000, 2000), q(true, 3500, 500)], 0));
    assert!(!inv.safe_sales(&[q(true, 4000, 3501)], 0));
    assert_eq!(
        inv.apply("sell".into(), Outcome::YES, &q(true, 5000, 2500), 0)
            .unwrap()
            .len(),
        2
    );
    assert_eq!(inv.realized, 4500000);
    assert_eq!(inv.lots[0].qty, 500);
    assert!(!inv.safe_sales(&[q(true, 2500, 500)], 0));
    assert!(
        inv.apply("short".into(), Outcome::YES, &q(true, 5000, 2000), 0)
            .is_err()
    );
}
#[test]
fn no_rewards_still_exit() {
    let mut i = input0();
    i.programs.clear();
    i.inventory
        .apply("x".into(), Outcome::YES, &q(false, 3900, 120), 0)
        .unwrap();
    assert_eq!(select(i.clone()), [q(true, 4100, 120)]);
    i.market.sell_policy = Policy::MinimumPrice;
    i.market.min_sell_price = Some("0.55".into());
    assert_eq!(select(i.clone()), [q(true, 5500, 120)]);
    i.market.sell_policy = Policy::Never;
    assert!(select(i.clone()).is_empty());
    i.market.sell_policy = Policy::AtCost;
    i.blocked = Some("fees".into());
    assert!(select(i).is_empty());
}
#[test]
fn no_crossing_or_opposite_exposure() {
    let mut i = input0();
    i.market.max_buy_price = "0.99".into();
    assert!(!valid(&i, &[q(false, 5000, 1)]));
    assert!(!valid(&i, &[q(false, 4001, 3)]));
    i.market.outcome = Outcome::NO;
    assert!(valid(&i, &[q(false, 5900, 10)]));
    assert!(!valid(&i, &[q(false, 6000, 10)]));
    assert!(!valid(&i, &[q(true, 7500, 10)]));
    i.inventory
        .apply("a".into(), Outcome::NO, &q(false, 4000, 100), 0)
        .unwrap();
    assert!(!valid(&i, &[q(false, 5600, 100), q(true, 5500, 100)]));
}
#[test]
fn two_sided_snapshot_and_discount() {
    let mut i = input0();
    let a = [q(false, 4100, 2000)];
    let s = score(&i, &i.programs[0], &a, 0, 1., Scoring::WholeLevels);
    assert!((s.buy - 1. / 7.).abs() < 1e-10);
    assert!(s.qualifies);
    let s = score(
        &i,
        &i.programs[0],
        &[q(false, 4100, 1000)],
        0,
        1.,
        Scoring::WholeLevels,
    );
    assert!((s.buy - 1. / 22.).abs() < 1e-10);
    i.book.no.clear();
    assert!(select(i.clone()).is_empty());
    i.book.no.insert(5000, 9999);
    assert!(!score(&i, &i.programs[0], &a, 0, 1., Scoring::WholeLevels).qualifies);
}
#[test]
fn whole_price_level_counts_on_either_side_until_better_depth_reaches_target() {
    for outcome in [Outcome::YES, Outcome::NO] {
        let mut i = input0();
        i.market.outcome = outcome;
        let (bid, ask) = if outcome == Outcome::YES {
            (4000, 5000)
        } else {
            (5000, 6000)
        };
        let qs = [q(false, bid, 2500), q(true, ask, 2500)];
        let measure = |i: &Input| score(i, &i.programs[0], &qs, 0, 1., Scoring::WholeLevels);
        // Each tied level already meets target. Our share of each is 20%.
        let s = measure(&i);
        assert!((s.buy - 0.1).abs() < 1e-10 && (s.sell - 0.1).abs() < 1e-10);
        i.book.yes.insert(4100, 9999);
        i.book.no.insert(5100, 9999);
        let s = measure(&i);
        let expected = 0.5 * 1250. / (9999. + 6250.);
        assert!((s.buy - expected).abs() < 1e-10 && (s.sell - expected).abs() < 1e-10);
        i.book.yes.insert(4100, 10000);
        i.book.no.insert(5100, 10000);
        let s = measure(&i);
        assert_eq!((s.buy, s.sell), (0., 0.));
    }
}

#[test]
fn optimizer_can_join_a_level_already_over_target() {
    let mut i = input0();
    i.market.max_buy_price = "0.40".into();
    i.book.yes.insert(4000, 15000);
    assert_eq!(select(i), [q(false, 4000, 25000)]);
}

#[test]
fn deep_next_level_makes_small_best_quote_unpayable_and_legacy_replays() {
    let mut i = input0();
    i.market.outcome = Outcome::NO;
    i.market.max_buy_price = "0.85".into();
    i.book.no = [(8400, 500000)].into();
    i.book.yes = [(1400, 200000)].into();
    i.programs[0].target = 100000;
    i.current = vec![q(false, 8500, 5882)];
    let c = cycle(vec![i], 50 * USD);
    let p = optimize(&c);
    assert!(p.candidates[0][p.chosen[0]].quotes.is_empty());
    let previous = p.candidates[0]
        .iter()
        .find(|r| r.quotes == c.inputs[0].current)
        .unwrap();
    assert_eq!(previous.reason, "no_payable_buy_reward");
    assert!((previous.scores["program"].projected - 49.5 * 5882. / 505882.).abs() < 1e-10);
    let mut old = json!(c);
    old.as_object_mut().unwrap().remove("scoring");
    let old: Cycle = serde_json::from_value(old).unwrap();
    assert_eq!(old.scoring, Scoring::LegacyClipped);
    let plan = optimize(&old);
    assert_eq!(
        plan.candidates[0][plan.chosen[0]].quotes,
        old.inputs[0].current
    );
}

#[test]
fn pre_upgrade_estimates_are_preserved_separately() {
    let mut old = json!(State::default());
    old.as_object_mut().unwrap().remove("whole_level_accrued");
    old["accrued"] = json!({"program":0.9});
    let mut state: State = serde_json::from_value(old).unwrap();
    assert!(state.accrued.is_empty());
    state.accrued.insert("program".into(), 0.01);
    let saved = json!(state);
    assert_eq!(saved["accrued"]["program"], 0.9);
    assert_eq!(saved["whole_level_accrued"]["program"], 0.01);
}

#[test]
fn payout_cap_threshold_and_overlaps() {
    let mut i = input0();
    i.programs[0].cap = Some(USD - 1);
    assert!(select(i.clone()).is_empty());
    i.programs[0].cap = None;
    i.programs[0].pool = USD;
    assert!(select(i.clone()).is_empty());
    i.programs[0].accrued = 0.8;
    assert!(!select(i.clone()).is_empty());
    let mut second = i.programs[0].clone();
    second.id = "more".into();
    i.programs.push(second);
    let p = optimize(&cycle(vec![i], 100 * USD));
    let row = &p.candidates[0][p.chosen[0]];
    assert_eq!(row.scores.len(), 2);
    assert!(row.rate > 0.);
}
#[test]
fn matches_exhaustive_portfolio_search() {
    let mut i = input0();
    i.programs[0].target = 200;
    i.book.yes.clear();
    i.book.yes.insert(4000, 200);
    let mut j = i.clone();
    j.programs[0].pool *= 2;
    for cap in [0, 200000, 700000, 1000000, 1600000, 4000000] {
        let c = cycle(vec![i.clone(), j.clone()], cap);
        let plan = optimize(&c);
        let mut best: f64 = 0.;
        for a in &plan.candidates[0] {
            for b in &plan.candidates[1] {
                if a.reserve + b.reserve <= cap
                    && [a, b]
                        .iter()
                        .all(|r| r.reason == "idle" || r.reason == "eligible")
                {
                    best = best.max(a.rate + b.rate)
                }
            }
        }
        let a = &plan.candidates[0][plan.chosen[0]];
        let b = &plan.candidates[1][plan.chosen[1]];
        assert_eq!(a.rate + b.rate, best);
        assert!(a.reserve + b.reserve <= cap);
    }
}
#[test]
fn books_reject_sequence_gaps_and_negative_depth() {
    let mut c = feed::Cache::default();
    let mut seq = None;
    feed::apply(&mut c,&json!({"type":"orderbook_snapshot","seq":1,"msg":{"market_ticker":"a","yes_dollars_fp":[["0.21","13.01"]]}}),&mut seq).unwrap();
    let mut delta = json!({"type":"orderbook_delta","seq":2,"msg":{"market_ticker":"a","side":"yes","price_dollars":"0.21","delta_fp":"-1.00"}});
    feed::apply(&mut c, &delta, &mut seq).unwrap();
    assert_eq!(c.books["a"].yes[&2100], 1201);
    delta["seq"] = json!(4);
    assert!(feed::apply(&mut c, &delta, &mut seq).is_err());
    delta["seq"] = json!(3);
    delta["msg"]["delta_fp"] = json!("-15.00");
    assert!(feed::apply(&mut c, &delta, &mut seq).is_err());
}
#[test]
fn paper_queue_and_partial_fill() {
    let mut s = State::default();
    let mut events = vec![];
    s.orders.insert("a".into(), order());
    let trade = json!({"market_ticker":"EXAMPLE-A","ts_ms":2,"taker_book_side":"ask","count_fp":"0.75","yes_price_dollars":"0.40"});
    let committed = s.working();
    paper_trades(&mut s, std::slice::from_ref(&trade), &mut events).unwrap();
    assert_eq!(s.orders["a"].ahead, 25);
    paper_trades(&mut s, &[trade], &mut events).unwrap();
    assert_eq!(s.orders["a"].quote.qty, 950);
    assert_eq!(s.invested() + s.working(), committed);
}
#[test]
fn fees_unknown_override_and_transition() {
    let mut v = json!({"series":{"fee_type":"quadratic"},"event":{},"changes":[]});
    assert!(no_fee(&v, 100));
    assert!(!no_fee(&Value::Null, 100));
    v["changes"] = json!([{"scheduled_ts":"1970-01-01T00:06:00Z"}]);
    assert!(!no_fee(&v, 100));
    v["changes"] = json!([]);
    v["event"]["fee_type_override"] = json!("quadratic_with_maker_fees");
    assert!(!no_fee(&v, 100));
}
#[test]
fn manual_order_and_funding() {
    let mut a = Account {
        cash: 0,
        resting: vec![],
        positions: Map::new(),
        conflicts: ["A".to_string()].into(),
        queue: Value::Null,
    };
    let mut s = State::default();
    let mut c = config();
    c.markets[0].enabled = true;
    assert!(conflict("A", &s, &a, true));
    assert!(!conflict("B", &s, &a, true));
    a.positions.insert("B".into(), 100);
    assert!(conflict("B", &s, &a, true));
    s.orders.insert("o".into(), order());
    assert!(engine::funding_ok(&c, &s, 100 * USD));
    assert!(!engine::funding_ok(&c, &s, 99 * USD));
    s.apply("o", q(false, 4000, 500), 0, "fill".into(), &mut vec![])
        .unwrap();
    assert!(engine::funding_ok(&c, &s, 98 * USD));
}
#[test]
fn asymmetric_no_ticks() {
    let t = ticks(
        &json!({"price_ranges":[{"start":"0.02","end":"0.04","step":"0.01"}]}),
        Outcome::NO,
    )
    .unwrap();
    assert_eq!(t, [9600, 9700, 9800]);
}
#[test]
fn replay_inputs_lossless() {
    let c = cycle(vec![input0()], 9000000);
    let again = serde_json::from_value(json!(c)).unwrap();
    assert_eq!(json!(optimize(&c)), json!(optimize(&again)));
}

fn mock_api(responses: Vec<(&'static str, u16, Value)>) -> (Api, std::thread::JoinHandle<()>) {
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api = Api::fake(listener.local_addr().unwrap().port(), Mode::Live);
    let mock = std::thread::spawn(move || {
        for (path, status, body) in responses {
            let (mut conn, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = conn.read(&mut buf).unwrap();
                assert!(n > 0);
                request.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&request);
                if let Some((head, payload)) = text.split_once("\r\n\r\n") {
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: "))
                        .unwrap_or("0")
                        .parse::<usize>()
                        .unwrap();
                    if payload.len() < len {
                        continue;
                    }
                    assert!(head.starts_with(path));
                    assert!(head.contains("kalshi-access-signature:"));
                    if path == "POST /portfolio/events/orders " {
                        let v: Value = serde_json::from_str(payload).unwrap();
                        assert_eq!(v["post_only"], true);
                    }
                    break;
                }
            }
            write!(
                conn,
                "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.to_string().len()
            )
            .unwrap();
        }
    });
    (api, mock)
}

#[tokio::test]
async fn fake_exchange_reject_partial_fill_and_recovery() {
    let (mut api, mock) = mock_api(vec![
        (
            "POST /portfolio/events/orders ",
            400,
            json!({"code":"post_only_cross"}),
        ),
        (
            "POST /portfolio/events/orders ",
            201,
            json!({"client_order_id":"klb-example","order_id":"abc","remaining_count":"10.00","fill_count":"0.00"}),
        ),
        (
            "GET /portfolio/fills?",
            200,
            json!({"fills":[{"order_id":"abc","fill_id":"f","count_fp":"1.00","yes_price_dollars":"0.4000","fee_cost":"0.0000","is_taker":false,"created_time":"2026-01-01T00:00:00Z"}]}),
        ),
        (
            "POST /portfolio/events/orders/abc/decrease ",
            200,
            json!({"remaining_count":"5.00","order_id":"abc"}),
        ),
        (
            "DELETE /portfolio/events/orders/abc?",
            200,
            json!({"reduced_by":"5.00","order_id":"abc"}),
        ),
    ]);
    let mut s = State::default();
    let o = order();
    assert_eq!(api.create(&o).await.unwrap()["rejected"], 400);
    assert_eq!(api.create(&o).await.unwrap()["order_id"], "abc");
    // Simulate crash after exchange acceptance but before saving the response.
    s.orders.insert(o.client.clone(), o);
    let a = Account {
        positions: Map::new(),
        conflicts: Default::default(),
        cash: USD,
        queue: Value::Null,
        resting: vec![json!({
        "ticker":"EXAMPLE-A","order_id":"abc","book_side":"bid","yes_price_dollars":"0.4000","client_order_id":"klb-example","status":"resting","remaining_count_fp":"9.00","fill_count_fp":"1.00"
        })],
    };
    let mut events = vec![];
    reconcile(&mut api, &mut s, &a, &mut events).await.unwrap();
    reconcile(&mut api, &mut s, &a, &mut events).await.unwrap();
    assert_eq!(s.inventory["EXAMPLE-A"].qty(), 100);
    assert_eq!(s.orders["klb-example"].exchange.as_deref(), Some("abc"));
    assert_eq!(s.orders["klb-example"].quote.qty, 900);
    assert_eq!(
        api.decrease("abc", "EXAMPLE-A", 400).await.unwrap()["remaining_count"],
        "5.00"
    );
    assert_eq!(
        api.cancel("abc", "EXAMPLE-A").await.unwrap()["reduced_by"],
        "5.00"
    );
    mock.join().unwrap();
    assert!(!json!(api.journal).to_string().contains("signature"));
}
#[tokio::test]
async fn paper_transport_prohibits_writes() {
    let mut fake = Api::fake(1, Mode::Paper);
    assert!(fake.create(&order()).await.is_err());
    assert!(fake.cancel("abc", "EXAMPLE-A").await.is_err());
    assert_eq!(fake.writes, 0)
}

#[test]
fn subcent_market_keeps_native_ranks_and_skips_rounding_fees() {
    let mut i = input0();
    i.ticks = (1..1000).map(|x| x * 10).collect();
    i.market.max_buy_price = "0.449".into();
    assert!(!valid(&i, &[q(false, 4490, 100)]));
    i.inventory
        .apply("lot".into(), Outcome::YES, &q(false, 4200, 1), 0)
        .unwrap();
    i.market.sell_policy = Policy::MinimumPrice;
    i.market.min_sell_price = Some("0.453".into());
    let quotes = select(i);
    assert!(quotes.iter().any(|q| q.sell && q.px == 4600));
    assert!(quotes.iter().any(|q| !q.sell));
    assert!(quotes.iter().all(|q| q.px % 100 == 0));
}

#[test]
fn config_validation_is_strict() {
    let path = std::env::temp_dir().join(store::uid());
    let template = std::fs::read_to_string("config.example.toml").unwrap();
    for bad in [
        template.replace("EXAMPLE-B", "EXAMPLE-A"),
        template.replace("0.35", "1.0000"),
        template.replace("1.00", "0.99"),
        template.replace(
            "evaluation_interval_seconds = 5",
            "evaluation_interval_seconds = 0",
        ),
        template.replace("minimum_price", "never"),
        template.replace("max_buy_price", "max_bid"),
    ] {
        std::fs::write(&path, bad).unwrap();
        assert!(Config::read(path.to_str().unwrap()).is_err());
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn joint_plan_raises_an_exit_to_make_room_for_a_payable_bid() {
    let mut i = input0();
    i.inventory
        .apply("lot".into(), Outcome::YES, &q(false, 3000, 100), 0)
        .unwrap();
    let quotes = select(i.clone());
    let bid = quotes
        .iter()
        .filter(|q| !q.sell)
        .map(|q| q.px)
        .max()
        .unwrap();
    assert!(bid > 4000);
    assert!(valid(&i, &quotes));
    assert!(quotes.iter().any(|q| q.sell && q.qty == 100 && q.px > bid));
    i.current = quotes;
    i.programs.clear();
    assert_eq!(select(i), vec![q(true, 4100, 100)]);
}

#[test]
fn unaffordable_or_unpayable_bids_cannot_be_retained_for_the_bonus() {
    let mut i = input0();
    i.current = vec![q(false, 4100, 1000)];
    for (pool, budget) in [(USD, 100 * USD), (100 * USD, 0)] {
        i.programs[0].pool = pool;
        let mut c = cycle(vec![i.clone()], budget);
        c.config.strategy.improvement_bps = 10000;
        let plan = optimize(&c);
        assert!(plan.candidates[0][plan.chosen[0]].quotes.is_empty());
    }
}

#[test]
fn invalid_fee_or_conflict_is_scoped_to_the_affected_market() {
    let mut a = input0();
    a.inventory
        .apply("lot".into(), Outcome::YES, &q(false, 3100, 100), 0)
        .unwrap();
    a.current = vec![q(true, 4400, 100), q(false, 4100, 1000)];
    let mut b = input0();
    b.market.ticker = "EXAMPLE-B".into();
    for reason in [
        "maker_fee_or_unknown",
        "external_activity",
        "closed_or_unsupported",
    ] {
        a.blocked = Some(reason.into());
        let plan = optimize(&cycle(vec![a.clone(), b.clone()], 100 * USD));
        assert!(plan.candidates[0][plan.chosen[0]].quotes.is_empty());
        assert!(!plan.candidates[1][plan.chosen[1]].quotes.is_empty());
    }
}

fn resting_row(o: &Order) -> Value {
    let (side, px) = o.quote.wire(o.outcome);
    json!({"ticker":o.ticker,"client_order_id":o.client,"order_id":o.exchange,
        "status":"resting","book_side":side,"yes_price_dollars":price(px),
        "remaining_count_fp":count(o.quote.qty),"fill_count_fp":count(o.filled)})
}

#[test]
fn cancellation_requires_exact_remaining_size_and_identity() {
    for outcome in [Outcome::YES, Outcome::NO] {
        let mut s = State::default();
        let o = Order {
            outcome,
            exchange: Some("abc".into()),
            filled: 1,
            ..order()
        };
        s.orders.insert(o.client.clone(), o.clone());
        let before = s.working();
        let old = json!(s);
        assert!(old.get("recent_cancels").is_none());
        s = serde_json::from_value(old).unwrap();
        for response in [
            json!({"order_id":"abc","reduced_by":"9.99"}),
            json!({"order_id":"abc","reduced_by":"10.01"}),
            json!({"order_id":"wrong","reduced_by":"10.00"}),
            json!({"order_id":"abc","client_order_id":"wrong","reduced_by":"10.00"}),
            json!({"order_id":"abc"}),
        ] {
            assert!(!s.confirm_cancel(&o.client, &response, 1000));
            assert_eq!(s.working(), before);
            assert!(s.recent_cancels.is_empty());
        }
        let ack = json!({"order_id":"abc","client_order_id":o.client,"reduced_by":"10.00"});
        assert!(s.confirm_cancel(&o.client, &ack, 1000));
        assert_eq!(s.working(), 0);
        s = serde_json::from_value(json!(s)).unwrap();
        let row = resting_row(&o);
        s.prune_cancels(10999);
        assert!(s.stale_resting(&row));
        for (field, other) in [
            ("ticker", "EXAMPLE-B"),
            ("client_order_id", "klb-other"),
            ("order_id", "def"),
            ("status", "executed"),
            ("book_side", "invalid"),
            ("yes_price_dollars", "0.4100"),
            ("remaining_count_fp", "9.99"),
            ("fill_count_fp", "0.02"),
        ] {
            let mut changed = row.clone();
            changed[field] = json!(other);
            assert!(!s.stale_resting(&changed), "{field}");
        }
        s.prune_cancels(11000);
        assert!(!s.stale_resting(&row));
    }
}

#[tokio::test]
async fn lagging_resting_read_does_not_block_or_double_reserve() {
    let o = Order {
        exchange: Some("abc".into()),
        ..order()
    };
    let ghost = resting_row(&o);
    let mut manual = ghost.clone();
    manual["client_order_id"] = json!("klb-other");
    manual["order_id"] = json!("different");
    let mut responses = vec![];
    for extra in [false, true] {
        let mut rows = vec![ghost.clone()];
        if extra {
            rows.push(manual.clone());
        }
        for _ in 0..2 {
            responses.push(("GET /portfolio/orders?", 200, json!({"orders":rows})));
        }
        responses.push((
            "GET /portfolio/positions?",
            200,
            json!({"market_positions":[]}),
        ));
        responses.push((
            "GET /portfolio/balance?",
            200,
            json!({"balance_dollars":"100.00"}),
        ));
    }
    let (mut api, mock) = mock_api(responses);
    let mut s = State::default();
    s.orders.insert(o.client.clone(), o.clone());
    assert!(s.confirm_cancel(
        &o.client,
        &json!({"order_id":"abc","reduced_by":"10.00"}),
        chrono::Utc::now().timestamp_millis()
    ));
    let tickers = vec![o.ticker.clone()];
    let a = account(&mut api, &tickers, &mut s, true).await.unwrap();
    assert!(a.resting.is_empty());
    assert_eq!(a.cash, 100 * USD);
    assert!(!conflict(&o.ticker, &s, &a, true));
    let a = account(&mut api, &tickers, &mut s, true).await.unwrap();
    assert_eq!(a.resting, vec![manual]);
    assert!(conflict(&o.ticker, &s, &a, true));
    assert_eq!(a.cash, 96 * USD);
    assert_eq!(api.writes, 0);
    mock.join().unwrap();
}

#[test]
fn renewals_preserve_five_minute_bound_and_program_end() {
    let mut i = input0();
    i.programs[0].end = 2000;
    let mut o = order();
    let renew = |i: &Input, o: &Order, now| engine::renewal(i, o, now, 5).unwrap();
    assert_eq!(renew(&i, &o, 984), None);
    assert_eq!(renew(&i, &o, 985), Some(1285));
    assert_eq!(renew(&i, &o, 1000), None);
    let mut earlier = i.programs[0].clone();
    earlier.end = 1010;
    i.programs.push(earlier);
    assert_eq!(renew(&i, &o, 985), Some(1010));
    o.expires = 1010;
    assert_eq!(renew(&i, &o, 995), None);
    i.programs.clear();
    assert!(engine::renewal(&i, &o, 995, 5).is_err());
    o.quote.sell = true;
    assert_eq!(renew(&i, &o, 995), Some(1295));
}

#[tokio::test]
async fn expiry_only_amend_repeats_original_total_and_rejects_unexpected_changes() {
    let path = "POST /portfolio/events/orders/abc/amend?subaccount=0 ";
    let ok = json!({"order_id":"abc","client_order_id":"klb-example","ts_ms":100,"remaining_count":null,"fill_count":null});
    let mut responses = vec![(path, 200, ok.clone()); 4];
    for (k, v) in [
        ("order_id", "wrong"),
        ("client_order_id", "wrong"),
        ("remaining_count", "9.99"),
        ("fill_count", "0.01"),
        ("average_fee_paid", "0.0001"),
    ] {
        let mut bad = ok.clone();
        bad[k] = json!(v);
        responses.push((path, 200, bad));
    }
    responses.push((path, 404, json!({"code":"order_not_found"})));
    let (mut api, mock) = mock_api(responses);
    let mut o = Order {
        exchange: Some("abc".into()),
        filled: 125,
        ..order()
    };
    for outcome in [Outcome::YES, Outcome::NO] {
        for sell in [false, true] {
            o.outcome = outcome;
            o.quote.sell = sell;
            api.extend_expiry(&o, 1200).await.unwrap();
            let body = &api.journal.last().unwrap()["data"]["body"];
            let (side, px) = o.quote.wire(outcome);
            assert_eq!(
                *body,
                json!({"client_order_id":o.client,"ticker":o.ticker,
                "price":price(px),"count":"11.25","side":side,"expiration_time":1200,"exchange_index":-1})
            );
        }
    }
    for _ in 0..6 {
        assert!(api.extend_expiry(&o, 1200).await.is_err());
    }
    mock.join().unwrap();
    assert_eq!(api.writes, 10);
    assert!(api.extend_expiry(&o, o.expires).await.is_err());
    let mut paper = Api::fake(1, Mode::Paper);
    assert!(paper.extend_expiry(&o, 1200).await.is_err());
    assert_eq!(paper.writes, 0);
}

#[test]
fn requeue_requires_five_minutes_and_competitors_behind_on_the_opening_side() {
    for outcome in [Outcome::YES, Outcome::NO] {
        let mut i = input0();
        i.market.outcome = outcome;
        let mut o = Order {
            outcome,
            exchange: Some("abc".into()),
            created: 700_001,
            expires: 1250,
            filled: 100,
            quote: q(
                false,
                if outcome == Outcome::YES { 4000 } else { 5000 },
                900,
            ),
            ..order()
        };
        i.current = vec![o.quote.clone()];
        let queue = |ahead: &str| json!({"queue_positions":[{"market_ticker":"EXAMPLE-A","order_id":"abc","queue_position_fp":ahead}]});
        let measure = |i: &Input, o: &Order, ahead: &str| {
            engine::opening_queue(i, o, &queue(ahead), Mode::Live, 1000)
        };
        assert_eq!(measure(&i, &o, "0.00"), None);
        o.created -= 1;
        // A renewal and a restart leave the original cooldown in force.
        o = serde_json::from_value(json!(o)).unwrap();
        assert_eq!(measure(&i, &o, "99.99"), Some((9999, 1)));
        assert_eq!(measure(&i, &o, "100.00"), None);
        assert_eq!(measure(&i, &o, "100.01"), None);
        assert_eq!(measure(&i, &o, "0.00"), Some((0, 10000)));
        assert_eq!(
            engine::opening_queue(&i, &o, &Value::Null, Mode::Paper, 1000),
            Some((100, 9900))
        );
        i.current.push(o.quote.clone());
        assert_eq!(measure(&i, &o, "0.00"), None);
        i.current.pop();
        o.expires = 1010;
        assert_eq!(measure(&i, &o, "0.00"), None);
        o.expires = 1200;
        // An exit can have a YES bid or ask on the wire.
        o.quote.sell = true;
        i.current = vec![o.quote.clone()];
        assert_eq!(measure(&i, &o, "0.00"), None);
        assert_eq!(
            engine::opening_queue(&i, &o, &Value::Null, Mode::Paper, 1000),
            None
        );
    }
}

#[test]
fn live_requeue_rejects_uncertain_queue_identity_or_depth() {
    let mut i = input0();
    let mut o = Order {
        exchange: Some("abc".into()),
        created: 1,
        ..order()
    };
    i.current = vec![o.quote.clone()];
    let measure =
        |i: &Input, o: &Order, queue: &Value| engine::opening_queue(i, o, queue, Mode::Live, 500);
    let row = json!({"market_ticker":o.ticker,"order_id":"abc","queue_position_fp":"0.00"});
    let queue = json!({"queue_positions":[row]});
    assert_eq!(measure(&i, &o, &queue), Some((0, 10000)));
    for bad in [
        Value::Null,
        json!({}),
        json!({"queue_positions":[]}),
        json!({"queue_positions":[row,row]}),
    ] {
        assert_eq!(measure(&i, &o, &bad), None);
    }
    for (k, v) in [
        ("order_id", json!("def")),
        ("market_ticker", json!("EXAMPLE-B")),
        ("queue_position_fp", Value::Null),
        ("queue_position_fp", json!("-0.01")),
        ("queue_position_fp", json!("0.001")),
        ("queue_position_fp", json!("bad")),
    ] {
        let mut bad = queue.clone();
        bad["queue_positions"][0][k] = v;
        assert_eq!(measure(&i, &o, &bad), None);
    }
    o.exchange = None;
    assert_eq!(measure(&i, &o, &queue), None);
    o.exchange = Some("abc".into());
    i.blocked = Some("external_activity".into());
    assert_eq!(measure(&i, &o, &queue), None);
    i.blocked = None;
    i.book.yes.remove(&4000);
    i.book.yes.insert(3900, 10000);
    i.book.no.insert(4000, 10000);
    assert_eq!(measure(&i, &o, &queue), None);
}
