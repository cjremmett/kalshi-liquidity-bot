use crate::{
    model::*,
    store::{Event, Order, event},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use rsa::{
    RsaPrivateKey,
    pkcs1::DecodeRsaPrivateKey,
    pkcs8::DecodePrivateKey,
    pss::BlindedSigningKey,
    signature::{RandomizedSigner, SignatureEncoding},
};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::time::sleep;

pub const ROOT: &str = "https://external-api.kalshi.com/trade-api/v2";
#[derive(Clone)]
pub struct Key {
    id: String,
    rsa: Arc<BlindedSigningKey<Sha256>>,
}
impl Key {
    pub fn load(mode: Mode) -> Result<Self> {
        let pre = if mode == Mode::Live {
            "KALSHI_TRADING_"
        } else {
            "KALSHI_"
        };
        let id = std::env::var(if mode == Mode::Paper {
            "KALSHI_API_KEY_ID"
        } else {
            "KALSHI_TRADING_KEY_ID"
        })?;
        ensure!(!id.is_empty(), "missing key ID");
        if mode == Mode::Live {
            ensure!(
                std::env::var("LIVE_TRADING").as_deref() == Ok("I_ACCEPT_LIVE_ORDERS")
                    && Some(&id) != std::env::var("KALSHI_API_KEY_ID").ok().as_ref(),
                "live activation requires a separate key and explicit environment opt-in"
            );
        }
        let raw = STANDARD.decode(std::env::var(format!("{pre}PRIVATE_KEY_BASE64"))?)?;
        let pem = std::str::from_utf8(&raw)?;
        let key =
            RsaPrivateKey::from_pkcs8_pem(pem).or_else(|_| RsaPrivateKey::from_pkcs1_pem(pem))?;
        Ok(Self {
            id,
            rsa: Arc::new(BlindedSigningKey::new(key)),
        })
    }
    pub fn headers(&self, method: &str, path: &str) -> [(&'static str, String); 3] {
        let ts = chrono::Utc::now().timestamp_millis().to_string();
        let msg = format!("{ts}{method}{}", path.split('?').next().unwrap());
        let sig = self
            .rsa
            .sign_with_rng(&mut rand::rngs::OsRng, msg.as_bytes());
        [
            ("KALSHI-ACCESS-KEY", self.id.clone()),
            ("KALSHI-ACCESS-TIMESTAMP", ts),
            ("KALSHI-ACCESS-SIGNATURE", STANDARD.encode(sig.to_vec())),
        ]
    }
}
pub struct Api {
    pub key: Key,
    #[cfg(test)]
    test_url: Option<String>,
    mode: Mode,
    http: reqwest::Client,
    next: [Instant; 3],
    pub journal: Vec<Event>,
    pub reads: u64,
    pub writes: u64,
    pub throttles: u64,
}
impl Api {
    #[cfg(test)]
    pub fn fake(port: u16, mode: Mode) -> Self {
        let rsa = RsaPrivateKey::new(&mut rand::rngs::OsRng, 1024).unwrap();
        Self {
            key: Key {
                id: "test".into(),
                rsa: Arc::new(BlindedSigningKey::new(rsa)),
            },
            mode,
            http: reqwest::Client::new(),
            next: [Instant::now(); 3],
            journal: vec![],
            reads: 0,
            writes: 0,
            throttles: 0,
            test_url: Some(format!("http://127.0.0.1:{port}")),
        }
    }
    pub fn new(mode: Mode) -> Result<Self> {
        Ok(Self {
            key: Key::load(mode)?,
            #[cfg(test)]
            test_url: None,
            mode,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            next: [Instant::now(); 3],
            journal: vec![],
            reads: 0,
            writes: 0,
            throttles: 0,
        })
    }
    async fn send(&mut self, method: &str, path: &str, body: Value) -> Result<Value> {
        let write = method != "GET";
        ensure!(!write || self.mode == Mode::Live, "paper API cannot write");
        let bucket = if write {
            1
        } else if path.starts_with("/portfolio/balance") {
            2
        } else {
            0
        };
        let now = Instant::now();
        if self.next[bucket] > now {
            sleep(self.next[bucket] - now).await
        }
        self.next[bucket] = Instant::now() + Duration::from_millis([100, 150, 1050][bucket]);
        if write {
            self.writes += 1
        } else {
            self.reads += 1
        }
        #[cfg(test)]
        let root = self.test_url.as_deref().unwrap_or(ROOT);
        #[cfg(not(test))]
        let root = ROOT;
        let mut req = self.http.request(method.parse()?, format!("{root}{path}"));
        for (k, v) in self.key.headers(method, &format!("/trade-api/v2{path}")) {
            req = req.header(k, v);
        }
        if !body.is_null() {
            req = req.json(&body)
        }
        let start = Instant::now();
        let response = req.send().await;
        let Ok(response) = response else {
            self.journal.push(event(
                "http",
                "",
                json!({"method":method,"path":path,"body":body,"error":"transport"}),
            ));
            bail!(
                "transport failure on {method} {}",
                path.split('?').next().unwrap()
            )
        };
        let status = response.status().as_u16();
        let limits: Map<_> = response
            .headers()
            .iter()
            .filter(|(k, _)| k.as_str().starts_with("x-ratelimit"))
            .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
            .collect();
        let v = response.json::<Value>().await.unwrap_or(Value::Null);
        let mut log = json!({"method":method,"path":path,"body":body,"status":status,"ms":start.elapsed().as_millis(),"limits":limits});
        if write || status >= 400 {
            log["response"] = v.clone()
        }
        self.journal.push(event("http", "", log));
        if status == 429 {
            self.throttles += 1;
            self.next[bucket] = Instant::now() + Duration::from_secs(1)
        }
        if method == "POST"
            && path == "/portfolio/events/orders"
            && matches!(status, 400 | 401 | 403 | 404 | 422 | 429)
        {
            return Ok(json!({"rejected":status,"reason":v["code"]}));
        }
        ensure!(
            (200..300).contains(&status) && v.is_object(),
            "Kalshi {method} {} HTTP {status} {}",
            path.split('?').next().unwrap(),
            v["code"].as_str().unwrap_or("")
        );
        Ok(v)
    }
    pub async fn get(&mut self, path: &str) -> Result<Value> {
        self.send("GET", path, Value::Null).await
    }
    pub async fn pages(&mut self, path: &str, key: &str) -> Result<Vec<Value>> {
        let mut result = vec![];
        let mut p = path.to_owned();
        let mut seen = BTreeSet::new();
        loop {
            let v = self.get(&p).await?;
            result.extend_from_slice(v[key].as_array().context("missing page data")?);
            let cursor = v
                .get("cursor")
                .or(v.get("next_cursor"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if cursor.is_empty() {
                return Ok(result);
            }
            ensure!(seen.insert(cursor.to_string()), "repeated API cursor");
            let sep = if path.contains('?') { '&' } else { '?' };
            let enc: String = url::form_urlencoded::byte_serialize(cursor.as_bytes()).collect();
            p = format!("{path}{sep}cursor={enc}");
        }
    }
    pub async fn decrease(&mut self, id: &str, t: &str, by: i64) -> Result<Value> {
        self.send(
            "POST",
            &format!("/portfolio/events/orders/{id}/decrease"),
            json!({
              "market_ticker":t,"exchange_index":-1,"reduce_by":count(by)
            }),
        )
        .await
    }
    pub async fn create(&mut self, o: &Order) -> Result<Value> {
        self.send("POST", "/portfolio/events/orders", wire_order(o))
            .await
    }
    pub async fn extend_expiry(&mut self, o: &Order, expires: i64) -> Result<()> {
        let id = o.exchange.as_deref().context("missing exchange order")?;
        check_order_id(id)?;
        ensure!(
            expires > o.expires && o.quote.qty > 0 && o.filled >= 0,
            "invalid expiry amendment"
        );
        let (side, px) = o.quote.wire(o.outcome);
        // V2 count is the total fill limit, including any fills racing the
        // request. Repeating that limit and price changes only the deadline.
        let total = o
            .quote
            .qty
            .checked_add(o.filled)
            .context("order count overflow")?;
        let r = self
            .send(
                "POST",
                &format!("/portfolio/events/orders/{id}/amend?subaccount=0"),
                json!({"ticker":o.ticker,"side":side,"price":price(px),"count":count(total),
                "client_order_id":o.client,"expiration_time":expires,"exchange_index":-1}),
            )
            .await?;
        ensure!(
            r["order_id"] == id
                && r.get("client_order_id").is_none_or(|v| v == &o.client)
                && r["ts_ms"].is_i64()
                && (r["remaining_count"].is_null()
                    || num(&r["remaining_count"], 2)? == o.quote.qty)
                && (r["fill_count"].is_null() || num(&r["fill_count"], 2)? == 0)
                && (r["average_fee_paid"].is_null() || num(&r["average_fee_paid"], 6)? == 0),
            "unexpected expiry amendment response"
        );
        Ok(())
    }
    pub async fn cancel(&mut self, id: &str, t: &str) -> Result<Value> {
        check_order_id(id)?;
        self.send(
            "DELETE",
            &format!("/portfolio/events/orders/{id}?subaccount=0&market_ticker={t}"),
            Value::Null,
        )
        .await
    }
}
fn check_order_id(id: &str) -> Result<()> {
    ensure!(
        id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') && !id.is_empty(),
        "bad order ID"
    );
    Ok(())
}
pub fn wire_order(o: &Order) -> Value {
    let (side, p) = o.quote.wire(o.outcome);
    json!({"ticker":o.ticker,"side":side,"price":price(p),"count":count(o.quote.qty),
 "time_in_force":"good_till_canceled","expiration_time":o.expires,"post_only":true,
 "cancel_order_on_pause":true,"self_trade_prevention_type":"taker_at_cross",
 "client_order_id":o.client,"subaccount":0,"exchange_index":-1})
}
pub async fn notify(msg: String) {
    eprintln!("{msg}");
    if let Ok(url) = std::env::var("BOT_DISCORD_WEBHOOK_URL")
        && url.starts_with("https://discord.com/api/webhooks/")
    {
        tokio::spawn(async move {
            let result = reqwest::Client::new()
                .post(url)
                .timeout(Duration::from_secs(5))
                .json(&json!({"content":msg,"allowed_mentions":{"parse":[]}}))
                .send()
                .await;
            if !result.is_ok_and(|r| r.status().is_success()) {
                eprintln!("notification failed")
            }
        });
    }
}
