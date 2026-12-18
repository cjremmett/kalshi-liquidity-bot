mod api;
mod engine;
mod exchange;
mod feed;
mod model;
mod optimizer;
mod store;
use crate::{
    api::{Api, notify},
    engine::Engine,
    model::*,
    store::Db,
};
use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{sync::Notify, time::sleep};
#[derive(Parser)]
struct Args {
    #[arg(long)]
    config: Option<String>,
    #[command(subcommand)]
    action: Action,
}
#[derive(Subcommand)]
enum Action {
    Run,
    Validate {
        #[arg(long)]
        online: bool,
    },
    Status,
    Pause,
    Resume,
    EmergencyStop,
    ReplayStdin,
    Explain {
        id: String,
    },
    Replay {
        id: String,
    },
    Benchmark {
        #[arg(long, default_value_t = 12)]
        cycles: usize,
    },
    Reconcile,
}
async fn shutdown() {
    let mut term =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
    tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}}
}

async fn monitor(mut e: Engine, bench: Option<usize>) -> Result<()> {
    let live = e.config.bot.mode == Mode::Live;
    let start = Instant::now();
    let mut samples = vec![];
    let mut misses = 0;
    let mut failures = 0;
    let mut attempts = 0;
    e.db.config(&e.config).await?;
    e.state.last_ms = 0;
    let wake = e.wake.clone();
    let signal = shutdown();
    tokio::pin!(signal);
    notify(format!(
        "{} session {} starting",
        e.db.namespace, e.db.session
    ))
    .await;
    let mut first = true;
    let mut exit = Ok(());
    loop {
        let begin = Instant::now();
        let output = e.run_one().await;
        let elapsed = begin.elapsed().as_millis() as i64;
        let interval = e.config.bot.evaluation_interval_seconds;
        let mut wait = Duration::from_secs(interval).saturating_sub(begin.elapsed());
        if wait.is_zero() {
            misses += 1
        }
        match output {
            Ok(true) => {
                let update =
                    e.db.db
                        .execute(
                            "UPDATE evaluation_cycles SET elapsed_ms=$1 WHERE id=$2",
                            &[&elapsed, &e.db.cycle],
                        )
                        .await;
                if let Err(err) = update {
                    exit = Err(err.into());
                    break;
                }
                println!(
                    "cycle={} ms={elapsed} orders={} committed_micro_usd={} reads={} writes={} throttles={}",
                    e.db.cycle,
                    e.state.orders.len(),
                    e.state.invested() + e.state.working(),
                    e.api.reads,
                    e.api.writes,
                    e.api.throttles
                );
                if bench.is_some() {
                    samples.push(elapsed)
                }
            }
            Ok(false) => {
                wait = Duration::from_secs(1);
                if first {
                    println!("waiting for enabled markets and running control state")
                }
            }
            Err(err) => {
                let msg = format!("{err:#}");
                let _ = e.db.log("risk", "", json!({"error":msg})).await;
                notify(format!("{} suspended {msg}", e.db.namespace)).await;
                if let Err(stop) = e.stop("safety withdrawal").await {
                    eprintln!("withdrawal pending {stop}")
                }
                if e.db.db.is_closed() {
                    exit = Err(err);
                    break;
                }
                if live
                    && (msg.contains("unresolved")
                        || msg.contains("execution price")
                        || msg.contains("submission")
                        || msg.contains("maker execution"))
                {
                    let _ = e.db.halt(&msg).await;
                }
                failures += 1;
                wait = Duration::from_secs(2);
            }
        }
        attempts += 1;
        first = false;
        if let Some(n) = bench
            && (samples.len() >= n || attempts >= n + 6)
        {
            break;
        }
        // Remain responsive to operator controls even for long evaluation periods.
        let until = Instant::now() + wait;
        loop {
            tokio::select! {
            _=&mut signal=>{return finish(&mut e).await},
            _=wake.notified()=>{sleep(Duration::from_millis(75)).await;break},
            _=sleep(until.saturating_duration_since(Instant::now()).min(Duration::from_millis(500)))=>{
            if Instant::now()>=until || (!e.state.orders.is_empty() && !matches!(e.db.halted().await,Ok(None))){break}
            }
            }
        }
    }
    finish(&mut e).await?;
    if let Some(n) = bench {
        samples.sort();
        let size:i64=e.db.db.query_one("SELECT coalesce(sum(pg_column_size(inputs)+pg_column_size(plan)+pg_column_size(context)),0)::bigint FROM evaluation_cycles WHERE session_id=$1",&[&e.db.session]).await?.get(0);
        println!(
            "{}",
            json!({"cycles":samples.len(),"median_ms":samples.get(samples.len()/2),"p95_ms":samples.get((samples.len()*95).div_ceil(100).saturating_sub(1)),"misses":misses,"errors":failures,"seconds":start.elapsed().as_secs_f64(),"reads":e.api.reads,"writes":e.api.writes,"throttles":e.api.throttles,"cycle_payload_bytes":size})
        );
        ensure!(samples.len() == n, "incomplete benchmark");
    }
    exit
}
async fn finish(e: &mut Engine) -> Result<()> {
    e.stop("shutdown").await?;
    e.db.db
        .execute(
            "UPDATE bot_sessions SET ended=now() WHERE id=$1",
            &[&e.db.session],
        )
        .await?;
    notify(format!("{} stopped", e.db.namespace)).await;
    Ok(())
}
fn replay(inputs: Value, plan: Value) -> Result<()> {
    let computed = optimizer::optimize(&serde_json::from_value(inputs)?);
    ensure!(
        json!(computed.chosen) == plan["chosen"],
        "replay divergence"
    );
    for (i, &k) in computed.chosen.iter().enumerate() {
        ensure!(
            json!(computed.candidates[i][k].quotes) == plan["candidates"][i][k]["quotes"],
            "quote mismatch"
        )
    }
    println!("selected allocations match");
    Ok(())
}
#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    let args = Args::parse();
    if matches!(args.action, Action::ReplayStdin) {
        let v: Value = serde_json::from_reader(std::io::stdin())?;
        return replay(v["inputs"].clone(), v["plan"].clone());
    }
    if matches!(args.action, Action::EmergencyStop) {
        // Persist both interlocks even if a configuration edit broke parsing
        // or the on-disk mode is different from that of the active writer.
        for mode in [Mode::Live, Mode::Paper] {
            Db::connect(mode).await?.halt("emergency stop").await?;
        }
        println!("paper and live stops latched, verify withdrawal on exchange");
    }
    let path = args
        .config
        .or_else(|| std::env::var("CONFIG").ok())
        .unwrap_or("config.toml".into());
    let cfg = Config::read(&path)?;
    let mode = cfg.bot.mode;
    if let Action::Validate { online } = args.action {
        if online {
            let mut api = Api::new(Mode::Paper)?;
            let ts: Vec<_> = cfg
                .markets
                .iter()
                .filter(|m| m.enabled)
                .map(|m| m.ticker.clone())
                .collect();
            ensure!(!ts.is_empty(), "no enabled markets");
            let meta = exchange::Meta::refresh(&mut api, &ts).await?;
            let markets = api
                .get(&format!("/markets?tickers={}", ts.join(",")))
                .await?;
            for t in ts {
                let m = markets["markets"]
                    .as_array()
                    .context("markets")?
                    .iter()
                    .find(|v| v["ticker"] == t)
                    .context("ticker missing")?;
                let now = chrono::Utc::now().timestamp();
                let fees = meta
                    .fees
                    .get(m["event_ticker"].as_str().context("event")?)
                    .is_some_and(|f| exchange::no_fee(f, now));
                let ps = exchange::programs(
                    meta.programs.get(&t).map(Vec::as_slice).unwrap_or_default(),
                    &Default::default(),
                    now,
                )?;
                println!(
                    "{t} status={} zero_maker_verified={fees} active_programs={}",
                    m["status"],
                    ps.len()
                );
            }
        }
        println!(
            "valid {} configuration, {} enabled",
            mode.name(),
            cfg.markets.iter().filter(|m| m.enabled).count()
        );
        return Ok(());
    }
    let mut db = Db::connect(mode).await?;
    let mut bench = None;
    match args.action {
        Action::Status => {
            println!(
                "{}",
                json!({"halt":db.halted().await?,"state":db.load().await?})
            );
            return Ok(());
        }
        Action::Resume => return db.halt("").await,
        Action::Pause | Action::EmergencyStop => {
            if matches!(args.action, Action::Pause) {
                db.halt("operator pause").await?;
            }
            println!("halt latched; verify cancellation with status");
            if let Err(err) = db.start().await {
                if err.to_string().contains("another trading process") {
                    return Ok(());
                }
                return Err(err);
            }
            let mut engine = Engine {
                state: db.load().await?,
                api: Api::new(mode)?,
                config: cfg,
                db,
                tickers: vec![],
                wake: Default::default(),
                meta: None,
                feed: None,
                path,
            };
            return finish(&mut engine).await;
        }
        Action::Explain { ref id } | Action::Replay { ref id } => {
            let row = db
                .db
                .query_opt(
                    "SELECT inputs,plan,context FROM evaluation_cycles WHERE id=$1",
                    &[id],
                )
                .await?
                .context("cycle not found in hot storage")?;
            let inputs: Value = row.get(0);
            let plan: Value = row.get(1);
            if matches!(args.action, Action::Replay { .. }) {
                replay(inputs, plan)?;
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &json!({"inputs":inputs,"plan":plan,"context":row.get::<_,Value>(2)})
                    )?
                )
            }
            return Ok(());
        }
        Action::Benchmark { cycles } => {
            ensure!(
                mode == Mode::Paper && cycles > 0 && cfg.markets.iter().any(|m| m.enabled),
                "benchmark needs enabled paper markets"
            );
            bench = Some(cycles);
            db.namespace = "benchmark".into();
        }
        _ => {}
    }
    db.start().await?;
    let mut state = if bench.is_some() {
        store::State::default()
    } else {
        db.load().await?
    };
    let mut api = Api::new(mode)?;
    if matches!(args.action, Action::Reconcile) {
        let ts = cfg
            .markets
            .iter()
            .map(|m| m.ticker.clone())
            .chain(state.orders.values().map(|o| o.ticker.clone()))
            .collect::<Vec<_>>();
        let a = exchange::account(&mut api, &ts, &mut state, mode == Mode::Live).await?;
        let mut events = vec![];
        if mode == Mode::Live {
            exchange::reconcile(&mut api, &mut state, &a, &mut events).await?;
        }
        events.append(&mut api.journal);
        db.save(&state, &events).await?;
        for t in ts {
            println!(
                "{t} conflict={}",
                exchange::conflict(&t, &state, &a, mode == Mode::Live)
            )
        }
        return Ok(());
    }
    let engine = Engine {
        state,
        config: cfg,
        api,
        db,
        tickers: vec![],
        wake: Arc::new(Notify::new()),
        meta: None,
        feed: None,
        path,
    };
    monitor(engine, bench).await
}

#[cfg(test)]
mod tests;
