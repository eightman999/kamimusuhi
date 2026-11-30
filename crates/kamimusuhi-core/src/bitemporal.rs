//! Bitemporal memory: a fact's valid time and our knowledge time are separate.
//!
//! Two clocks are deliberately kept apart:
//!
//! * **valid time** ([`ValidInterval`]) says when a statement held in the
//!   world. It may start long before we learned it (a delayed observation) or
//!   start in the future (a scheduled fact).
//! * **knowledge time** (`known_at_gen`) says at which ledger generation the
//!   memory accepted the statement. It is stamped by the ledger, never by the
//!   caller: a client cannot backdate its own knowledge cutoff.
//!
//! A record's knowledge-time life is the half-open generation interval
//! `[known_at_gen, end)`, where `end` is the earliest of `superseded_at_gen`
//! and `revoked_at_gen` (`None` means "still open"). Supersession closes the
//! old record and appends its replacement in one step; revocation only closes
//! the record. Neither operation rewrites the past: at generation `g` a query
//! sees exactly the records that were live at `g`, so a correction learned at
//! generation 3 cannot leak into a query as of generation 1 or 2.
//!
//! The ledger itself is append-only. `supersede` and `revoke` append closure
//! events; the closure fields exposed on [`BitemporalRecord`] are derived by
//! folding those events, so the original assertion survives verbatim.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::time::UtcTimestamp;

/// Rejections raised by the bitemporal ledger.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BitemporalError {
    /// `valid_from > valid_to`: the half-open interval makes no sense.
    #[error("inverted valid interval: {from:?} is after {to:?}")]
    InvertedValidInterval {
        from: UtcTimestamp,
        to: UtcTimestamp,
    },
    /// A caller tried to move the knowledge cutoff backwards.
    #[error("knowledge generation {claimed} would backdate the cutoff at {current}")]
    NonMonotonicKnowledge { claimed: u64, current: u64 },
    /// Record ids identify assertions uniquely; a reused id is ambiguous.
    #[error("duplicate record id: {0}")]
    DuplicateRecordId(String),
    /// Supersession and revocation must target an asserted record.
    #[error("unknown record id: {0}")]
    UnknownRecordId(String),
}

/// A half-open validity window `[valid_from, valid_to)` in real-world time.
///
/// An unset bound is unbounded: no `valid_from` means "always until then",
/// no `valid_to` means "no expiry". `valid_from == valid_to` is an empty
/// window, not an error; only `valid_from > valid_to` is inverted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ValidInterval {
    pub valid_from: Option<UtcTimestamp>,
    pub valid_to: Option<UtcTimestamp>,
}

impl ValidInterval {
    /// Builds a validated window, rejecting inverted bounds.
    pub fn new(
        valid_from: Option<UtcTimestamp>,
        valid_to: Option<UtcTimestamp>,
    ) -> Result<Self, BitemporalError> {
        let interval = Self::unchecked(valid_from, valid_to);
        if interval.is_inverted() {
            // Both bounds are present here; `expect` documents that invariant.
            return Err(BitemporalError::InvertedValidInterval {
                from: valid_from.expect("inverted interval has a lower bound"),
                to: valid_to.expect("inverted interval has an upper bound"),
            });
        }
        Ok(interval)
    }

    /// Builds a window without validation. [`Self::contains`] still treats an
    /// inverted window as empty, and the ledger refuses to append one.
    pub const fn unchecked(
        valid_from: Option<UtcTimestamp>,
        valid_to: Option<UtcTimestamp>,
    ) -> Self {
        Self {
            valid_from,
            valid_to,
        }
    }

    /// Whether the lower bound is strictly after the upper bound.
    pub fn is_inverted(&self) -> bool {
        match (self.valid_from, self.valid_to) {
            (Some(from), Some(to)) => from > to,
            _ => false,
        }
    }

    /// Whether `t` falls in `[valid_from, valid_to)`.
    ///
    /// Total even for manually constructed inverted intervals: they contain
    /// nothing rather than answering affirmatively by accident.
    pub fn contains(&self, t: UtcTimestamp) -> bool {
        !self.is_inverted()
            && self.valid_from.is_none_or(|from| from <= t)
            && self.valid_to.is_none_or(|to| t < to)
    }
}

/// One immutable assertion, with its derived knowledge-time lifetime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitemporalRecord<T> {
    pub record_id: String,
    pub subject_key: String,
    pub value: T,
    pub valid: ValidInterval,
    /// Generation at which the ledger accepted this assertion.
    pub known_at_gen: u64,
    /// Earliest generation at which a replacement was accepted, if any.
    pub superseded_at_gen: Option<u64>,
    /// Earliest generation at which this assertion was revoked, if any.
    pub revoked_at_gen: Option<u64>,
}

impl<T> BitemporalRecord<T> {
    /// Whether the record was live in the knowledge state of `known_at_gen`.
    pub fn is_known_at(&self, known_at_gen: u64) -> bool {
        known_at_gen >= self.known_at_gen
            && self
                .superseded_at_gen
                .is_none_or(|generation| known_at_gen < generation)
            && self
                .revoked_at_gen
                .is_none_or(|generation| known_at_gen < generation)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseKind {
    Superseded,
    Revoked,
}

#[derive(Debug, Clone)]
enum LedgerEvent<T> {
    Assert(BitemporalRecord<T>),
    Close {
        record_id: String,
        at_gen: u64,
        kind: CloseKind,
    },
}

/// Append-only bitemporal ledger with a monotonic knowledge cutoff.
#[derive(Debug, Clone)]
pub struct BitemporalLedger<T> {
    events: Vec<LedgerEvent<T>>,
    current_gen: u64,
}

impl<T> Default for BitemporalLedger<T> {
    fn default() -> Self {
        Self {
            events: Vec::new(),
            current_gen: 0,
        }
    }
}

impl<T> BitemporalLedger<T> {
    pub fn new() -> Self {
        Self::default()
    }

    /// The newest knowledge generation the ledger has accepted.
    pub fn latest_gen(&self) -> u64 {
        self.current_gen
    }

    /// Moves the knowledge cutoff forward without adding an assertion.
    pub fn advance_to_gen(&mut self, known_at_gen: u64) -> Result<(), BitemporalError> {
        self.check_monotonic(known_at_gen)?;
        self.current_gen = known_at_gen;
        Ok(())
    }

    /// Accepts a new fact, stamping it with `known_at_gen`.
    ///
    /// Callers supply no knowledge timestamp of their own: the ledger is the
    /// only source of `known_at_gen`, which is what prevents backdating.
    pub fn assert_fact(
        &mut self,
        record_id: impl Into<String>,
        subject_key: impl Into<String>,
        value: T,
        valid: ValidInterval,
        known_at_gen: u64,
    ) -> Result<(), BitemporalError> {
        self.check_monotonic(known_at_gen)?;
        self.check_interval(&valid)?;
        let record_id = record_id.into();
        self.check_fresh_id(&record_id)?;
        self.events.push(LedgerEvent::Assert(BitemporalRecord {
            record_id,
            subject_key: subject_key.into(),
            value,
            valid,
            known_at_gen,
            superseded_at_gen: None,
            revoked_at_gen: None,
        }));
        self.current_gen = known_at_gen;
        Ok(())
    }

    /// Closes `old_record_id` and appends its replacement atomically.
    ///
    /// The replacement may carry a valid window in the past (a retroactive
    /// correction), but it becomes known only at `known_at_gen`.
    pub fn supersede(
        &mut self,
        old_record_id: &str,
        record_id: impl Into<String>,
        subject_key: impl Into<String>,
        value: T,
        valid: ValidInterval,
        known_at_gen: u64,
    ) -> Result<(), BitemporalError> {
        self.check_monotonic(known_at_gen)?;
        self.check_interval(&valid)?;
        let record_id = record_id.into();
        self.check_fresh_id(&record_id)?;
        self.check_known(old_record_id)?;
        self.events.push(LedgerEvent::Close {
            record_id: old_record_id.to_owned(),
            at_gen: known_at_gen,
            kind: CloseKind::Superseded,
        });
        self.events.push(LedgerEvent::Assert(BitemporalRecord {
            record_id,
            subject_key: subject_key.into(),
            value,
            valid,
            known_at_gen,
            superseded_at_gen: None,
            revoked_at_gen: None,
        }));
        self.current_gen = known_at_gen;
        Ok(())
    }

    /// Withdraws an assertion from every knowledge state at or after
    /// `known_at_gen`, leaving earlier states untouched.
    pub fn revoke(&mut self, record_id: &str, known_at_gen: u64) -> Result<(), BitemporalError> {
        self.check_monotonic(known_at_gen)?;
        self.check_known(record_id)?;
        self.events.push(LedgerEvent::Close {
            record_id: record_id.to_owned(),
            at_gen: known_at_gen,
            kind: CloseKind::Revoked,
        });
        self.current_gen = known_at_gen;
        Ok(())
    }

    /// Reconstructs every assertion with its derived closure generations.
    pub fn records(&self) -> Vec<BitemporalRecord<T>>
    where
        T: Clone,
    {
        let mut records = Vec::new();
        for event in &self.events {
            match event {
                LedgerEvent::Assert(record) => records.push(record.clone()),
                LedgerEvent::Close {
                    record_id,
                    at_gen,
                    kind,
                } => {
                    if let Some(record) = records
                        .iter_mut()
                        .find(|record| &record.record_id == record_id)
                    {
                        match kind {
                            CloseKind::Superseded => {
                                record.superseded_at_gen = Some(
                                    record
                                        .superseded_at_gen
                                        .map_or(*at_gen, |generation| generation.min(*at_gen)),
                                );
                            }
                            CloseKind::Revoked => {
                                record.revoked_at_gen = Some(
                                    record
                                        .revoked_at_gen
                                        .map_or(*at_gen, |generation| generation.min(*at_gen)),
                                );
                            }
                        }
                    }
                }
            }
        }
        records
    }

    /// Live facts valid at `now` in the newest knowledge state.
    pub fn query_current(&self, subject_key: &str, now: UtcTimestamp) -> Vec<BitemporalRecord<T>>
    where
        T: Clone,
    {
        self.select(subject_key, Some(now), self.current_gen)
    }

    /// What the newest knowledge state currently says was valid at `valid_at`.
    pub fn query_valid_as_of(
        &self,
        subject_key: &str,
        valid_at: UtcTimestamp,
    ) -> Vec<BitemporalRecord<T>>
    where
        T: Clone,
    {
        self.select(subject_key, Some(valid_at), self.current_gen)
    }

    /// Every assertion that was live at knowledge generation `known_at_gen`.
    pub fn query_known_as_of(
        &self,
        subject_key: &str,
        known_at_gen: u64,
    ) -> Vec<BitemporalRecord<T>>
    where
        T: Clone,
    {
        self.select(subject_key, None, known_at_gen)
    }

    /// Combined bitemporal query: as known at `known_at_gen`, valid at `valid_at`.
    pub fn query_valid_at_known_as_of(
        &self,
        subject_key: &str,
        valid_at: UtcTimestamp,
        known_at_gen: u64,
    ) -> Vec<BitemporalRecord<T>>
    where
        T: Clone,
    {
        self.select(subject_key, Some(valid_at), known_at_gen)
    }

    fn select(
        &self,
        subject_key: &str,
        valid_at: Option<UtcTimestamp>,
        known_at_gen: u64,
    ) -> Vec<BitemporalRecord<T>>
    where
        T: Clone,
    {
        let mut selected: Vec<_> = self
            .records()
            .into_iter()
            .filter(|record| {
                record.subject_key == subject_key
                    && record.is_known_at(known_at_gen)
                    && valid_at.is_none_or(|at| record.valid.contains(at))
            })
            .collect();
        selected.sort_by(|left, right| {
            left.known_at_gen
                .cmp(&right.known_at_gen)
                .then_with(|| left.record_id.cmp(&right.record_id))
        });
        selected
    }

    fn check_monotonic(&self, claimed: u64) -> Result<(), BitemporalError> {
        if claimed < self.current_gen {
            return Err(BitemporalError::NonMonotonicKnowledge {
                claimed,
                current: self.current_gen,
            });
        }
        Ok(())
    }

    fn check_interval(&self, valid: &ValidInterval) -> Result<(), BitemporalError> {
        if let (Some(from), Some(to)) = (valid.valid_from, valid.valid_to)
            && from > to
        {
            return Err(BitemporalError::InvertedValidInterval { from, to });
        }
        Ok(())
    }

    fn check_fresh_id(&self, record_id: &str) -> Result<(), BitemporalError> {
        if self.records_contain(record_id) {
            return Err(BitemporalError::DuplicateRecordId(record_id.to_owned()));
        }
        Ok(())
    }

    fn check_known(&self, record_id: &str) -> Result<(), BitemporalError> {
        if !self.records_contain(record_id) {
            return Err(BitemporalError::UnknownRecordId(record_id.to_owned()));
        }
        Ok(())
    }

    fn records_contain(&self, record_id: &str) -> bool {
        self.events.iter().any(|event| match event {
            LedgerEvent::Assert(record) => record.record_id == record_id,
            LedgerEvent::Close { .. } => false,
        })
    }
}
