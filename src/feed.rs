use crate::{api::Key, model::*};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::Notify,
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

#[derive(Default)]
pub struct Cache {
    pub books: Map<Book>,
    pub raw: Vec<Value>,
    pub trades: Vec<Value>,
    pub generation: u64,
    pub ready: bool,
}
pub struct Feed {
    pub cache: Arc<Mutex<Cache>>,
    task: JoinHandle<()>,
}
impl Drop for Feed {
    fn drop(&mut self) {
        self.task.abort()
    }
}
impl Feed {
    pub fn new(key: Key, ts: Vec<String>, wake: Arc<Notify>) -> Self {
        let cache = Arc::new(Mutex::new(Cache::default()));
        let c = cache.clone();
        let task = tokio::spawn(async move {
            loop {
                if let Err(e) = stream(&key, &ts, &c, &wake).await {
                    eprintln!("feed resync {e}")
                }
                {
                    let mut g = c.lock().unwrap();
                    g.ready = false;
                    g.books.clear();
                    g.trades.clear();
                    if g.raw.len() >= 50000 {
                        g.raw.clear();
                    }
                    g.generation += 1;
                }
                wake.notify_one();
                sleep(Duration::from_secs(2)).await;
            }
        });
        Self { cache, task }
    }
}
pub fn apply(cache: &mut Cache, v: &Value, seq: &mut Option<u64>) -> Result<()> {
    let m = &v["msg"];
    let t = m["market_ticker"].as_str().context("ticker")?;
    let n = v["seq"].as_u64().context("sequence")?;
    ensure!(seq.is_none_or(|old| old + 1 == n), "book sequence gap");
    *seq = Some(n);
    if v["type"] == "orderbook_snapshot" {
        let mut book = Book::default();
        for (k, no) in [("yes_dollars_fp", false), ("no_dollars_fp", true)] {
            if let Some(a) = m[k].as_array() {
                for pair in a {
                    book.delta(no, num(&pair[0], 4)?, num(&pair[1], 2)?)?
                }
            }
        }
        cache.books.insert(t.into(), book);
    } else {
        ensure!(m["side"] == "yes" || m["side"] == "no", "unknown side");
        cache
            .books
            .get_mut(t)
            .context("delta without snapshot")?
            .delta(
                m["side"] == "no",
                num(&m["price_dollars"], 4)?,
                num(&m["delta_fp"], 2)?,
            )?;
    }
    Ok(())
}
async fn stream(key: &Key, ts: &[String], cache: &Mutex<Cache>, wake: &Notify) -> Result<()> {
    let mut req = "wss://external-api-ws.kalshi.com/trade-api/ws/v2".into_client_request()?;
    for (k, v) in key.headers("GET", "/trade-api/ws/v2") {
        req.headers_mut().insert(k, v.parse()?);
    }
    let (mut socket, _) = timeout(Duration::from_secs(8), connect_async(req)).await??;
    for (i, ch) in [
        "orderbook_delta",
        "trade",
        "fill",
        "user_orders",
        "market_lifecycle_v2",
    ]
    .iter()
    .enumerate()
    {
        let mut params = json!({"channels":[ch]});
        if i != 4 {
            params["market_tickers"] = json!(ts)
        }
        socket
            .send(Message::Text(
                json!({"id":i+1,"cmd":"subscribe","params":params})
                    .to_string()
                    .into(),
            ))
            .await?;
    }
    let mut ping = tokio::time::interval(Duration::from_secs(4));
    let mut last = std::time::Instant::now();
    let mut seq = None;
    let mut sub = std::collections::BTreeSet::new();
    loop {
        let frame = tokio::select! {
        _=ping.tick()=>{ensure!(last.elapsed()<Duration::from_secs(12),"feed heartbeat timeout");socket.send(Message::Ping(vec![1].into())).await?;continue},
        f=socket.next()=>f.context("websocket disconnected")??
        };
        last = std::time::Instant::now();
        let Message::Text(txt) = frame else { continue };
        let v: Value = serde_json::from_str(&txt)?;
        let kind = v["type"].as_str().unwrap_or("");
        let mut g = cache.lock().unwrap();
        if g.raw.len() >= 50000 {
            bail!("feed buffer full")
        }
        match kind {
            "error" => bail!("subscription error {}", v["msg"]["code"]),
            "subscribed" => {
                sub.insert(
                    v["sid"]
                        .as_u64()
                        .unwrap_or_else(|| v["msg"]["sid"].as_u64().unwrap_or(0)),
                );
            }
            "orderbook_snapshot" | "orderbook_delta" => apply(&mut g, &v, &mut seq)?,
            "trade" => g.trades.push(v["msg"].clone()),
            "fill" | "user_order" | "market_lifecycle_v2" => {
                let m = &v["msg"];
                if !ts
                    .iter()
                    .any(|t| m["market_ticker"] == *t || m["ticker"] == *t)
                {
                    continue;
                }
                if kind != "user_order"
                    || m["status"] != "resting"
                    || !m["client_order_id"]
                        .as_str()
                        .unwrap_or_default()
                        .starts_with("klb-")
                {
                    wake.notify_one();
                }
            }
            _ => continue,
        }
        g.raw.push(v);
        g.ready = sub.len() == 5 && ts.iter().all(|t| g.books.contains_key(t));
    }
}
