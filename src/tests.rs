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
    let s = score(&i, &i.programs[0], &a, 0, 1.);
    assert!((s.buy - 1. / 6.).abs() < 1e-10);
    assert!(s.qualifies);
    let s = score(&i, &i.programs[0], &[q(false, 4100, 1000)], 0, 1.);
    assert!((s.buy - 0.05).abs() < 1e-10);
    i.book.no.clear();
    assert!(select(i.clone()).is_empty());
    i.book.no.insert(5000, 9999);
    assert!(!score(&i, &i.programs[0], &a, 0, 1.).qualifies);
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

#[tokio::test]
async fn fake_exchange_reject_partial_fill_and_recovery() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut api = Api::fake(listener.local_addr().unwrap().port(), Mode::Live);
    let mock = std::thread::spawn(move || {
        for (path, status, body) in [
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
        ] {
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
