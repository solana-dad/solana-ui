//! **The hub frame** (`hubSubscribe` of solana.dad) and how the app applies
//! it: the reader of the hub window the engine keeps.
//!
//! The hub set is a handful of concentrated pools on wSOL/USDC and wSOL/USDT
//! (Orca Whirlpool, Raydium CLMM, Meteora DLMM) whose swap needs the accounts
//! a pool frame does not carry: tick or bin arrays, bitmap extensions, the
//! Whirlpool `Oracle`. The tape parser keeps a window of them at `processed` off
//! its account stream (`HubBook`) and publishes one frame per slot, with the
//! chain time of the last block it saw; a reader keeps the same window with
//! [`HubState`], and the RPC server's replica applies the frames with this very code,
//! so every build is also a proof of the stream.
//!
//! The rules the shape carries:
//! - `generation` is 16 hex digits (a u64 does not fit a JS number) and names
//!   the server's run; `seq` grows by one per frame within it;
//! - `snapshot` (the direct socket, and `getMarket`'s `hub` section) is the
//!   whole window at its `seq`; `delta` and `gap` apply only over `seq − 1`
//!   of the same generation;
//! - an account travels whole (`accounts`: new keys, or a change past half
//!   its bytes) or as byte runs over the previous bytes (`patches`), each with
//!   the SHA-256 prefix of the bytes after; `absent` are the absences the
//!   server knows (accounts seen closed, the `Oracle` of a Whirlpool with a
//!   static fee); `dropped` are keys no longer held;
//! - `gap`: the server's account stream broke. `toSlot` is `null` while it
//!   is down (stop quoting the hub legs), then the same `fromSlot` comes
//!   closed. Nothing is thrown away: an account whose slot is at most
//!   `toSlot` may have missed a write until it is written again, and a
//!   snapshot says since which slot the stream has been continuous
//!   (`continuousSince`);
//! - `pools` comes with the snapshot and whenever the window moves.

use std::collections::HashMap;
use std::sync::Arc;

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use dad_frame::Atoms;

/// The notification method of `hubSubscribe`.
pub const HUB_NOTIFICATION: &str = "hubNotification";

/// What a frame is.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum HubKind {
    /// The changes of one slot over the previous `seq`.
    Delta,
    /// The whole window at `seq`.
    Snapshot,
    /// The server's account stream broke (`gap.toSlot` is `null`) or came
    /// back (`gap.toSlot` set).
    Gap,
}

/// The chain time of the last block the server saw, and how old it is.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HubClock {
    pub slot: u64,
    /// `Clock.unix_timestamp` of `slot`, from its block meta.
    pub unix_timestamp: i64,
    /// `slot / 432_000`: mainnet-beta has no warm-up epochs.
    pub epoch: u64,
    /// The frame's slot minus `slot`.
    pub age_slots: u64,
}

/// A whole account.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HubAccount {
    pub pubkey: String,
    pub owner: String,
    pub lamports: Atoms,
    pub slot: u64,
    /// Base64.
    pub data: String,
    /// `sha256(data)[..8]`, 16 hex digits.
    pub hash: String,
}

/// A proven absence: the account does not exist at `slot`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HubAbsent {
    pub pubkey: String,
    pub slot: u64,
}

/// Byte runs over the bytes the reader holds from the previous `seq`: each
/// `[offset, base64]` replaces that many bytes at `offset`. The length never
/// changes through a patch; `hash` is of the bytes after.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HubPatch {
    pub pubkey: String,
    pub slot: u64,
    pub runs: Vec<(u32, String)>,
    pub hash: String,
}

/// The array indexes the window covers, both ends included.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HubWindow {
    pub from_index: i64,
    pub to_index: i64,
}

/// How many arrays a leg on the pool may name, as the server says it.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ArraysPerLeg {
    pub native: u8,
    pub swap: u8,
}

/// One pool of the set and the keys its window holds.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HubPool {
    pub pool: String,
    /// The venue's identifier, as its module names it (`OrcaWhirlpool`).
    pub venue: String,
    pub mint_a: String,
    pub mint_b: String,
    /// Every key of the window, the pool itself first.
    pub keys: Vec<String>,
    pub window: HubWindow,
    pub arrays_per_leg: ArraysPerLeg,
}

/// A hole in the server's account stream: `toSlot` is `null` while it is down.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StreamGap {
    pub from_slot: u64,
    pub to_slot: Option<u64>,
    pub reason: String,
}

impl StreamGap {
    /// The first slot the stream is continuous from after the gap,
    /// `toSlot + 1`; `None` while it is open.
    pub fn continuous_from(&self) -> Option<u64> {
        self.to_slot.map(|t| t.saturating_add(1))
    }
}

/// The `result` of a `hubNotification`, and the body of the `hub` section.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HubFrame {
    /// 16 hex digits.
    pub generation: String,
    pub seq: u64,
    /// The slot the frame is at: a delta's slot, the last slot applied for a
    /// snapshot, the head for a `gap`.
    pub slot: u64,
    pub kind: HubKind,
    /// On every `gap` frame, and on a snapshot while a gap is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<StreamGap>,
    /// On a snapshot: the slot the server's stream has been continuous since
    /// (absent while a gap is open, or when no gap closed yet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuous_since: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock: Option<HubClock>,
    #[serde(default)]
    pub accounts: Vec<HubAccount>,
    #[serde(default)]
    pub absent: Vec<HubAbsent>,
    #[serde(default)]
    pub patches: Vec<HubPatch>,
    #[serde(default)]
    pub dropped: Vec<String>,
    /// In every snapshot, and in the delta of a window that moved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pools: Option<Vec<HubPool>>,
}

/// `sha256(data)[..8]` as 16 hex digits: the `hash` of every account.
pub fn hub_hash(data: &[u8]) -> String {
    dad_frame::sha256_prefix_hex(&[data])
}

pub fn encode_data(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

pub fn decode_data(b64: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(b64).ok()
}

/// Why a frame was not applied. Nothing changed; the reader stops quoting
/// the hub legs and subscribes again for a snapshot, keeping what it holds
/// (plan §4.4, the client's step 5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HubApplyError {
    /// A delta or gap without a snapshot applied on this subscription.
    NotReady,
    /// The delta names another generation than the one held.
    Generation { held: String, got: String },
    /// A hole in `seq`.
    SeqGap { expected: u64, got: u64 },
    /// A snapshot without `pools`.
    NoPools,
    /// A `gap` frame without its `gap`.
    NoGap,
    /// A patch for a key the reader does not hold present.
    UnknownPatched(String),
    /// A run past the end of the bytes held.
    Runs(String),
    /// Base64 that does not decode.
    Base64(String),
    /// The bytes after the change do not hash to what the frame says.
    Hash(String),
}

impl std::fmt::Display for HubApplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HubApplyError::NotReady => write!(f, "delta or gap before a snapshot"),
            HubApplyError::Generation { held, got } => {
                write!(f, "generation {got} over {held}")
            }
            HubApplyError::SeqGap { expected, got } => {
                write!(f, "seq {got}, expected {expected}")
            }
            HubApplyError::NoPools => write!(f, "snapshot without pools"),
            HubApplyError::NoGap => write!(f, "gap frame without its gap"),
            HubApplyError::UnknownPatched(k) => write!(f, "patch for {k}, not held"),
            HubApplyError::Runs(k) => write!(f, "runs past the end of {k}"),
            HubApplyError::Base64(k) => write!(f, "base64 of {k}"),
            HubApplyError::Hash(k) => write!(f, "hash of {k}"),
        }
    }
}

/// What a frame did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    Snapshot,
    Delta,
    Gap,
}

/// An account as the reader holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubHeld {
    pub owner: String,
    pub lamports: u64,
    pub slot: u64,
    pub data: Vec<u8>,
}

/// One key of the window: present, or proven absent at a slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HubKey {
    Present(HubHeld),
    Absent { slot: u64 },
}

/// The reader's copy of the window: the client's, and the RPC server's replica.
///
/// A clone shares the window's accounts (a frame replaces them, never
/// writes them in place), so a copy of the state taken under a lock costs
/// its pools and not the ~1 MB of the window: the RPC server's replica renders the
/// snapshot of such a copy outside its lock.
#[derive(Clone, Debug, Default)]
pub struct HubState {
    generation: Option<String>,
    seq: u64,
    slot: u64,
    ready: bool,
    live: bool,
    gap: Option<StreamGap>,
    continuous_since: Option<u64>,
    clock: Option<HubClock>,
    keys: Arc<HashMap<String, HubKey>>,
    pools: Vec<HubPool>,
}

impl HubState {
    pub fn new() -> Self {
        Self::default()
    }

    /// A new subscription: its snapshot is awaited, and deltas do not apply
    /// until it comes. The window, the gap and the continuity stay.
    pub fn relink(&mut self) {
        self.live = false;
    }

    /// A snapshot was applied since [`HubState::new`]. Never reverts: the
    /// window stays held across subscriptions.
    pub fn ready(&self) -> bool {
        self.ready
    }

    /// A snapshot was applied on the current subscription: the window
    /// follows the server.
    pub fn live(&self) -> bool {
        self.live
    }

    /// The server's gap, while one is open.
    pub fn gap(&self) -> Option<&StreamGap> {
        self.gap.as_ref()
    }

    /// The slot the server's stream has been continuous since; `None` while
    /// a gap is open or before any gap closed.
    pub fn continuous_since(&self) -> Option<u64> {
        self.continuous_since
    }

    pub fn generation(&self) -> Option<&str> {
        self.generation.as_deref()
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn slot(&self) -> u64 {
        self.slot
    }

    pub fn clock(&self) -> Option<HubClock> {
        self.clock
    }

    pub fn pools(&self) -> &[HubPool] {
        &self.pools
    }

    pub fn key(&self, pubkey: &str) -> Option<&HubKey> {
        self.keys.get(pubkey)
    }

    /// Every key held, present or absent, by pubkey.
    pub fn keys(&self) -> impl Iterator<Item = (&String, &HubKey)> {
        self.keys.iter()
    }

    /// The window as a `snapshot` frame at the reader's `seq`: what the
    /// server's `hub` section answers from its own replica. `None` until a
    /// snapshot was applied.
    pub fn snapshot(&self) -> Option<HubFrame> {
        if !self.ready {
            return None;
        }
        let mut keys: Vec<&String> = self.keys.keys().collect();
        keys.sort();
        let mut accounts = Vec::new();
        let mut absent = Vec::new();
        for k in keys {
            match &self.keys[k] {
                HubKey::Present(h) => accounts.push(HubAccount {
                    pubkey: k.clone(),
                    owner: h.owner.clone(),
                    lamports: Atoms(h.lamports),
                    slot: h.slot,
                    data: encode_data(&h.data),
                    hash: hub_hash(&h.data),
                }),
                HubKey::Absent { slot } => absent.push(HubAbsent {
                    pubkey: k.clone(),
                    slot: *slot,
                }),
            }
        }
        Some(HubFrame {
            generation: self.generation.clone()?,
            seq: self.seq,
            slot: self.slot,
            kind: HubKind::Snapshot,
            gap: self.gap.clone(),
            continuous_since: self.continuous_since,
            clock: self.clock,
            accounts,
            absent,
            patches: Vec::new(),
            dropped: Vec::new(),
            pools: Some(self.pools.clone()),
        })
    }

    /// The keys of `pools` the reader neither holds nor has proven absent:
    /// a leg on that pool is not to be quoted (plan §4.4, step 6).
    pub fn missing(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .pools
            .iter()
            .flat_map(|p| p.keys.iter())
            .filter(|k| !self.keys.contains_key(*k))
            .cloned()
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Apply `f`. On `Err` nothing changed: the caller subscribes again
    /// ([`HubState::relink`]) and waits for its snapshot, keeping the window
    /// it holds.
    pub fn apply(&mut self, f: &HubFrame) -> Result<Applied, HubApplyError> {
        match f.kind {
            HubKind::Gap => {
                self.follows(f)?;
                let gap = f.gap.as_ref().ok_or(HubApplyError::NoGap)?;
                match gap.continuous_from() {
                    None => {
                        self.gap = Some(gap.clone());
                        self.continuous_since = None;
                    }
                    Some(from) => {
                        self.gap = None;
                        self.continuous_since =
                            Some(self.continuous_since.map_or(from, |c| c.max(from)));
                    }
                }
                if let Some(c) = f.clock {
                    self.clock = Some(c);
                }
                self.seq = f.seq;
                self.slot = f.slot;
                Ok(Applied::Gap)
            }
            HubKind::Snapshot => {
                let pools = f.pools.clone().ok_or(HubApplyError::NoPools)?;
                let mut keys = HashMap::new();
                for a in &f.accounts {
                    keys.insert(a.pubkey.clone(), HubKey::Present(held_of(a)?));
                }
                for a in &f.absent {
                    keys.insert(a.pubkey.clone(), HubKey::Absent { slot: a.slot });
                }
                self.generation = Some(f.generation.clone());
                self.seq = f.seq;
                self.slot = f.slot;
                self.clock = f.clock;
                self.keys = Arc::new(keys);
                self.pools = pools;
                self.gap = f.gap.clone();
                self.continuous_since = f.continuous_since;
                self.ready = true;
                self.live = true;
                Ok(Applied::Snapshot)
            }
            HubKind::Delta => {
                self.follows(f)?;
                // Everything is checked on a copy first: a frame that fails
                // halfway must not leave the window half applied.
                let mut keys = (*self.keys).clone();
                for a in &f.accounts {
                    keys.insert(a.pubkey.clone(), HubKey::Present(held_of(a)?));
                }
                for a in &f.absent {
                    keys.insert(a.pubkey.clone(), HubKey::Absent { slot: a.slot });
                }
                for p in &f.patches {
                    let Some(HubKey::Present(h)) = keys.get_mut(&p.pubkey) else {
                        return Err(HubApplyError::UnknownPatched(p.pubkey.clone()));
                    };
                    for (offset, b64) in &p.runs {
                        let bytes = decode_data(b64)
                            .ok_or_else(|| HubApplyError::Base64(p.pubkey.clone()))?;
                        let start = *offset as usize;
                        let end = start + bytes.len();
                        let Some(slice) = h.data.get_mut(start..end) else {
                            return Err(HubApplyError::Runs(p.pubkey.clone()));
                        };
                        slice.copy_from_slice(&bytes);
                    }
                    if hub_hash(&h.data) != p.hash {
                        return Err(HubApplyError::Hash(p.pubkey.clone()));
                    }
                    h.slot = p.slot;
                }
                for k in &f.dropped {
                    keys.remove(k);
                }
                self.keys = Arc::new(keys);
                if let Some(p) = &f.pools {
                    self.pools = p.clone();
                }
                if let Some(c) = f.clock {
                    self.clock = Some(c);
                }
                self.seq = f.seq;
                self.slot = f.slot;
                Ok(Applied::Delta)
            }
        }
    }

    /// A delta or gap applies only on a snapshot of this subscription, of
    /// the same generation, at the next `seq`.
    fn follows(&self, f: &HubFrame) -> Result<(), HubApplyError> {
        if !self.live {
            return Err(HubApplyError::NotReady);
        }
        let held = self.generation.as_deref().unwrap_or_default();
        if held != f.generation {
            return Err(HubApplyError::Generation {
                held: held.to_string(),
                got: f.generation.clone(),
            });
        }
        if f.seq != self.seq + 1 {
            return Err(HubApplyError::SeqGap {
                expected: self.seq + 1,
                got: f.seq,
            });
        }
        Ok(())
    }
}

fn held_of(a: &HubAccount) -> Result<HubHeld, HubApplyError> {
    let data = decode_data(&a.data).ok_or_else(|| HubApplyError::Base64(a.pubkey.clone()))?;
    if hub_hash(&data) != a.hash {
        return Err(HubApplyError::Hash(a.pubkey.clone()));
    }
    Ok(HubHeld {
        owner: a.owner.clone(),
        lamports: a.lamports.0,
        slot: a.slot,
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn generation_hex(g: u64) -> String {
        format!("{g:016x}")
    }

    fn account(key: &str, data: &[u8], slot: u64) -> HubAccount {
        HubAccount {
            pubkey: key.into(),
            owner: "Own".into(),
            lamports: Atoms(1_000),
            slot,
            data: encode_data(data),
            hash: hub_hash(data),
        }
    }

    fn pool(keys: &[&str]) -> HubPool {
        HubPool {
            pool: keys[0].into(),
            venue: "RaydiumClmm".into(),
            mint_a: "A".into(),
            mint_b: "B".into(),
            keys: keys.iter().map(|k| k.to_string()).collect(),
            window: HubWindow {
                from_index: -1,
                to_index: 1,
            },
            arrays_per_leg: ArraysPerLeg { native: 20, swap: 12 },
        }
    }

    fn gap_frame(seq: u64, from: u64, to: Option<u64>, reason: &str) -> HubFrame {
        HubFrame {
            gap: Some(StreamGap {
                from_slot: from,
                to_slot: to,
                reason: reason.into(),
            }),
            ..frame(HubKind::Gap, seq)
        }
    }

    fn frame(kind: HubKind, seq: u64) -> HubFrame {
        HubFrame {
            generation: generation_hex(7),
            seq,
            slot: 100 + seq,
            kind,
            gap: None,
            continuous_since: None,
            clock: None,
            accounts: vec![],
            absent: vec![],
            patches: vec![],
            dropped: vec![],
            pools: None,
        }
    }

    #[test]
    fn the_hash_is_the_sha256_prefix_in_hex() {
        assert_eq!(hub_hash(b""), "e3b0c44298fc1c14");
        assert_eq!(hub_hash(b"abc"), "ba7816bf8f01cfea");
        assert_eq!(generation_hex(0xabc), "0000000000000abc");
    }

    /// A delta before the snapshot is refused; the snapshot makes the state
    /// ready; deltas apply in `seq` order with whole accounts, patches,
    /// absences and drops; a hole in `seq`, a wrong hash or another
    /// generation leaves the state as it was; a gap frame opens and closes
    /// the server's gap and keeps the window.
    #[test]
    fn frames_apply_in_order_and_a_bad_one_changes_nothing() {
        let mut s = HubState::new();
        assert_eq!(
            s.apply(&frame(HubKind::Delta, 1)),
            Err(HubApplyError::NotReady)
        );
        let mut snap = frame(HubKind::Snapshot, 10);
        snap.accounts = vec![
            account("P", &[0u8; 64], 100),
            account("T1", &[1u8; 16], 100),
        ];
        snap.absent = vec![HubAbsent {
            pubkey: "T2".into(),
            slot: 100,
        }];
        snap.pools = Some(vec![pool(&["P", "T1", "T2", "T3"])]);
        snap.clock = Some(HubClock {
            slot: 99,
            unix_timestamp: 1,
            epoch: 2,
            age_slots: 1,
        });
        assert_eq!(s.apply(&snap), Ok(Applied::Snapshot));
        assert!(s.ready());
        assert_eq!(s.seq(), 10);
        assert_eq!(s.missing(), vec!["T3".to_string()]);
        assert!(matches!(s.key("T2"), Some(HubKey::Absent { slot: 100 })));

        // A patch of P: byte 3 becomes 7.
        let mut new_p = [0u8; 64];
        new_p[3] = 7;
        let mut d = frame(HubKind::Delta, 11);
        d.patches = vec![HubPatch {
            pubkey: "P".into(),
            slot: 111,
            runs: vec![(3, encode_data(&[7]))],
            hash: hub_hash(&new_p),
        }];
        d.accounts = vec![account("T3", &[3u8; 8], 111)];
        // The window moved: T1 leaves it, and `pools` says so in the same frame.
        d.dropped = vec!["T1".into()];
        d.pools = Some(vec![pool(&["P", "T2", "T3"])]);
        assert_eq!(s.apply(&d), Ok(Applied::Delta));
        let HubKey::Present(p) = s.key("P").unwrap() else {
            panic!("P present");
        };
        assert_eq!((p.data[3], p.slot), (7, 111));
        assert!(s.key("T1").is_none(), "dropped");
        assert!(s.missing().is_empty());
        assert_eq!(s.slot(), 111);

        // A hole, a wrong hash, another generation: nothing moves.
        let before = s.clone();
        let hole = frame(HubKind::Delta, 13);
        assert_eq!(
            s.apply(&hole),
            Err(HubApplyError::SeqGap {
                expected: 12,
                got: 13
            })
        );
        let mut bad = frame(HubKind::Delta, 12);
        bad.accounts = vec![HubAccount {
            hash: "0000000000000000".into(),
            ..account("T3", &[4u8; 8], 112)
        }];
        assert_eq!(s.apply(&bad), Err(HubApplyError::Hash("T3".into())));
        let mut other = frame(HubKind::Delta, 12);
        other.generation = generation_hex(8);
        assert!(matches!(
            s.apply(&other),
            Err(HubApplyError::Generation { .. })
        ));
        let mut short = frame(HubKind::Delta, 12);
        short.patches = vec![HubPatch {
            pubkey: "T3".into(),
            slot: 112,
            runs: vec![(6, encode_data(&[1, 2, 3]))],
            hash: hub_hash(&[0; 8]),
        }];
        assert_eq!(s.apply(&short), Err(HubApplyError::Runs("T3".into())));
        assert_eq!(s.seq(), before.seq());
        assert_eq!(s.key("T3"), before.key("T3"));

        // The server's stream breaks: the gap is open, the window stays,
        // the state stays ready and live, and the continuity is gone.
        assert_eq!(s.continuous_since(), None);
        let open = gap_frame(12, 112, None, "idle");
        assert_eq!(s.apply(&open), Ok(Applied::Gap));
        assert_eq!(s.gap(), open.gap.as_ref());
        assert!(s.ready() && s.live());
        assert_eq!(s.key("T3"), before.key("T3"));
        assert_eq!(s.snapshot().unwrap().gap, open.gap);
        assert_eq!(s.snapshot().unwrap().continuous_since, None);
        // A gap frame is checked like a delta, and one without its gap is
        // refused.
        let before = s.clone();
        assert_eq!(
            s.apply(&gap_frame(12, 112, Some(130), "idle")),
            Err(HubApplyError::SeqGap {
                expected: 13,
                got: 12
            })
        );
        let mut other = gap_frame(13, 112, Some(130), "idle");
        other.generation = generation_hex(8);
        assert!(matches!(
            s.apply(&other),
            Err(HubApplyError::Generation { .. })
        ));
        assert_eq!(s.apply(&frame(HubKind::Gap, 13)), Err(HubApplyError::NoGap));
        assert_eq!(s.gap(), before.gap());
        assert_eq!(s.seq(), before.seq());
        // It closes: the stream is continuous from the slot after its end.
        assert_eq!(
            s.apply(&gap_frame(13, 112, Some(130), "idle")),
            Ok(Applied::Gap)
        );
        assert_eq!(s.gap(), None);
        assert_eq!(s.continuous_since(), Some(131));
        assert_eq!(s.snapshot().unwrap().continuous_since, Some(131));
        // A carrier gap comes closed; one ending before the continuity known
        // does not move it back.
        s.apply(&gap_frame(14, 140, Some(145), "carrier")).unwrap();
        assert_eq!(s.continuous_since(), Some(146));
        s.apply(&gap_frame(15, 120, Some(125), "carrier")).unwrap();
        assert_eq!(s.continuous_since(), Some(146));
        assert_eq!(s.apply(&frame(HubKind::Delta, 16)), Ok(Applied::Delta));

        // A new subscription keeps the window and waits for its snapshot.
        s.relink();
        assert!(s.ready() && !s.live());
        assert!(s.key("P").is_some() && s.key("T3").is_some());
        assert!(s.snapshot().is_some(), "the window is still served");
        assert_eq!(
            s.apply(&frame(HubKind::Delta, 17)),
            Err(HubApplyError::NotReady)
        );
        assert_eq!(
            s.apply(&gap_frame(17, 170, None, "idle")),
            Err(HubApplyError::NotReady)
        );
        // The snapshot of another generation, with a gap open, replaces it.
        let mut snap = frame(HubKind::Snapshot, 1);
        snap.generation = generation_hex(9);
        snap.accounts = vec![account("P", &[5u8; 64], 180)];
        snap.pools = Some(vec![pool(&["P"])]);
        snap.gap = Some(StreamGap {
            from_slot: 175,
            to_slot: None,
            reason: "boot".into(),
        });
        assert_eq!(s.apply(&snap), Ok(Applied::Snapshot));
        assert!(s.live());
        assert_eq!(s.generation(), Some(generation_hex(9).as_str()));
        assert!(s.key("T3").is_none());
        assert_eq!(s.gap(), snap.gap.as_ref());
        assert_eq!(s.continuous_since(), None);
        assert!(matches!(
            s.apply(&frame(HubKind::Delta, 2)),
            Err(HubApplyError::Generation { .. })
        ));
        let mut d = frame(HubKind::Delta, 2);
        d.generation = generation_hex(9);
        assert_eq!(s.apply(&d), Ok(Applied::Delta));
    }

    /// The wire shape of a delta, field for field: what a client reads.
    #[test]
    fn the_frame_serializes_in_camel_case_with_strings_for_u64() {
        let mut d = frame(HubKind::Delta, 1042);
        d.clock = Some(HubClock {
            slot: 450_049_388,
            unix_timestamp: 1_790_265_600,
            epoch: 1041,
            age_slots: 2,
        });
        d.accounts = vec![account("K", b"xyz", 450_049_390)];
        d.pools = Some(vec![pool(&["P", "K"])]);
        let v: serde_json::Value = serde_json::to_value(&d).unwrap();
        assert_eq!(v["kind"], "delta");
        assert_eq!(v["generation"], "0000000000000007");
        assert_eq!(v["clock"]["ageSlots"], 2);
        assert_eq!(v["clock"]["unixTimestamp"], 1_790_265_600);
        assert_eq!(v["accounts"][0]["lamports"], "1000");
        assert_eq!(v["accounts"][0]["data"], "eHl6");
        assert_eq!(v["pools"][0]["venue"], "RaydiumClmm");
        assert_eq!(v["pools"][0]["arraysPerLeg"]["native"], 20);
        assert_eq!(v["pools"][0]["window"]["fromIndex"], -1);
        assert!(v.get("reason").is_none());
        assert!(v.get("gap").is_none(), "a delta carries no gap");
        assert!(v.get("continuousSince").is_none());
        let back: HubFrame = serde_json::from_value(v).unwrap();
        assert_eq!(back, d);

        let g = gap_frame(1051, 450_049_391, Some(450_049_459), "idle");
        let v: serde_json::Value = serde_json::to_value(&g).unwrap();
        assert_eq!(v["kind"], "gap");
        assert_eq!(
            v["gap"],
            serde_json::json!({"fromSlot": 450_049_391u64, "toSlot": 450_049_459u64, "reason": "idle"})
        );
        let open = gap_frame(1044, 450_049_391, None, "idle");
        let s = serde_json::to_string(&open).unwrap();
        assert!(
            s.contains(
                r#""kind":"gap","gap":{"fromSlot":450049391,"toSlot":null,"reason":"idle"}"#
            ),
            "{s}"
        );
        assert_eq!(serde_json::from_str::<HubFrame>(&s).unwrap(), open);
    }
}
