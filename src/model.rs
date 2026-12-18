use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
pub const ONE: i64 = 10_000;
pub const USD: i64 = 1_000_000;
pub type Map<T> = BTreeMap<String, T>;

pub fn fixed(s: &str, n: usize) -> Result<i64> {
    let raw = s.strip_prefix('-').unwrap_or(s);
    let (a, b) = raw.split_once('.').unwrap_or((raw, ""));
    ensure!(
        !a.is_empty()
            && a.len() <= 10
            && b.len() <= n
            && a.bytes().chain(b.bytes()).all(|b| b.is_ascii_digit()),
        "invalid fixed point number {s}"
    );
    let u = format!("{a}{b:0<n$}").parse::<i64>()?;
    Ok(if s.starts_with('-') { -u } else { u })
}
pub fn num(v: &serde_json::Value, n: usize) -> Result<i64> {
    fixed(v.as_str().context("expected fixed-point string")?, n)
}
pub fn price(p: i64) -> String {
    format!("{}.{:04}", p / ONE, p % ONE)
}
pub fn count(q: i64) -> String {
    format!("{}.{:02}", q / 100, q % 100)
}
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Paper,
    Live,
}
impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Paper => "paper",
        }
    }
}
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Copy)]
#[allow(clippy::upper_case_acronyms)]
pub enum Outcome {
    YES,
    NO,
}
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Copy)]
#[serde(rename_all = "snake_case")]
pub enum Policy {
    Never,
    AtCost,
    MinimumPrice,
}
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub bot: Bot,
    pub portfolio: Portfolio,
    pub strategy: Strategy,
    #[serde(default)]
    pub markets: Vec<Market>,
}
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Bot {
    pub mode: Mode,
    pub evaluation_interval_seconds: u64,
}
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Portfolio {
    pub max_capital_usd: String,
}
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Strategy {
    pub minimum_projected_reward_usd: String,
    pub max_price_levels_per_market: usize,
    #[serde(default)]
    pub improvement_bps: u32,
}
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Market {
    pub ticker: String,
    pub enabled: bool,
    pub outcome: Outcome,
    pub max_buy_price: String,
    pub max_capital_usd: String,
    pub sell_policy: Policy,
    pub min_sell_price: Option<String>,
}
impl Config {
    pub fn read(path: &str) -> Result<Self> {
        let s = std::fs::read_to_string(path)?;
        let c: Config = toml::from_str(&s)
            .map_err(|_| anyhow::anyhow!("invalid TOML or unrecognized fields"))?;
        let mut seen = BTreeSet::new();
        ensure!(
            (1..=120).contains(&c.bot.evaluation_interval_seconds),
            "invalid interval"
        );
        ensure!(
            c.markets.len() <= 10
                && (1..=10).contains(&c.strategy.max_price_levels_per_market)
                && c.strategy.improvement_bps <= 10000,
            "invalid strategy bounds"
        );
        ensure!(
            fixed(&c.strategy.minimum_projected_reward_usd, 6)? >= USD,
            "minimum payout below $1"
        );
        ensure!(
            (1..=1_000_000 * USD).contains(&fixed(&c.portfolio.max_capital_usd, 6)?),
            "invalid portfolio cap"
        );
        for m in &c.markets {
            ensure!(
                seen.insert(&m.ticker)
                    && (1..=128).contains(&m.ticker.len())
                    && m.ticker
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
                "invalid or duplicate ticker"
            );
            ensure!(
                (1..=1_000_000 * USD).contains(&fixed(&m.max_capital_usd, 6)?)
                    && (1..ONE).contains(&fixed(&m.max_buy_price, 4)?),
                "invalid price or market cap"
            );
            ensure!(
                m.min_sell_price.is_some() == (m.sell_policy == Policy::MinimumPrice),
                "minimum price policy and field must match"
            );
            if let Some(p) = &m.min_sell_price {
                ensure!((1..ONE).contains(&fixed(p, 4)?), "invalid sale minimum")
            }
        }
        Ok(c)
    }
    pub fn cap(&self) -> i64 {
        fixed(&self.portfolio.max_capital_usd, 6).unwrap()
    }
    pub fn required(&self) -> i64 {
        self.cap().min(
            self.markets
                .iter()
                .filter(|m| m.enabled)
                .map(Market::cap)
                .sum(),
        )
    }
}
impl Market {
    pub fn cap(&self) -> i64 {
        fixed(&self.max_capital_usd, 6).unwrap()
    }
    pub fn max(&self) -> i64 {
        fixed(&self.max_buy_price, 4).unwrap()
    }
    pub fn min(&self) -> i64 {
        self.min_sell_price
            .as_deref()
            .map(|p| fixed(p, 4).unwrap())
            .unwrap_or(1)
    }
}
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Quote {
    pub sell: bool,
    pub px: i64,
    pub qty: i64,
}
impl Quote {
    pub fn wire(&self, o: Outcome) -> (&'static str, i64) {
        let ask = self.sell ^ (o == Outcome::NO);
        (
            if ask { "ask" } else { "bid" },
            if o == Outcome::YES {
                self.px
            } else {
                ONE - self.px
            },
        )
    }
    pub fn cost(&self) -> i64 {
        if self.sell { 0 } else { self.px * self.qty }
    }
}
#[derive(Serialize, Deserialize, Debug, Default, Clone)]
pub struct Book {
    pub yes: BTreeMap<i64, i64>,
    pub no: BTreeMap<i64, i64>,
}
impl Book {
    pub fn side(&self, no: bool) -> &BTreeMap<i64, i64> {
        if no { &self.no } else { &self.yes }
    }
    pub fn delta(&mut self, no: bool, p: i64, d: i64) -> Result<()> {
        ensure!((1..ONE).contains(&p), "invalid book price");
        let map = if no { &mut self.no } else { &mut self.yes };
        let q = map.get(&p).copied().unwrap_or(0) + d;
        ensure!(q >= 0, "negative depth");
        if q == 0 {
            map.remove(&p);
        } else {
            map.insert(p, q);
        }
        Ok(())
    }
}
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Lot {
    pub id: String,
    pub px: i64,
    pub qty: i64,
}
#[derive(Serialize, Deserialize, Debug, Default, Clone)]
pub struct Inventory {
    pub outcome: Option<Outcome>,
    pub lots: Vec<Lot>,
    pub realized: i64,
    pub fees: i64,
}
impl Inventory {
    pub fn qty(&self) -> i64 {
        self.lots.iter().map(|l| l.qty).sum()
    }
    pub fn cost(&self) -> i64 {
        self.lots.iter().map(|l| l.px * l.qty).sum()
    }
    pub fn apply(&mut self, id: String, o: Outcome, q: &Quote, fee: i64) -> Result<Vec<Lot>> {
        ensure!(
            q.qty > 0 && (0..=ONE).contains(&q.px) && (self.qty() == 0 || self.outcome == Some(o)),
            "incompatible fill"
        );
        let mut used = vec![];
        if !q.sell {
            self.lots.push(Lot {
                id,
                px: q.px,
                qty: q.qty,
            });
        } else {
            ensure!(self.qty() >= q.qty, "unexplained sale");
            let mut left = q.qty;
            for lot in &mut self.lots {
                let n = lot.qty.min(left);
                self.realized += (q.px - lot.px) * n;
                used.push(Lot {
                    qty: n,
                    ..lot.clone()
                });
                lot.qty -= n;
                left -= n;
                if left == 0 {
                    break;
                }
            }
            self.lots.retain(|l| l.qty > 0);
        }
        self.outcome = Some(o);
        self.fees += fee;
        Ok(used)
    }
    // Every sell must cover the prefix it could encounter if cheaper sells fill
    // first or get cancelled. Higher-priced sells cannot jump a resting cheaper ask.
    pub fn safe_sales(&self, quotes: &[Quote], floor: i64) -> bool {
        let mut asks: Vec<_> = quotes.iter().filter(|q| q.sell).collect();
        asks.sort_by_key(|q| q.px);
        let mut end = 0;
        for q in asks {
            end += q.qty;
            if end > self.qty() || q.px < floor {
                return false;
            }
            let mut n = 0;
            for lot in &self.lots {
                if lot.px > q.px {
                    return false;
                }
                n += lot.qty;
                if n >= end {
                    break;
                }
            }
        }
        true
    }
}
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Program {
    pub id: String,
    pub start: i64,
    pub end: i64,
    pub pool: i64,
    pub target: i64,
    pub discount: i64,
    pub cap: Option<i64>,
    pub accrued: f64,
}
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Input {
    pub market: Market,
    pub book: Book,
    pub programs: Vec<Program>,
    pub ticks: Vec<i64>,
    pub unit: i64,
    pub inventory: Inventory,
    pub current: Vec<Quote>,
    pub blocked: Option<String>,
}
// Unversioned historical inputs must regenerate the original candidate indices.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum Scoring {
    #[default]
    LegacyClipped,
    WholeLevels,
}
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Cycle {
    #[serde(default)]
    pub scoring: Scoring,
    pub at: i64,
    pub config: Config,
    pub available: i64,
    pub inputs: Vec<Input>,
}
