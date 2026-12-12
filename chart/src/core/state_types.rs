//! Port of raze-charts `src/core/stateTypes.ts`.
//!
//! Persistence contracts (AD-10). Each store serialises its own StateSlice;
//! W3-16 owns the registry, schema, migration pipeline, save_load_adapter and
//! URL codec that compose slices into a layout snapshot. Broker/trading state is
//! deliberately excluded from snapshots and must never be registered as a slice.
//!
//! Producers: StudyStore (`studies`, W3-06), ShapeStore (`drawings`, W3-14),
//! the viewport store (`viewport`/`chart`, W2-02). Consumer: the W3-16 registry.
//!
//! A JSON value is a [`serde_json::Value`]; the payload types the stores save
//! (`StoredShape`, …) derive serde, so a layout is written and read with
//! `serde_json`.

use serde::{Deserialize, Serialize};

use crate::core::ids::IdAllocator;
use crate::drawings::types::string_enum;

/// A JSON value: what a slice may emit and what a snapshot stores.
pub type JsonValue = serde_json::Value;
pub type JsonArray = Vec<serde_json::Value>;
pub type JsonObject = serde_json::Map<String, serde_json::Value>;

/// One validation problem, addressed by a JSON-pointer-like path (`/drawings/3/points/0/time`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateIssue {
    pub path: String,
    pub message: String,
    /// Stable machine-readable code, for example `type`, `range`, `unknown-kind`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

string_enum! {
    /// Why a slice is being applied. `setState` is the diffing path that must not refetch bars.
    StateApplyReason {
        Load = "load",
        SetState = "setState",
        Undo = "undo",
        Redo = "redo",
        Url = "url",
        Hydrate = "hydrate",
    }
}

/// Services handed to a slice while it applies a snapshot.
#[derive(Debug)]
pub struct StateApplyContext<'a> {
    pub reason: StateApplyReason,
    /// The widget's allocator: slices reserve restored ids so later allocations never collide.
    pub ids: &'a mut IdAllocator,
}

string_enum! {
    /// Why a slice reported a change (drives debounced onStateChange/autosave).
    StateChangeKind {
        Add = "add",
        Remove = "remove",
        Update = "update",
        Reorder = "reorder",
        Replace = "replace",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateSliceChange {
    pub key: String,
    pub kind: StateChangeKind,
    /// Ids of the affected entities when the change is entity-scoped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<String>>,
}

/// A change listener of [`StateSlice::subscribe`].
pub type StateSliceListener = Box<dyn Fn(&StateSliceChange)>;

/// The contract a store implements to take part in persistence. A slice owns
/// exactly one top-level snapshot key and never reads or writes another slice's
/// payload; cross-slice links (a drawing owned by a study pane) are expressed by id.
pub trait StateSlice {
    /// Snapshot key (`drawings`, `studies`, `viewport` ...): lowercase, `[a-z][a-z0-9_]*`.
    fn key(&self) -> &str;
    /// Payload schema version; a positive integer bumped on breaking payload changes.
    fn version(&self) -> u32;
    /// True when applying this slice requires reloading bars (symbol/interval).
    /// setState() skips the data reload when every changed slice reports false.
    fn requires_data_reload(&self) -> bool;
    /// Serialise the live state. Derived data (study values, screen geometry) is never included.
    fn save(&self) -> JsonValue;
    /// Validate an untrusted payload without applying it. An empty list means valid.
    fn validate(&self, payload: &JsonValue) -> Vec<StateIssue>;
    /// Replace the live state with a validated payload.
    fn apply(&mut self, payload: JsonValue, context: StateApplyContext<'_>) -> Result<(), String>;
    /// Whether [`migrate`](StateSlice::migrate) is implemented (the
    /// TypeScript's optional method). Required once `version` exceeds 1.
    fn has_migrate(&self) -> bool {
        false
    }
    /// Upgrade a payload written by an older `version`.
    fn migrate(&self, payload: JsonValue, from_version: u32) -> Result<JsonValue, String> {
        let _ = payload;
        Err(format!("[raze-charts] state slice \"{}\" cannot migrate version {from_version}", self.key()))
    }
    /// Subscribe to changes; returns an unsubscribe function, or `None` when
    /// the slice does not report changes (the optional method).
    fn subscribe(&mut self, listener: StateSliceListener) -> Option<Box<dyn FnOnce()>> {
        let _ = listener;
        None
    }
}

/// A persisted slice payload with its schema version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VersionedSlicePayload<T = JsonValue> {
    pub version: u32,
    pub data: T,
}

/// `/^[a-z][a-z0-9_]*$/`.
fn is_slice_key(key: &str) -> bool {
    let mut chars = key.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Keys a slice may never claim: trading state is host-owned (AD-10) and `version` is the envelope's.
pub const RESERVED_SLICE_KEYS: &[&str] = &["trading", "version", "meta"];

/// Validate a slice definition and return it unchanged. Fails with a message
/// that names the slice and the broken field, so a malformed slice fails at
/// registration instead of producing an unreadable snapshot later.
pub fn define_state_slice<S: StateSlice>(slice: S) -> Result<S, String> {
    let issues = state_slice_issues(&slice);
    if !issues.is_empty() {
        return Err(format!("[raze-charts] invalid state slice \"{}\": {}", slice.key(), issues.join("; ")));
    }
    Ok(slice)
}

/// Structural problems with a slice definition (empty when valid). The
/// methods the TypeScript checked for are required by the trait.
pub fn state_slice_issues(slice: &dyn StateSlice) -> Vec<String> {
    let mut issues = Vec::new();
    let key = slice.key();
    if !is_slice_key(key) {
        issues.push("key must match [a-z][a-z0-9_]*".to_string());
    } else if RESERVED_SLICE_KEYS.contains(&key) {
        issues.push(format!("key \"{key}\" is reserved ({})", RESERVED_SLICE_KEYS.join(", ")));
    }
    let version = slice.version();
    if version < 1 {
        issues.push("version must be a positive integer".to_string());
    } else if version > 1 && !slice.has_migrate() {
        issues.push(format!("version {version} needs migrate() to upgrade older payloads"));
    }
    issues
}

/// Report the first non-JSON value in `value` as a StateIssue path, or `None`
/// when the value round-trips through JSON unchanged. A [`serde_json::Value`]
/// can only hold JSON (finite numbers, plain objects, arrays, strings,
/// booleans, null), so this walks it and finds nothing; it is kept for the
/// paths a validator reports in the same format.
pub fn find_non_json_value(value: &JsonValue, path: &str) -> Option<StateIssue> {
    match value {
        JsonValue::Null | JsonValue::Bool(_) | JsonValue::String(_) => None,
        JsonValue::Number(n) => match n.as_f64() {
            Some(v) if v.is_finite() => None,
            _ => Some(StateIssue {
                path: if path.is_empty() { "/".to_string() } else { path.to_string() },
                message: format!("{n} is not a finite number"),
                code: Some("type".to_string()),
            }),
        },
        JsonValue::Array(items) => {
            items.iter().enumerate().find_map(|(i, item)| find_non_json_value(item, &format!("{path}/{i}")))
        }
        JsonValue::Object(map) => map
            .iter()
            .find_map(|(key, child)| find_non_json_value(child, &format!("{path}/{}", escape_pointer(key)))),
    }
}

fn escape_pointer(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct Slice {
        key: &'static str,
        version: u32,
        migrates: bool,
    }

    impl StateSlice for Slice {
        fn key(&self) -> &str {
            self.key
        }
        fn version(&self) -> u32 {
            self.version
        }
        fn requires_data_reload(&self) -> bool {
            false
        }
        fn save(&self) -> JsonValue {
            JsonValue::Null
        }
        fn validate(&self, _payload: &JsonValue) -> Vec<StateIssue> {
            Vec::new()
        }
        fn apply(&mut self, _payload: JsonValue, _context: StateApplyContext<'_>) -> Result<(), String> {
            Ok(())
        }
        fn has_migrate(&self) -> bool {
            self.migrates
        }
    }

    #[test]
    fn slices_are_checked_at_definition() {
        assert!(define_state_slice(Slice { key: "drawings", version: 1, migrates: false }).is_ok());
        let bad = define_state_slice(Slice { key: "Drawings", version: 0, migrates: false }).unwrap_err();
        assert!(bad.contains("key must match") && bad.contains("version must be a positive integer"), "{bad}");
        let reserved = define_state_slice(Slice { key: "trading", version: 1, migrates: false }).unwrap_err();
        assert!(reserved.contains("is reserved (trading, version, meta)"));
        let unmigrated = define_state_slice(Slice { key: "studies", version: 2, migrates: false }).unwrap_err();
        assert!(unmigrated.contains("version 2 needs migrate()"));
        assert!(define_state_slice(Slice { key: "studies", version: 2, migrates: true }).is_ok());
    }

    #[test]
    fn json_values_are_json_and_paths_escape() {
        let v = serde_json::json!({ "a/b": [1, { "c~d": 2.5 }] });
        assert_eq!(find_non_json_value(&v, ""), None);
        assert_eq!(escape_pointer("a/b~c"), "a~1b~0c");
        let payload = VersionedSlicePayload { version: 1, data: serde_json::json!([1]) };
        assert_eq!(serde_json::to_string(&payload).unwrap(), r#"{"version":1,"data":[1]}"#);
    }
}
