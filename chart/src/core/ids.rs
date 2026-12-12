//! Port of raze-charts `src/core/ids.ts`.
//!
//! Per-instance id allocation (AD-10). Each widget owns one [`IdAllocator`]
//! on its ChartContext, so identical operation sequences on two widgets
//! produce identical ids regardless of page-wide creation order. Stores adopt
//! it in wave 1B (StudyStore: W1B-15, ShapeStore/TradingStore: W1B-20); the
//! `raze.idFactory` option (W2-15) injects a host factory.
//!
//! Ids keep the historical `<label>_<n>` shape (`shape_3`, `study_ema_2`,
//! `order_5`), so snapshots saved before adoption still reserve correctly.

use std::collections::HashMap;
use std::rc::Rc;

/// Id families. Every namespace owns an independent counter; labels inside
/// one namespace share it (for example `study_ema_1`, `study_rsi_2`),
/// matching the historical module-level counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdNamespace {
    Shape,
    Study,
    Trading,
    Compare,
    Alert,
    Pane,
}

impl IdNamespace {
    /// The namespace as the TypeScript writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            IdNamespace::Shape => "shape",
            IdNamespace::Study => "study",
            IdNamespace::Trading => "trading",
            IdNamespace::Compare => "compare",
            IdNamespace::Alert => "alert",
            IdNamespace::Pane => "pane",
        }
    }

    /// The namespace named `value`. An unknown name is the TypeScript's
    /// `unknown id namespace` TypeError (the enum makes it unrepresentable
    /// everywhere else).
    pub fn parse(value: &str) -> Result<IdNamespace, String> {
        ID_NAMESPACES.iter().copied().find(|namespace| namespace.as_str() == value).ok_or_else(|| {
            let supported: Vec<&str> = ID_NAMESPACES.iter().map(|namespace| namespace.as_str()).collect();
            format!(
                "[raze-charts] unknown id namespace \"{value}\". Supported namespaces: {}",
                supported.join(", ")
            )
        })
    }
}

impl std::fmt::Display for IdNamespace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Every namespace an allocator accepts.
pub const ID_NAMESPACES: &[IdNamespace] = &[
    IdNamespace::Shape,
    IdNamespace::Study,
    IdNamespace::Trading,
    IdNamespace::Compare,
    IdNamespace::Alert,
    IdNamespace::Pane,
];

/// Arguments given to a host id factory for one allocation (read-only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdRequest {
    pub namespace: IdNamespace,
    /// Human-readable stem, for example `shape` or `study_ema`.
    pub label: String,
    /// 1-based sequence number the default factory would use.
    pub sequence: u64,
}

/// Host-supplied id generator (the future `raze.idFactory`). Must return a
/// non-empty string.
pub type IdFactory = Rc<dyn Fn(&IdRequest) -> String>;

#[derive(Default)]
pub struct IdAllocatorOptions {
    /// Replaces the default `<label>_<sequence>` format.
    pub factory: Option<IdFactory>,
    /// Upper bound on retries when candidates are taken: a positive safe
    /// integer. Defaults to 10,000.
    pub max_attempts: Option<u64>,
}

#[derive(Default)]
pub struct NextIdOptions<'a> {
    /// Stem used by the default format. Defaults to the namespace.
    pub label: Option<&'a str>,
    /// Returns true when a candidate collides with a live entity (retry with
    /// the next sequence).
    pub is_taken: Option<&'a dyn Fn(&str) -> bool>,
}

/// `Number.MAX_SAFE_INTEGER`: the largest sequence the TypeScript counted.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

/// Lowercase slug for a free-form label such as a study name
/// (`Bollinger Bands` -> `bollinger_bands`). Every run of characters outside
/// `[a-z0-9]` becomes one `_`, edges included, exactly like the historical
/// StudyStore ids (`MACD (12, 26)` -> `macd_12_26_`), so adopting the
/// allocator never changes the id a given name produces. Only a name with no
/// characters at all falls back to `item`, because an allocator label cannot
/// be empty.
pub fn id_slug(value: &str) -> String {
    let lower = value.to_lowercase();
    let mut out = String::with_capacity(lower.len());
    let mut in_run = false;
    for c in lower.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
            in_run = false;
        } else if !in_run {
            out.push('_');
            in_run = true;
        }
    }
    if out.is_empty() {
        "item".to_string()
    } else {
        out
    }
}

/// Deterministic, per-instance id source. Not a UUID generator: ids are
/// stable across runs for the same operation sequence, which hydration,
/// collaboration and golden tests rely on.
#[derive(Clone)]
pub struct IdAllocator {
    counters: HashMap<IdNamespace, u64>,
    factory: Option<IdFactory>,
    max_attempts: u64,
}

impl std::fmt::Debug for IdAllocator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdAllocator")
            .field("counters", &self.counters)
            .field("factory", &self.factory.is_some())
            .field("max_attempts", &self.max_attempts)
            .finish()
    }
}

impl Default for IdAllocator {
    fn default() -> IdAllocator {
        IdAllocator::new()
    }
}

impl IdAllocator {
    /// An allocator with the default `<label>_<sequence>` format and 10,000
    /// attempts.
    pub fn new() -> IdAllocator {
        IdAllocator { counters: HashMap::new(), factory: None, max_attempts: 10_000 }
    }

    /// The TypeScript constructor: a host factory and/or a retry bound. A
    /// `max_attempts` outside `1..=Number.MAX_SAFE_INTEGER` is the RangeError.
    pub fn with_options(options: IdAllocatorOptions) -> Result<IdAllocator, String> {
        let max_attempts = options.max_attempts.unwrap_or(10_000);
        if !(1..=MAX_SAFE_INTEGER).contains(&max_attempts) {
            return Err(format!(
                "[raze-charts] IdAllocator maxAttempts must be a positive integer (got {max_attempts}); omit it for the default of 10000"
            ));
        }
        Ok(IdAllocator { counters: HashMap::new(), factory: options.factory, max_attempts })
    }

    /// Allocate the next free id in `namespace`.
    pub fn next(&mut self, namespace: IdNamespace, options: NextIdOptions<'_>) -> Result<String, String> {
        let label = options.label.unwrap_or(namespace.as_str());
        // `/^\S+$/`: non-empty, without whitespace.
        if label.is_empty() || label.chars().any(char::is_whitespace) {
            return Err(format!(
                "[raze-charts] id label \"{label}\" must be non-empty without whitespace; use idSlug()"
            ));
        }
        for _ in 0..self.max_attempts {
            let sequence = self.peek(namespace) + 1;
            self.counters.insert(namespace, sequence);
            let id = match &self.factory {
                Some(factory) => factory(&IdRequest { namespace, label: label.to_string(), sequence }),
                None => format!("{label}_{sequence}"),
            };
            if id.is_empty() {
                return Err(format!(
                    "[raze-charts] the id factory must return a non-empty string (namespace \"{namespace}\")"
                ));
            }
            if !options.is_taken.is_some_and(|is_taken| is_taken(&id)) {
                return Ok(id);
            }
        }
        Err(format!(
            "[raze-charts] no free \"{namespace}\" id after {} attempts; the id factory must return distinct ids per sequence",
            self.max_attempts
        ))
    }

    /// Record an id that entered the store from outside (load(), undo, a host
    /// supplied id) so later allocations never reuse its sequence. Ids
    /// without a trailing `_<n>` are accepted and leave the counter alone.
    pub fn reserve(&mut self, namespace: IdNamespace, id: &str) {
        let Some(value) = trailing_sequence(id) else { return };
        if value > self.peek(namespace) {
            self.counters.insert(namespace, value);
        }
    }

    /// Current sequence for a namespace (0 before the first allocation).
    pub fn peek(&self, namespace: IdNamespace) -> u64 {
        self.counters.get(&namespace).copied().unwrap_or(0)
    }

    /// Forget every counter (tests and full state replacement only).
    pub fn reset(&mut self) {
        self.counters.clear();
    }
}

/// `Number(/_(\d+)$/.exec(id)?.[1])` when it is a safe integer.
fn trailing_sequence(id: &str) -> Option<u64> {
    let digits = id.len() - id.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    if digits == 0 || !id[..id.len() - digits].ends_with('_') {
        return None;
    }
    let text = &id[id.len() - digits..];
    // Longer than 16 digits is past 2^53 (or a long run of leading zeros,
    // which Number() would still read; strip them first).
    let trimmed = text.trim_start_matches('0');
    if trimmed.len() > 16 {
        return None;
    }
    let value: u64 = if trimmed.is_empty() { 0 } else { trimmed.parse().ok()? };
    (value <= MAX_SAFE_INTEGER).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashSet;


    fn next(a: &mut IdAllocator, namespace: IdNamespace) -> String {
        a.next(namespace, NextIdOptions::default()).unwrap()
    }

    fn labelled(a: &mut IdAllocator, namespace: IdNamespace, label: &str) -> String {
        a.next(namespace, NextIdOptions { label: Some(label), ..Default::default() }).unwrap()
    }

    // tests/seams.mjs, "IdAllocator".
    #[test]
    fn seams_id_allocator() {
        let mut a = IdAllocator::new();
        let mut b = IdAllocator::new();
        assert!(next(&mut a, IdNamespace::Shape) == "shape_1" && next(&mut a, IdNamespace::Shape) == "shape_2", "ids keep the historical <label>_<n> shape");
        assert_eq!(next(&mut b, IdNamespace::Shape), "shape_1", "allocators are per instance, so creation order elsewhere never shifts ids");
        let label = format!("study_{}", id_slug("Bollinger Bands"));
        assert_eq!(labelled(&mut a, IdNamespace::Study, &label), "study_bollinger_bands_1", "labels share their namespace counter");
        assert_eq!(labelled(&mut a, IdNamespace::Study, "study_ema"), "study_ema_2", "study ids share one sequence across names, as before");
        a.reserve(IdNamespace::Shape, "shape_40");
        assert_eq!(next(&mut a, IdNamespace::Shape), "shape_41", "reserve() moves the counter past restored ids");
        a.reserve(IdNamespace::Shape, "custom-id");
        a.reserve(IdNamespace::Shape, "shape_3");
        assert_eq!(a.peek(IdNamespace::Shape), 41, "reserve() ignores ids without a larger trailing sequence");
        let taken: HashSet<&str> = ["order_1", "order_2"].into_iter().collect();
        let is_taken = |id: &str| taken.contains(id);
        assert_eq!(
            b.next(IdNamespace::Trading, NextIdOptions { label: Some("order"), is_taken: Some(&is_taken) }).unwrap(),
            "order_3",
            "isTaken skips ids that are already live"
        );
        let calls: Rc<RefCell<Vec<IdRequest>>> = Rc::default();
        let seen = calls.clone();
        let mut custom = IdAllocator::with_options(IdAllocatorOptions {
            factory: Some(Rc::new(move |request: &IdRequest| {
                seen.borrow_mut().push(request.clone());
                format!("{}:{}", request.namespace, request.sequence)
            })),
            max_attempts: None,
        })
        .unwrap();
        assert!(next(&mut custom, IdNamespace::Compare) == "compare:1" && calls.borrow()[0].label == "compare", "a host factory receives the request");
        let empty = IdAllocator::with_options(IdAllocatorOptions { factory: Some(Rc::new(|_: &IdRequest| String::new())), max_attempts: None });
        assert!(empty.unwrap().next(IdNamespace::Shape, NextIdOptions::default()).unwrap_err().contains("non-empty string"), "an empty factory id is rejected");
        let mut same = IdAllocator::with_options(IdAllocatorOptions {
            factory: Some(Rc::new(|_: &IdRequest| "same".to_string())),
            max_attempts: Some(3),
        })
        .unwrap();
        let always = |_: &str| true;
        let error = same.next(IdNamespace::Shape, NextIdOptions { label: None, is_taken: Some(&always) }).unwrap_err();
        assert!(error.contains("after 3 attempts"), "allocation gives up with guidance instead of looping forever");
        assert!(IdNamespace::parse("widgets").unwrap_err().contains("Supported namespaces: shape"), "unknown namespaces are rejected with the supported list");
        let error = a.next(IdNamespace::Shape, NextIdOptions { label: Some("has space"), ..Default::default() }).unwrap_err();
        assert!(error.contains("whitespace"), "labels with whitespace are rejected");
        assert!(IdAllocator::with_options(IdAllocatorOptions { factory: None, max_attempts: Some(0) }).unwrap_err().contains("positive integer"), "maxAttempts must be positive");
        a.reset();
        assert_eq!(next(&mut a, IdNamespace::Shape), "shape_1", "reset() forgets every counter");
        assert!(ID_NAMESPACES.contains(&IdNamespace::Trading), "namespaces are a fixed list");
        assert!(id_slug("") == "item" && id_slug("MACD (12, 26)") == "macd_12_26_", "idSlug normalises free-form names exactly like historical study ids");
    }

    // tests/stores-contract.mjs, "IdAllocator follow-ups (W1A-06)".
    #[test]
    fn stores_contract_id_allocator() {
        for bad in [0, 1 << 60] {
            let error = IdAllocator::with_options(IdAllocatorOptions { factory: None, max_attempts: Some(bad) }).unwrap_err();
            assert!(error.contains("positive integer"), "IdAllocator rejects maxAttempts {bad}");
        }
        let mut one = IdAllocator::with_options(IdAllocatorOptions { factory: None, max_attempts: Some(1) }).unwrap();
        assert_eq!(next(&mut one, IdNamespace::Shape), "shape_1", "maxAttempts 1 is a valid bound");
        // `name.toLowerCase().replace(/[^a-z0-9]+/g, "_")`, written out.
        let historical = |name: &str| -> String {
            let mut out = String::new();
            for c in name.to_lowercase().chars() {
                if c.is_ascii_lowercase() || c.is_ascii_digit() {
                    out.push(c);
                } else if !out.ends_with('_') || out.is_empty() {
                    out.push('_');
                }
            }
            out
        };
        for name in ["EMA", "Bollinger Bands", "MACD (12, 26)", "  padded  ", "_private_", "Volume Weighted (VWAP)", "ÄÖ Ü"] {
            assert_eq!(id_slug(name), historical(name), "idSlug produces exactly the historical StudyStore slug, edge underscores included");
        }
        assert_eq!(id_slug("MACD (12, 26)"), "macd_12_26_");
        assert_eq!(id_slug("  padded  "), "_padded_");
        assert_eq!(id_slug("_private_"), "_private_");
        assert_eq!(id_slug("ÄÖ Ü"), "_");
        assert_eq!(id_slug(""), "item", "an empty name still yields a usable label");
    }
}
