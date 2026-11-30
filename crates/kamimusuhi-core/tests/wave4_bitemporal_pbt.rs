//! Wave 4b (Issue #22): bitemporal queries checked against an independent
//! brute-force oracle. The oracle shares no code or state with the ledger; it
//! replays the same operations into plain `Option<i64>` / `u64` fields and
//! answers queries by scanning that list.

use kamimusuhi_core::bitemporal::{
    BitemporalError, BitemporalLedger, BitemporalRecord, ValidInterval,
};
use kamimusuhi_core::time::UtcTimestamp;
use proptest::prelude::*;

fn at(text: &str) -> UtcTimestamp {
    UtcTimestamp::from_rfc3339(text).expect("valid fixture timestamp")
}

#[test]
fn issue_22_delayed_observation_and_retroactive_correction() {
    let may_1 = at("2026-05-01T00:00:00Z");
    let may_10 = at("2026-05-10T00:00:00Z");
    let may_15 = at("2026-05-15T00:00:00Z");

    let mut ledger = BitemporalLedger::<&'static str>::new();
    let forever = ValidInterval::unchecked(None, None);

    // Gen 1: we have always believed the user lived in Osaka.
    ledger
        .assert_fact("osaka-1", "user", "Osaka", forever, 1)
        .unwrap();

    // Gen 2 (May 20): we learn of a May 1 move. The old belief is narrowed,
    // the new one becomes known now, not on May 1.
    ledger
        .supersede(
            "osaka-1",
            "osaka-2",
            "user",
            "Osaka",
            ValidInterval::unchecked(None, Some(may_1)),
            2,
        )
        .unwrap();
    ledger
        .assert_fact(
            "tokyo-1",
            "user",
            "Tokyo",
            ValidInterval::unchecked(Some(may_1), None),
            2,
        )
        .unwrap();

    // Gen 3 (June 3): the move date is corrected to May 15. This correction
    // must not rewrite what generation 2 knew.
    ledger
        .supersede(
            "osaka-2",
            "osaka-3",
            "user",
            "Osaka",
            ValidInterval::unchecked(None, Some(may_15)),
            3,
        )
        .unwrap();
    ledger
        .supersede(
            "tokyo-1",
            "tokyo-2",
            "user",
            "Tokyo",
            ValidInterval::unchecked(Some(may_15), None),
            3,
        )
        .unwrap();

    fn values(records: Vec<BitemporalRecord<&'static str>>) -> Vec<&'static str> {
        records.into_iter().map(|record| record.value).collect()
    }

    // What we currently know was true on May 10: the move happened on May 15.
    assert_eq!(values(ledger.query_valid_as_of("user", may_10)), ["Osaka"]);
    assert_eq!(values(ledger.query_current("user", may_10)), ["Osaka"]);

    // The same valid time, projected into each historical knowledge state.
    for (generation, expected) in [(1, "Osaka"), (2, "Tokyo"), (3, "Osaka")] {
        let actual = values(ledger.query_valid_at_known_as_of("user", may_10, generation));
        assert_eq!(
            actual,
            [expected],
            "wrong belief at knowledge generation {generation}"
        );
    }

    // Knowledge-time queries expose the whole belief chain, not just the
    // facts whose valid window covers May 10.
    assert_eq!(ledger.latest_gen(), 3);
    let ids = |records: Vec<BitemporalRecord<&'static str>>| -> Vec<String> {
        records.into_iter().map(|record| record.record_id).collect()
    };
    assert_eq!(ids(ledger.query_known_as_of("user", 1)), ["osaka-1"]);
    assert_eq!(
        ids(ledger.query_known_as_of("user", 2)),
        ["osaka-2", "tokyo-1"]
    );
    assert_eq!(
        ids(ledger.query_known_as_of("user", 3)),
        ["osaka-3", "tokyo-2"]
    );
    // A generation beyond the cutoff has the same knowledge as the present.
    assert_eq!(
        ids(ledger.query_known_as_of("user", 9)),
        ids(ledger.query_known_as_of("user", 3))
    );
}

#[test]
fn backdated_knowledge_and_inverted_intervals_are_rejected() {
    let lo = at("2026-05-01T00:00:00Z");
    let hi = at("2026-05-15T00:00:00Z");
    let mut ledger = BitemporalLedger::<u8>::new();

    assert!(ValidInterval::new(Some(hi), Some(lo)).is_err());
    assert!(!ValidInterval::unchecked(Some(hi), Some(lo)).contains(lo));

    ledger
        .assert_fact("a", "s", 1, ValidInterval::unchecked(Some(lo), Some(hi)), 4)
        .unwrap();
    assert_eq!(
        ledger.assert_fact("b", "s", 2, ValidInterval::unchecked(None, None), 3),
        Err(BitemporalError::NonMonotonicKnowledge {
            claimed: 3,
            current: 4
        })
    );
    assert_eq!(
        ledger.supersede(
            "a",
            "c",
            "s",
            3,
            ValidInterval::unchecked(Some(hi), Some(lo)),
            4
        ),
        Err(BitemporalError::InvertedValidInterval { from: hi, to: lo })
    );
    assert_eq!(ledger.latest_gen(), 4);
    assert_eq!(ledger.records().len(), 1);
    assert_eq!(
        ledger.revoke("missing", 4),
        Err(BitemporalError::UnknownRecordId("missing".to_owned()))
    );
}

#[derive(Debug, Clone, Copy)]
enum Action {
    Assert,
    Supersede,
    Revoke,
    Advance,
}

#[derive(Debug, Clone, Copy)]
struct OpSpec {
    action: Action,
    id: u8,
    target: u8,
    subject: u8,
    value: u8,
    from: Option<i64>,
    to: Option<i64>,
    delta: u8,
    backdate: bool,
}

fn op_spec() -> impl Strategy<Value = OpSpec> {
    (
        0u8..4,
        0u8..6,
        0u8..6,
        0u8..2,
        0u8..4,
        prop::option::of(-2i64..=8i64),
        prop::option::of(-2i64..=8i64),
        0u8..=3,
        any::<bool>(),
    )
        .prop_map(
            |(action, id, target, subject, value, from, to, delta, backdate)| OpSpec {
                action: match action {
                    0 => Action::Assert,
                    1 => Action::Supersede,
                    2 => Action::Revoke,
                    _ => Action::Advance,
                },
                id,
                target,
                subject,
                value,
                from,
                to,
                delta,
                backdate,
            },
        )
}

#[derive(Debug, Clone, Copy)]
enum Op {
    Assert {
        id: u8,
        subject: u8,
        value: u8,
        from: Option<i64>,
        to: Option<i64>,
        generation: u64,
    },
    Supersede {
        old: u8,
        id: u8,
        subject: u8,
        value: u8,
        from: Option<i64>,
        to: Option<i64>,
        generation: u64,
    },
    Revoke {
        id: u8,
        generation: u64,
    },
    Advance {
        generation: u64,
    },
}

impl Op {
    fn generation(&self) -> u64 {
        match *self {
            Self::Assert { generation, .. }
            | Self::Supersede { generation, .. }
            | Self::Revoke { generation, .. }
            | Self::Advance { generation } => generation,
        }
    }

    fn bounds(&self) -> Option<(Option<i64>, Option<i64>)> {
        match *self {
            Self::Assert { from, to, .. } | Self::Supersede { from, to, .. } => Some((from, to)),
            Self::Revoke { .. } | Self::Advance { .. } => None,
        }
    }
}

fn resolve(spec: OpSpec, generation: u64) -> Op {
    match spec.action {
        Action::Assert => Op::Assert {
            id: spec.id,
            subject: spec.subject,
            value: spec.value,
            from: spec.from,
            to: spec.to,
            generation,
        },
        Action::Supersede => Op::Supersede {
            old: spec.target,
            id: spec.id,
            subject: spec.subject,
            value: spec.value,
            from: spec.from,
            to: spec.to,
            generation,
        },
        Action::Revoke => Op::Revoke {
            id: spec.target,
            generation,
        },
        Action::Advance => Op::Advance { generation },
    }
}

fn interval(from: Option<i64>, to: Option<i64>) -> ValidInterval {
    // Struct literal on purpose: inverted bounds must reach the ledger so
    // that its rejection path is exercised by the property test.
    ValidInterval {
        valid_from: from.map(UtcTimestamp::from_unix_millis),
        valid_to: to.map(UtcTimestamp::from_unix_millis),
    }
}

fn apply_ledger(ledger: &mut BitemporalLedger<u8>, op: Op) -> Result<(), BitemporalError> {
    match op {
        Op::Assert {
            id,
            subject,
            value,
            from,
            to,
            generation,
        } => ledger.assert_fact(
            id.to_string(),
            format!("s{subject}"),
            value,
            interval(from, to),
            generation,
        ),
        Op::Supersede {
            old,
            id,
            subject,
            value,
            from,
            to,
            generation,
        } => ledger.supersede(
            &old.to_string(),
            id.to_string(),
            format!("s{subject}"),
            value,
            interval(from, to),
            generation,
        ),
        Op::Revoke { id, generation } => ledger.revoke(&id.to_string(), generation),
        Op::Advance { generation } => ledger.advance_to_gen(generation),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OracleFact {
    id: u8,
    subject: u8,
    value: u8,
    from: Option<i64>,
    to: Option<i64>,
    known: u64,
    superseded: Option<u64>,
    revoked: Option<u64>,
}

#[derive(Debug, Default)]
struct Oracle {
    generation: u64,
    facts: Vec<OracleFact>,
}

fn min_opt(current: Option<u64>, candidate: u64) -> Option<u64> {
    Some(current.map_or(candidate, |generation| generation.min(candidate)))
}

impl Oracle {
    /// Returns whether the operation was accepted; a rejection leaves the
    /// oracle untouched, just as a rejected ledger call does.
    fn apply(&mut self, op: Op) -> bool {
        let generation = op.generation();
        if generation < self.generation {
            return false;
        }
        if let Some((from, to)) = op.bounds()
            && from.is_some_and(|lo| to.is_some_and(|hi| lo > hi))
        {
            return false;
        }
        match op {
            Op::Advance { .. } => {}
            Op::Assert {
                id,
                subject,
                value,
                from,
                to,
                ..
            } => {
                if self.facts.iter().any(|fact| fact.id == id) {
                    return false;
                }
                self.facts.push(OracleFact {
                    id,
                    subject,
                    value,
                    from,
                    to,
                    known: generation,
                    superseded: None,
                    revoked: None,
                });
            }
            Op::Supersede {
                old,
                id,
                subject,
                value,
                from,
                to,
                ..
            } => {
                if id == old || self.facts.iter().any(|fact| fact.id == id) {
                    return false;
                }
                {
                    let Some(previous) = self.facts.iter_mut().find(|fact| fact.id == old) else {
                        return false;
                    };
                    previous.superseded = min_opt(previous.superseded, generation);
                }
                self.facts.push(OracleFact {
                    id,
                    subject,
                    value,
                    from,
                    to,
                    known: generation,
                    superseded: None,
                    revoked: None,
                });
            }
            Op::Revoke { id, .. } => {
                let Some(fact) = self.facts.iter_mut().find(|fact| fact.id == id) else {
                    return false;
                };
                fact.revoked = min_opt(fact.revoked, generation);
            }
        }
        self.generation = generation;
        true
    }

    fn query(&self, subject: u8, valid_at: Option<i64>, generation: u64) -> Vec<(u8, u8)> {
        let mut found: Vec<_> = self
            .facts
            .iter()
            .filter(|fact| {
                fact.subject == subject
                    && generation >= fact.known
                    && fact.superseded.is_none_or(|end| generation < end)
                    && fact.revoked.is_none_or(|end| generation < end)
                    && valid_at.is_none_or(|at| {
                        fact.from.is_none_or(|from| from <= at) && fact.to.is_none_or(|to| at < to)
                    })
            })
            .map(|fact| (fact.id, fact.value))
            .collect();
        found.sort_unstable();
        found
    }
}

#[derive(Debug, PartialEq, Eq)]
struct FactView {
    id: u8,
    subject: u8,
    value: u8,
    from: Option<i64>,
    to: Option<i64>,
    known: u64,
    superseded: Option<u64>,
    revoked: Option<u64>,
}

fn ledger_views(records: Vec<BitemporalRecord<u8>>) -> Vec<FactView> {
    records
        .into_iter()
        .map(|record| FactView {
            id: record.record_id.parse().expect("numeric record id"),
            subject: record
                .subject_key
                .strip_prefix('s')
                .and_then(|text| text.parse().ok())
                .expect("numeric subject id"),
            value: record.value,
            from: record.valid.valid_from.map(UtcTimestamp::unix_millis),
            to: record.valid.valid_to.map(UtcTimestamp::unix_millis),
            known: record.known_at_gen,
            superseded: record.superseded_at_gen,
            revoked: record.revoked_at_gen,
        })
        .collect()
}

fn oracle_views(facts: &[OracleFact]) -> Vec<FactView> {
    facts
        .iter()
        .map(|fact| FactView {
            id: fact.id,
            subject: fact.subject,
            value: fact.value,
            from: fact.from,
            to: fact.to,
            known: fact.known,
            superseded: fact.superseded,
            revoked: fact.revoked,
        })
        .collect()
}

fn pairs(records: Vec<BitemporalRecord<u8>>) -> Vec<(u8, u8)> {
    let mut found: Vec<_> = records
        .into_iter()
        .map(|record| {
            (
                record.record_id.parse().expect("numeric record id"),
                record.value,
            )
        })
        .collect();
    found.sort_unstable();
    found
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn ledger_matches_independent_brute_force_oracle(specs in prop::collection::vec(op_spec(), 1..=24)) {
        let mut ledger = BitemporalLedger::<u8>::new();
        let mut oracle = Oracle::default();

        for spec in specs {
            // Most operations advance knowledge; occasional backdate attempts
            // must be rejected identically by both sides.
            let generation = if spec.backdate {
                oracle.generation.saturating_sub(1 + u64::from(spec.delta))
            } else {
                oracle.generation.saturating_add(u64::from(spec.delta))
            };
            let op = resolve(spec, generation);
            let ledger_accepted = apply_ledger(&mut ledger, op).is_ok();
            let oracle_accepted = oracle.apply(op);
            prop_assert_eq!(ledger_accepted, oracle_accepted, "disagreement on {:?}", op);
        }

        prop_assert_eq!(ledger.latest_gen(), oracle.generation);
        prop_assert_eq!(ledger_views(ledger.records()), oracle_views(&oracle.facts));

        // Exhaustive point-in-time sweeps: every generation up to (and one
        // past) the cutoff, across delayed, future and boundary valid times.
        for generation in 0..=oracle.generation.saturating_add(1) {
            for subject in 0u8..2 {
                let key = format!("s{subject}");
                prop_assert_eq!(
                    pairs(ledger.query_known_as_of(&key, generation)),
                    oracle.query(subject, None, generation),
                    "known-as-of generation {}, subject {}",
                    generation,
                    subject
                );
                for valid_at in -2i64..=10i64 {
                    let timestamp = UtcTimestamp::from_unix_millis(valid_at);
                    let expected = oracle.query(subject, Some(valid_at), generation);
                    prop_assert_eq!(
                        pairs(ledger.query_valid_at_known_as_of(&key, timestamp, generation)),
                        expected.clone(),
                        "valid at {}, known as of generation {}, subject {}",
                        valid_at,
                        generation,
                        subject
                    );
                    if generation == ledger.latest_gen() {
                        prop_assert_eq!(
                            pairs(ledger.query_valid_as_of(&key, timestamp)),
                            expected.clone(),
                            "valid-as-of at {}, subject {}",
                            valid_at,
                            subject
                        );
                        prop_assert_eq!(
                            pairs(ledger.query_current(&key, timestamp)),
                            expected,
                            "current at {}, subject {}",
                            valid_at,
                            subject
                        );
                    }
                }
            }
        }
    }
}
