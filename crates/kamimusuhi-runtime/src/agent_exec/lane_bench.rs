//! Deterministic benchmark suite for the coding and research agent lanes.
//!
//! The evaluation battery (`history::Battery`) measures a *real* harness on
//! a workspace. This module answers the other question: given a fixed set of
//! CodeAgent / ResearchAgent tasks, how do two candidates compare when the
//! harness is a seeded fake rather than a live subscription? It exists so a
//! comparison can be reproduced exactly (same seed, same suite, same
//! answers) before any money or credential is spent, and so the shared
//! battery format is exercised without an external API.
//!
//! A [`SeededHarness`] is not a model. It is a deterministic stand-in with a
//! declared quality level; the suite grades its answers with the same plain
//! substring checks the real battery uses. Nothing here selects or promotes
//! a model: a run is evidence for an operator decision.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::route_gate::RouteLane;

use super::history::{self, EvalCase};
use super::types::{RunEnd, TaskOutcome, TaskUsage};

/// The built-in fixed task set (six coding, three research).
pub const DEFAULT_LANE_SUITE: &str =
    include_str!("../../../../deploy/resident/coding-lane-battery.example.json");

/// One fixed task of a lane suite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaneBenchCase {
    pub id: String,
    /// Only [`RouteLane::CodeAgent`] and [`RouteLane::ResearchAgent`].
    pub lane: RouteLane,
    pub objective: String,
    #[serde(default)]
    pub success_criteria: Vec<String>,
    #[serde(default)]
    pub must_contain_all: Vec<String>,
    #[serde(default)]
    pub must_contain_any: Vec<String>,
    #[serde(default)]
    pub min_chars: usize,
}

impl LaneBenchCase {
    fn eval_case(&self) -> EvalCase {
        EvalCase {
            id: self.id.clone(),
            // The task kind is not what the lane benchmark measures; the
            // lane is. Keep grading on the deterministic checks only.
            kind: super::types::TaskKind::Coding,
            objective: self.objective.clone(),
            success_criteria: self.success_criteria.clone(),
            must_contain_all: self.must_contain_all.clone(),
            must_contain_any: self.must_contain_any.clone(),
            min_chars: self.min_chars,
            requires_write: false,
        }
    }
}

/// A fixed suite, in the same shape as the evaluation battery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaneBenchSuite {
    pub name: String,
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub description: Option<String>,
    pub cases: Vec<LaneBenchCase>,
}

impl LaneBenchSuite {
    pub fn parse(text: &str) -> Result<Self, String> {
        let suite: Self = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let mut ids = std::collections::HashSet::new();
        for case in &suite.cases {
            if case.id.trim().is_empty()
                || !ids.insert(case.id.as_str())
                || case.objective.trim().is_empty()
            {
                return Err(format!("lane case {:?} is invalid or duplicated", case.id));
            }
            if case.lane.is_chat() {
                return Err(format!(
                    "lane case {:?} names a chat lane; only agent lanes are benchmarked",
                    case.id
                ));
            }
            if case.must_contain_all.is_empty()
                && case.must_contain_any.is_empty()
                && case.min_chars == 0
            {
                return Err(format!(
                    "lane case {:?} has no deterministic check",
                    case.id
                ));
            }
        }
        if suite.cases.is_empty() {
            return Err("lane suite has no cases".to_owned());
        }
        Ok(suite)
    }

    pub fn default_suite() -> Self {
        Self::parse(DEFAULT_LANE_SUITE).unwrap_or_else(|_| Self {
            name: "empty".to_owned(),
            version: 0,
            description: None,
            cases: Vec::new(),
        })
    }

    pub fn cases_on(&self, lane: RouteLane) -> impl Iterator<Item = &LaneBenchCase> {
        self.cases.iter().filter(move |case| case.lane == lane)
    }
}

/// A deterministic fake harness. `quality_bps` is the chance that a case is
/// answered with its required content; latency and token counts are derived
/// from the same seed, so a rerun is byte-identical.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SeededHarness {
    /// `executor:model`-style label used in the report.
    pub target: String,
    pub lane: RouteLane,
    pub seed: u64,
    /// 0..=10_000; 10_000 always answers correctly.
    pub quality_bps: u16,
    pub base_latency_ms: u64,
}

impl SeededHarness {
    pub fn new(target: &str, lane: RouteLane, seed: u64, quality_bps: u16) -> Self {
        Self {
            target: target.to_owned(),
            lane,
            seed,
            quality_bps: quality_bps.min(10_000),
            base_latency_ms: 1_000,
        }
    }

    fn case_seed(&self, case: &LaneBenchCase, run_seed: u64) -> u64 {
        self.seed ^ run_seed ^ fnv1a(case.id.as_bytes()) ^ fnv1a(self.target.as_bytes())
    }

    fn answers_correctly(&self, case: &LaneBenchCase, run_seed: u64) -> bool {
        let roll = splitmix64(self.case_seed(case, run_seed)) % 10_000;
        roll < u64::from(self.quality_bps)
    }

    /// Run one case. Unchecked cases (none are allowed by the parser)
    /// would answer trivially; every real case has at least one check.
    pub fn run(&self, case: &LaneBenchCase, run_seed: u64) -> TaskOutcome {
        let seed = self.case_seed(case, run_seed);
        let correct = self.answers_correctly(case, run_seed);
        let summary = if correct {
            answer_text(case, seed)
        } else {
            "No reliable result for this request.".to_owned()
        };
        let input = 180 + (splitmix64(seed ^ 0x11) % 600);
        let output = 120 + (splitmix64(seed ^ 0x22) % 900);
        let duration = self
            .base_latency_ms
            .saturating_add(splitmix64(seed ^ 0x33) % 4_000);
        TaskOutcome {
            end: RunEnd::Succeeded,
            summary,
            error: None,
            session_id: Some(format!("bench-{seed:016x}")),
            usage: TaskUsage {
                input_tokens: Some(input),
                output_tokens: Some(output),
                cache_read_tokens: None,
                cache_write_tokens: None,
            },
            reported_cost_usd: None,
            tool_activity: vec!["read".to_owned(), "search".to_owned()],
            exit_code: Some(0),
            duration_ms: duration,
        }
    }
}

/// The answer a correct seeded harness gives: every required literal, at
/// least one "any" literal, padded to the minimum length.
fn answer_text(case: &LaneBenchCase, seed: u64) -> String {
    let mut out = format!("Result for {}.\n", case.objective.trim());
    if !case.must_contain_all.is_empty() {
        out.push_str(&case.must_contain_all.join("\n"));
        out.push('\n');
    }
    if let Some(any) = case.must_contain_any.first() {
        out.push_str(any);
        out.push('\n');
    }
    if !case.success_criteria.is_empty() {
        out.push_str(&format!(
            "Checks considered: {}.\n",
            case.success_criteria.join("; ")
        ));
    }
    let target = case.min_chars.max(1);
    let filler = format!("Evidence line {}: inspected the workspace.\n", seed % 1_000);
    while out.chars().count() < target {
        out.push_str(&filler);
    }
    out
}

/// Per-target result of one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LaneTargetReport {
    pub target: String,
    pub lane: RouteLane,
    /// Cases of this target's lane in the suite.
    pub cases: usize,
    pub passed: usize,
    /// Suite cases on the other lane (not run by this target).
    pub skipped: usize,
    /// `passed * 10_000 / cases`; `None` while nothing ran.
    pub score_bps: Option<u16>,
    pub median_ms: u64,
    pub p90_ms: u64,
    pub tokens: u64,
    pub tool_calls: u64,
    pub failed_cases: Vec<String>,
}

/// A complete, reproducible run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LaneBenchRun {
    pub suite: String,
    pub version: u32,
    pub seed: u64,
    pub targets: Vec<LaneTargetReport>,
}

impl LaneBenchRun {
    /// Digest of the whole report: two runs with the same seed and suite
    /// produce the same digest.
    pub fn digest(&self) -> String {
        super::evidence::digest_bytes(&serde_json::to_vec(self).unwrap_or_else(|_| Vec::new()))
    }

    pub fn as_json(&self) -> Value {
        json!({
            "suite": self.suite,
            "version": self.version,
            "seed": self.seed,
            "digest": self.digest(),
            "targets": self.targets,
        })
    }
}

/// Run `suite` against every harness, deterministically and in input order.
pub fn run(suite: &LaneBenchSuite, harnesses: &[SeededHarness], seed: u64) -> LaneBenchRun {
    let targets = harnesses
        .iter()
        .map(|harness| run_target(suite, harness, seed))
        .collect();
    LaneBenchRun {
        suite: suite.name.clone(),
        version: suite.version,
        seed,
        targets,
    }
}

fn run_target(suite: &LaneBenchSuite, harness: &SeededHarness, seed: u64) -> LaneTargetReport {
    let cases: Vec<&LaneBenchCase> = suite
        .cases
        .iter()
        .filter(|case| case.lane == harness.lane)
        .collect();
    let skipped = suite.cases.len() - cases.len();
    let mut durations = Vec::new();
    let mut tokens = 0u64;
    let mut tool_calls = 0u64;
    let mut failed_cases = Vec::new();
    let mut passed = 0usize;
    for case in &cases {
        // The per-case seed mixes the run seed with the harness identity, so
        // a suite can be compared across seeds without changing the harness.
        let outcome = harness.run(case, seed);
        let grade = history::grade(
            "lane-bench",
            &case.eval_case(),
            outcome.end == RunEnd::Succeeded,
            &outcome.summary,
            0,
        );
        if grade.passed {
            passed += 1;
        } else {
            failed_cases.push(case.id.clone());
        }
        durations.push(outcome.duration_ms);
        tokens = tokens
            .saturating_add(outcome.usage.input_tokens.unwrap_or(0))
            .saturating_add(outcome.usage.output_tokens.unwrap_or(0));
        tool_calls = tool_calls.saturating_add(outcome.tool_activity.len() as u64);
    }
    durations.sort_unstable();
    let median_ms = median(&durations);
    let p90_ms = percentile(&durations, 90);
    LaneTargetReport {
        target: harness.target.clone(),
        lane: harness.lane,
        cases: cases.len(),
        passed,
        skipped,
        score_bps: (!cases.is_empty())
            .then(|| u16::try_from(passed.saturating_mul(10_000) / cases.len()).unwrap_or(10_000)),
        median_ms,
        p90_ms,
        tokens,
        tool_calls,
        failed_cases,
    }
}

fn median(values: &[u64]) -> u64 {
    if values.is_empty() {
        return 0;
    }
    values[values.len() / 2]
}

fn percentile(values: &[u64], pct: usize) -> u64 {
    if values.is_empty() {
        return 0;
    }
    let index = (values.len().saturating_sub(1) * pct.min(100)) / 100;
    values[index]
}

/// FNV-1a over bytes; stable across processes (used only for seeding).
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// splitmix64: a small deterministic mixer for the seeded answers.
fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = value;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suite() -> LaneBenchSuite {
        LaneBenchSuite::default_suite()
    }

    #[test]
    fn the_default_suite_covers_both_agent_lanes() {
        let suite = suite();
        assert!(suite.cases.len() >= 6, "{}", suite.cases.len());
        assert!(suite.cases_on(RouteLane::CodeAgent).count() >= 3);
        assert!(suite.cases_on(RouteLane::ResearchAgent).count() >= 2);
        for case in &suite.cases {
            assert!(!case.lane.is_chat());
        }
        // A chat lane is refused: the suite is only for harness lanes.
        let bad = json!({"name": "bad", "cases": [{
            "id": "X", "lane": "FAST_CHAT", "objective": "x",
            "must_contain_all": ["x"]}]});
        assert!(LaneBenchSuite::parse(&bad.to_string()).is_err());
    }

    #[test]
    fn the_same_seed_reproduces_the_same_run() {
        let harnesses = vec![
            SeededHarness::new("fake-code:a", RouteLane::CodeAgent, 7, 7_000),
            SeededHarness::new("fake-research:b", RouteLane::ResearchAgent, 7, 8_000),
        ];
        let first = run(&suite(), &harnesses, 7);
        let second = run(&suite(), &harnesses, 7);
        assert_eq!(first, second);
        assert_eq!(first.digest(), second.digest());
        // A different seed changes the measured answers.
        let other = run(&suite(), &harnesses, 8);
        assert_ne!(first, other);
        // The report is JSON-serialisable with the digest attached.
        let json = first.as_json();
        assert_eq!(json["seed"], 7);
        assert!(
            json["digest"]
                .as_str()
                .expect("digest")
                .starts_with("fnv1a64:")
        );
    }

    #[test]
    fn a_higher_quality_harness_scores_higher_on_its_lane() {
        let suite = suite();
        let strong = SeededHarness::new("code:strong", RouteLane::CodeAgent, 11, 9_500);
        let weak = SeededHarness::new("code:weak", RouteLane::CodeAgent, 11, 1_000);
        let run = run(&suite, &[strong, weak], 11);
        let strong = &run.targets[0];
        let weak = &run.targets[1];
        assert_eq!(strong.cases, suite.cases_on(RouteLane::CodeAgent).count());
        assert!(strong.passed > weak.passed, "{strong:?} vs {weak:?}");
        assert_eq!(
            strong.skipped,
            suite.cases_on(RouteLane::ResearchAgent).count()
        );
        assert_eq!(weak.skipped, strong.skipped);
        assert!(strong.score_bps.expect("score") <= 10_000);
        // The weak harness's failures name the cases it missed.
        assert_eq!(weak.failed_cases.len(), weak.cases - weak.passed);
    }

    #[test]
    fn a_zero_quality_harness_fails_every_deterministic_check() {
        let suite = suite();
        let hopeless = SeededHarness::new("code:none", RouteLane::CodeAgent, 3, 0);
        let report = run(&suite, &[hopeless], 3);
        assert_eq!(report.targets[0].passed, 0);
        assert_eq!(report.targets[0].score_bps, Some(0));
    }

    #[test]
    fn a_harness_with_no_cases_for_its_lane_reports_none() {
        let suite = LaneBenchSuite::parse(
            &json!({"name": "only-code", "cases": [{
                "id": "C1", "lane": "CODE_AGENT", "objective": "x",
                "must_contain_all": ["x"]}]})
            .to_string(),
        )
        .expect("suite");
        let outsider = SeededHarness::new("research:r", RouteLane::ResearchAgent, 1, 9_000);
        let report = run(&suite, &[outsider], 1);
        assert_eq!(report.targets[0].cases, 0);
        assert_eq!(report.targets[0].score_bps, None);
        assert_eq!(report.targets[0].skipped, 1);
    }
}
