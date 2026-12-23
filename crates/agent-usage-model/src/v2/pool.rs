//! Adding up what several products left over, when some of them draw on one allowance.
//!
//! A pool the provider identifies is counted once, whichever product measured it last. Where an
//! overlap is only suspected, the product is left out and the total says it is incomplete:
//! better no total than one that counts the same allowance twice.

use super::select::{PeekResultV1, WindowView};
use super::{words, PoolBasis};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

words! {
    /// Whether the meters are all there is.
    PoolCoverage { Complete = "complete", Incomplete = "incomplete" }
}

/// One allowance: a verified pool's, or one product's own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolMeter {
    /// The pool it belongs to; `None`: the product's own.
    pub pool: Option<String>,
    /// The products that draw on it, sorted.
    pub products: Vec<String>,
    pub view: WindowView,
}

/// Every allowance once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolTotals {
    pub meters: Vec<PoolMeter>,
    pub coverage: PoolCoverage,
    /// The products left out because their overlap is not proven, sorted.
    pub excluded: Vec<String>,
}

impl PoolTotals {
    /// The totals as JSON.
    pub fn to_value(&self) -> Value {
        let meters = self.meters.iter().map(|m| {
            let mut o = Map::new();
            if let Some(p) = &m.pool {
                o.insert("pool".into(), json!(p));
            }
            o.insert("products".into(), json!(m.products));
            o.insert("window".into(), m.view.to_value());
            Value::Object(o)
        });
        json!({
            "resultVersion": super::RESULT_VERSION,
            "meters": meters.collect::<Vec<_>>(),
            "coverage": self.coverage.as_str(),
            "excluded": self.excluded,
        })
    }
}

/// The allowances behind `results` (one per seat and product), each counted once.
pub fn combine_pools(results: &[PeekResultV1]) -> PoolTotals {
    // a pool's meter, or a seat's and product's: the text keeps the order stable
    type Key = (Option<String>, String, String);
    let mut found: BTreeMap<Key, PoolMeter> = BTreeMap::new();
    let mut excluded = Vec::new();
    for r in results {
        let pool = match &r.pool {
            Some(p) if p.basis == PoolBasis::Suspected => {
                excluded.push(r.product.clone());
                continue;
            }
            Some(p) => Some(p.id.clone()),
            None => None,
        };
        let owner = match (&pool, &r.seat_key) {
            (Some(_), _) => String::new(),
            (None, seat) => format!(
                "{}\0{}",
                seat.as_ref().map_or("", |s| s.as_str()),
                r.product
            ),
        };
        for view in r.snapshot.iter().flat_map(|s| &s.windows) {
            let w = &view.window;
            let meter = json!([w.id, w.scope, w.cadence.to_value(), w.unit, w.currency]);
            let entry = found
                .entry((pool.clone(), owner.clone(), meter.to_string()))
                .or_insert_with(|| PoolMeter {
                    pool: pool.clone(),
                    products: Vec::new(),
                    view: view.clone(),
                });
            if !entry.products.contains(&r.product) {
                entry.products.push(r.product.clone());
                entry.products.sort();
            }
            if super::select::better(w, &entry.view.window) {
                entry.view = view.clone();
            }
        }
    }
    excluded.sort();
    excluded.dedup();
    let known = !results.is_empty() && results.iter().all(|r| r.snapshot.is_some());
    PoolTotals {
        meters: found.into_values().collect(),
        coverage: if excluded.is_empty() && known {
            PoolCoverage::Complete
        } else {
            PoolCoverage::Incomplete
        },
        excluded,
    }
}
