use crate::model::*;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

pub fn uid() -> String {
    Uuid::new_v4().to_string()
}
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Order {
    pub client: String,
    pub exchange: Option<String>,
    pub ticker: String,
    pub outcome: Outcome,
    pub quote: Quote,
    pub expires: i64,
    pub ahead: i64,
    pub filled: i64,
    pub created: i64,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct ConfirmedCancel {
    pub order: Order,
    pub at_ms: i64,
}

#[derive(Default, Serialize, Deserialize, Clone)]
pub struct State {
    pub orders: Map<Order>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub recent_cancels: Map<ConfirmedCancel>,
    pub inventory: Map<Inventory>,
    // Preserve pre-upgrade estimates, but never count them toward a payout.
    #[serde(default, rename = "accrued")]
    pub legacy_accrued: Map<f64>,
    #[serde(default, rename = "whole_level_accrued")]
    pub accrued: Map<f64>,
    pub last_ms: i64,
    pub credit_since: i64,
    #[serde(default)]
    pub last_report_day: i64,
    pub blocked: Map<String>,
}
impl State {
    pub fn invested(&self) -> i64 {
        self.inventory.values().map(Inventory::cost).sum()
    }
    pub fn working(&self) -> i64 {
        self.orders.values().map(|o| o.quote.cost()).sum()
    }
    pub fn quotes(&self, t: &str) -> Vec<Quote> {
        self.orders
            .values()
            .filter(|o| o.ticker == t)
            .map(|o| o.quote.clone())
            .collect()
    }
    pub fn apply(
        &mut self,
        key: &str,
        fill: Quote,
        fee: i64,
        id: String,
        events: &mut Vec<Event>,
    ) -> Result<()> {
        let o = self.orders.get_mut(key).context("unknown order")?;
        ensure!(
            fill.sell == o.quote.sell && fill.qty <= o.quote.qty,
            "unexpected fill"
        );
        let inv = self.inventory.entry(o.ticker.clone()).or_default();
        let used = inv.apply(id.clone(), o.outcome, &fill, fee)?;
        o.quote.qty -= fill.qty;
        o.filled += fill.qty;
        events.push(event(
            "fill",
            &o.ticker,
            json!({"id":id,"client":key,"quote":fill,"fee":fee,"outcome":o.outcome}),
        ));
        if !used.is_empty() {
            events.push(event(
                "disposal",
                &o.ticker,
                json!({"id":id,"lots":used,"sale":fill}),
            ))
        }
        Ok(())
    }
}
pub type Event = Value;
pub fn event(kind: &str, t: &str, data: Value) -> Event {
    json!({"kind":kind,"ticker":t,"data":data})
}
pub struct Db {
    pub db: Client,
    pub namespace: String,
    pub session: String,
    pub cycle: String,
    pub revision: String,
}
impl Db {
    pub async fn connect(mode: Mode) -> Result<Self> {
        let mut cfg = tokio_postgres::Config::new();
        for (var, def) in [
            ("PGUSER", "liquidity"),
            ("PGPASSWORD", ""),
            ("PGHOST", "localhost"),
            ("PGDATABASE", "liquidity"),
            ("PGPORT", "5432"),
        ] {
            let x = std::env::var(var).unwrap_or(def.into());
            match var {
                "PGUSER" => cfg.user(x),
                "PGPASSWORD" => cfg.password(x),
                "PGHOST" => cfg.host(x),
                "PGDATABASE" => cfg.dbname(x),
                _ => cfg.port(x.parse()?),
            };
        }
        let (db, connection) = cfg.connect(NoTls).await?;
        tokio::spawn(async move {
            if let Err(e) = connection.await {
                eprintln!("database lost {e}")
            }
        });
        Ok(Self {
            db,
            namespace: mode.name().into(),
            session: uid(),
            cycle: uid(),
            revision: String::new(),
        })
    }
    pub async fn start(&self) -> Result<()> {
        ensure!(
            self.db
                .query_one("SELECT pg_try_advisory_lock(103880144)", &[])
                .await?
                .get::<_, bool>(0),
            "another trading process owns this database"
        );
        self.db
            .execute(
                "INSERT INTO bot_sessions(id,mode,version) VALUES($1,$2,$3)",
                &[&self.session, &self.namespace, &env!("CARGO_PKG_VERSION")],
            )
            .await?;
        Ok(())
    }
    pub async fn config(&mut self, c: &Config) -> Result<()> {
        let j = json!(c);
        self.revision = format!("{:x}", Sha256::digest(j.to_string()));
        self.db
            .execute(
                "INSERT INTO config_revisions(id,body) VALUES($1,$2) ON CONFLICT DO NOTHING",
                &[&self.revision, &j],
            )
            .await?;
        Ok(())
    }
    pub async fn halted(&self) -> Result<Option<String>> {
        let row = self
            .db
            .query_one(
                "SELECT halted,reason FROM controls WHERE mode=$1",
                &[&self.namespace],
            )
            .await?;
        Ok(row.get::<_, bool>(0).then(|| row.get(1)))
    }
    pub async fn halt(&self, why: &str) -> Result<()> {
        self.db
            .execute(
                "UPDATE controls SET halted=$2,reason=$3,updated=now() WHERE mode=$1",
                &[&self.namespace, &!why.is_empty(), &why],
            )
            .await?;
        self.log("risk", "", json!({"control":why})).await
    }
    pub async fn load(&self) -> Result<State> {
        let row = self
            .db
            .query_opt("SELECT body FROM state WHERE mode=$1", &[&self.namespace])
            .await?;
        Ok(match row {
            Some(r) => serde_json::from_value(r.get(0))?,
            None => State::default(),
        })
    }
    pub async fn log(&self, kind: &str, t: &str, data: Value) -> Result<()> {
        self.db
            .execute(
                "INSERT INTO journal(mode,cycle,ticker,kind,data) VALUES($1,$2,$3,$4,$5)",
                &[&self.namespace, &self.cycle, &t, &kind, &data],
            )
            .await?;
        Ok(())
    }
    pub async fn save(&self, state: &State, events: &[Event]) -> Result<()> {
        // One statement atomically records both the state transition and its causes.
        self.db.execute("WITH saved AS (INSERT INTO state(mode,body) VALUES($1,$2) ON CONFLICT(mode) DO UPDATE SET body=excluded.body,updated=now()) INSERT INTO journal(mode,cycle,ticker,kind,data) SELECT $1,$3,e->>'ticker',e->>'kind',e->'data' FROM jsonb_array_elements($4::jsonb) AS e",&[&self.namespace,&json!(state),&self.cycle,&json!(events)]).await?;
        Ok(())
    }
    pub async fn decision(
        &self,
        c: &Cycle,
        plan: &crate::optimizer::Plan,
        context: Value,
    ) -> Result<()> {
        self.db.execute("INSERT INTO evaluation_cycles(id,session_id,config_id,inputs,plan,context) VALUES($1,$2,$3,$4,$5,$6)",&[&self.cycle,&self.session,&self.revision,&json!(c),&json!(plan),&context]).await?;
        Ok(())
    }
}
