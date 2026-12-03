//! Wave 7 wiring: the four Wave 4 pure policies as the runtime actually
//! consumes them.
//!
//! Each policy is exercised twice: once against its core contract, and once
//! through the wired runtime surface (`dialogue`'s helpers and a live
//! `DialogueSession` turn) so a module that compiles but is not reached would
//! fail here.
//!
//! * `heat_policy` — logarithmic stability, use-stretched hot lifetime, and
//!   reinforce-only usage feedback (visible in `c0.used_marked`).
//! * `failure_recall` — 0ms recall that fires only on a typed failure, never
//!   on an `Ok` result full of error-like prose.
//! * `cognitive_budget` — escalation from observed turn signals, and the
//!   privacy floor that keeps a delegation tier local.
//! * `state_path` — identity-protected tools are structurally absent from
//!   delegated menus and plans.

use std::collections::{BTreeSet, VecDeque};
use std::sync::Mutex;

use kamimusuhi_core::cognitive_budget::{DeliberationTier, ReasonCode};
use kamimusuhi_core::evidence::{
    EvidenceKind, EvidenceSource, EvidenceStore, NewEvidence, RetentionClass,
};
use kamimusuhi_core::failure_recall::{
    ErrorSignature, FailureCase, ToolOutcome, extract_error_signature,
};
use kamimusuhi_core::heat_policy;
use kamimusuhi_core::ids::{EvidenceId, MemoryId, ProposalId};
use kamimusuhi_core::memory::{MemoryQuery, MemoryRepository, MemoryUsage};
use kamimusuhi_core::mutation::{
    MutationDomain, MutationOperation, MutationPolicyV0, MutationProposal, OriginClass,
};
use kamimusuhi_core::persona::{PersonaBackendDescriptor, ToolCallRecord};
use kamimusuhi_core::routing::PrivacyConstraint;
use kamimusuhi_core::state_path::{EffectClass, PlanStatus};
use kamimusuhi_runtime::config::ToolServerSetting;
use kamimusuhi_runtime::dialogue::DialogueSession;
use kamimusuhi_runtime::dialogue::{
    FAILURE_HINT_TURN_BYTES, TurnSignals, delegated_menu, delegated_tool_registry,
    plan_delegated_menu, recall_failures, tool_effect, tool_outcome, tool_spec, turn_budget,
    turn_complexity,
};
use kamimusuhi_runtime::llm_jev::{
    ConversationError, LanguageProvider, LanguageRequest, LanguageResult, MockLanguageProvider,
    RuleBasedDecisionProvider,
};
use kamimusuhi_runtime::{ResourceImplementation, Runtime, RuntimeOptions};
use serde_json::json;

// ---------------------------------------------------------------------------
// heat_policy
// ---------------------------------------------------------------------------

#[test]
fn heat_policy_is_logarithmic_and_warms_only_declared_usage() {
    // Stability grows with use, but logarithmically: a million uses is a few
    // base windows, never a million-fold lifetime.
    let once = heat_policy::stability_seconds(1, 1.0, 0.0);
    let many = heat_policy::stability_seconds(20, 1.0, 0.0);
    let huge = heat_policy::stability_seconds(1_000_000, 1.0, 0.0);
    assert!(once < many, "{once} < {many}");
    assert!(many < huge, "{many} < {huge}");
    assert!(
        huge < once * 10.0,
        "logarithmic stability must stay bounded: {huge} vs {once}"
    );
    // The exact core contract.
    assert_eq!(once, heat_policy::S_BASE_SECONDS * (1.0 + 2.0_f64.ln()));

    // A used record has a longer hot lifetime than a once-used one, so at the
    // same age it is still hot while the once-used record has cooled below
    // the floor. This is the use-stretched lifetime `dialogue_recall_links`
    // seeds from.
    let age_secs = heat_policy::S_BASE_SECONDS * 10.0;
    let once_heat =
        heat_policy::live_heat(1.0, age_secs, heat_policy::stability_seconds(1, 1.0, 0.0));
    let many_heat =
        heat_policy::live_heat(1.0, age_secs, heat_policy::stability_seconds(20, 1.0, 0.0));
    assert!(
        once_heat < heat_policy::HEAT_FLOOR,
        "a once-used record cools past the floor: {once_heat}"
    );
    assert!(
        many_heat > heat_policy::HEAT_FLOOR,
        "a repeatedly used record is still hot: {many_heat}"
    );
    assert!(once_heat < many_heat);
    assert!(many_heat <= heat_policy::HEAT_MAX);

    // Usage feedback reinforces ONLY the inject ∩ declared-used intersection,
    // preserves injected order, and never punishes an omitted declaration.
    let injected = [1, 2, 3];
    let declared = [2, 1, 9];
    let feedback = heat_policy::apply_usage_feedback(&injected, Some(&declared));
    assert_eq!(feedback.reinforce, vec![1, 2]);
    assert_eq!(feedback.cool, vec![3]);
    assert!(
        !feedback.reinforce.contains(&9),
        "never reinforce unsurfaced"
    );

    let neutral = heat_policy::apply_usage_feedback(&injected, None::<&[i32]>);
    assert!(neutral.reinforce.is_empty());
    assert!(neutral.cool.is_empty());
}

/// Language organ whose reply is scripted and whose tool calls are scripted.
struct ScriptedLanguage {
    replies: Mutex<VecDeque<String>>,
}

impl LanguageProvider for ScriptedLanguage {
    fn generate(&self, request: &LanguageRequest) -> Result<LanguageResult, ConversationError> {
        let mut result = MockLanguageProvider.generate(request)?;
        result.persona.response_intent = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| "了解しました".to_owned());
        Ok(result)
    }

    fn descriptor(&self) -> PersonaBackendDescriptor {
        MockLanguageProvider.descriptor()
    }
}

fn append_utterance(runtime: &Runtime, text: &str) -> EvidenceId {
    let evidence_id = EvidenceId::generate(runtime.ids().as_ref());
    runtime
        .store()
        .append(NewEvidence {
            evidence_id,
            individual_id: runtime.individual_id(),
            session_id: None,
            turn_id: None,
            kind: EvidenceKind::UserUtterance,
            origin_class: OriginClass::Reported,
            payload: json!({"text": text}),
            source: EvidenceSource {
                source_id: Some("text-chat:alice".to_owned()),
                source_sequence: None,
                content_digest: None,
            },
            retention_class: RetentionClass::Standard,
        })
        .unwrap();
    evidence_id
}

fn activate(runtime: &Runtime, text: &str) -> MemoryId {
    let writer = runtime.claim_writer().unwrap();
    let evidence = append_utterance(runtime, text);
    let candidate = json!({"text": text, "marker": "wave7-warm"});
    let proposal = MutationProposal {
        proposal_id: ProposalId::generate(runtime.ids().as_ref()),
        individual_id: runtime.individual_id(),
        domain: MutationDomain::Episodic,
        operation: MutationOperation::Capture,
        subject_key: Some("alice".to_owned()),
        candidate: candidate.clone(),
        expected_head: runtime.head().unwrap().expected(),
        evidence_refs: vec![evidence],
        supersedes: None,
        origin_class: OriginClass::Reported,
        derivation: None,
        requested_by: writer,
        policy_version: MutationPolicyV0::VERSION,
        idempotency_key: format!("wave7-fixture-{}", runtime.now().unix_millis()),
        created_at: runtime.now(),
    };
    assert!(
        runtime
            .kernel()
            .submit(&proposal)
            .unwrap()
            .receipt()
            .is_some(),
        "the warm fixture must activate"
    );
    MemoryRepository::retrieve(
        runtime.store(),
        &MemoryQuery::current(runtime.individual_id())
            .in_domain(MutationDomain::Episodic)
            .about("alice"),
    )
    .unwrap()
    .into_iter()
    .find(|memory| memory.record.payload == candidate)
    .map(|memory| memory.record.state_record_id)
    .expect("the just-activated record must be retrievable")
}

#[test]
fn a_referenced_surfaced_record_is_the_only_usage_feedback() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = Runtime::init(
        dir.path(),
        RuntimeOptions::deterministic(79),
        ResourceImplementation::FakeA,
    )
    .unwrap();
    let record = activate(&runtime, "通勤手段はロードバイクです");
    let mut session = DialogueSession::start_with_providers(
        &mut runtime,
        "alice",
        PrivacyConstraint::LocalOnly,
        Box::new(RuleBasedDecisionProvider),
        Some(Box::new(ScriptedLanguage {
            replies: Mutex::new(VecDeque::from(vec![
                format!("記録 {record} を確認しました"),
                "今日も良い天気ですね".to_owned(),
            ])),
        })),
    )
    .unwrap();

    // A reply that names the surfaced record is usage feedback: it warms once.
    let reply = session
        .turn(&mut runtime, "通勤手段は？", |_| Ok(()))
        .unwrap();
    assert_eq!(reply.c0.as_ref().unwrap().used_marked, 1);
    assert_eq!(runtime.store().usage(&record).unwrap().use_count, 1);

    // A second turn surfaces the (now hot) record but names nothing: an
    // injected-but-unreferenced record is never re-warmed.
    let reply = session
        .turn(&mut runtime, "通勤手段は？", |_| Ok(()))
        .unwrap();
    assert_eq!(reply.c0.as_ref().unwrap().used_marked, 0);
    assert_eq!(runtime.store().usage(&record).unwrap().use_count, 1);
}

// ---------------------------------------------------------------------------
// failure_recall
// ---------------------------------------------------------------------------

fn call(name: &str, ok: bool, result: serde_json::Value) -> ToolCallRecord {
    ToolCallRecord {
        call_id: None,
        name: name.to_owned(),
        arguments: json!({}),
        ok,
        result,
        latency_ms: 0,
    }
}

fn case(tool: &str, tokens: &[&str], resolution: &str) -> FailureCase {
    FailureCase {
        tool_name: tool.to_owned(),
        error_signature: ErrorSignature {
            tokens: tokens.iter().map(|token| (*token).to_owned()).collect(),
        },
        resolution: resolution.to_owned(),
    }
}

#[test]
fn failure_recall_fires_only_on_typed_failure_never_on_ok_results() {
    let cases = vec![case(
        "library_read",
        &["IoError", "ENOENT"],
        "run library_list before library_read",
    )];

    // An OK result whose payload merely *mentions* an error is data, not a
    // failure: no envelope, so recall must not fire.
    let ok_with_error_prose = call(
        "library_read",
        true,
        json!({"content": "IoError ENOENT appeared in the previous run"}),
    );
    assert_eq!(tool_outcome(&ok_with_error_prose), ToolOutcome::Ok);
    assert!(extract_error_signature(&tool_outcome(&ok_with_error_prose)).is_none());
    let quiet = recall_failures(std::slice::from_ref(&ok_with_error_prose), &cases);
    assert!(!quiet.fired(), "an Ok result never triggers failure recall");
    assert!(quiet.failures.is_empty());
    assert!(quiet.hints.is_empty());

    // A typed failure triggers: `ok == false`, with a structured error.
    let failed = call(
        "library_read",
        false,
        json!({"error": {"kind": "IoError", "message": "ENOENT missing index"}}),
    );
    let ToolOutcome::Failed {
        tool_name,
        error_kind,
        ..
    } = tool_outcome(&failed)
    else {
        panic!("a failed call must be a typed failure");
    };
    assert_eq!(tool_name, "library_read");
    assert_eq!(error_kind, "IoError");

    // A top-level error envelope is a failure even when `ok` was reported
    // true — the result *is* the error the server returned.
    let envelope = call("library_read", true, json!({"ok": false, "error": null}));
    assert!(matches!(
        tool_outcome(&envelope),
        ToolOutcome::Failed { .. }
    ));

    // Mixed calls: only the failures are counted and only their resolutions
    // are recalled, within the strict byte budget.
    let recall = recall_failures(&[ok_with_error_prose, failed], &cases);
    assert!(recall.fired());
    assert_eq!(recall.failures.len(), 1);
    assert_eq!(recall.failures[0].tool_name, "library_read");
    assert!(recall.failures.iter().all(|failure| {
        failure.tool_name != "library_read"
            || failure
                .signature
                .tokens
                .iter()
                .any(|t| t == "IoError" || t == "ENOENT")
    }));
    assert!(
        recall
            .hints
            .contains("run library_list before library_read")
    );
    assert!(recall.hints.len() <= FAILURE_HINT_TURN_BYTES);

    // No known resolution: it still fires, but contributes no hint.
    let unmatched = recall_failures(
        &[call("other_tool", false, json!({"error": "HttpError 503"}))],
        &cases,
    );
    assert!(unmatched.fired());
    assert!(unmatched.hints.is_empty());
}

// ---------------------------------------------------------------------------
// cognitive_budget
// ---------------------------------------------------------------------------

#[test]
fn cognitive_budget_escalates_from_signals_and_holds_the_privacy_floor() {
    let baseline = TurnSignals {
        input_chars: 8,
        context_items: 0,
        uncertain_candidates: 0,
        judged_candidates: 0,
        tool_needed: false,
        privacy_sensitive: false,
        decision_degraded: false,
        budget_headroom_usd: 0.0,
    };
    let decision = turn_budget(&baseline);
    assert_eq!(decision.tier, DeliberationTier::Reflex);
    assert_eq!(decision.reason_code, ReasonCode::BaselineReflex);
    assert!(!decision.budget.privacy_local_only);

    // A tool step escalates a reflex turn to shallow-local.
    let with_tools = TurnSignals {
        tool_needed: true,
        ..baseline
    };
    let decision = turn_budget(&with_tools);
    assert_eq!(decision.tier, DeliberationTier::ShallowLocal);
    assert_eq!(decision.reason_code, ReasonCode::EscalatedToolNeeded);
    assert_eq!(decision.budget.max_tool_rounds, 1);

    // Saturated input/context plus uncertainty reaches deep deliberation when
    // the host can pay for it.
    assert!((turn_complexity(8_192, 8) - 1.0).abs() < 1e-12);
    let complex = TurnSignals {
        input_chars: 8_192,
        context_items: 8,
        uncertain_candidates: 8,
        judged_candidates: 10,
        tool_needed: true,
        privacy_sensitive: false,
        decision_degraded: false,
        budget_headroom_usd: 1.0,
    };
    let decision = turn_budget(&complex);
    assert_eq!(decision.tier, DeliberationTier::Deep);
    assert_eq!(decision.reason_code, ReasonCode::EscalatedDeepDeliberation);
    assert!(decision.budget.max_cost_usd <= 1.0);

    // Privacy is a floor, not a preference: the same turn is capped at local
    // deliberation and its budget is marked local-only.
    let private = TurnSignals {
        privacy_sensitive: true,
        ..complex
    };
    let decision = turn_budget(&private);
    assert_eq!(decision.tier, DeliberationTier::Deliberate);
    assert_eq!(decision.reason_code, ReasonCode::PrivacyLocalOnly);
    assert!(decision.budget.privacy_local_only);
    assert_eq!(decision.budget.max_cost_usd, 0.0);

    // No headroom de-escalates the paid tiers to a free one, explicitly.
    let broke = TurnSignals {
        budget_headroom_usd: 0.0,
        ..complex
    };
    let decision = turn_budget(&broke);
    assert_eq!(decision.tier, DeliberationTier::Deliberate);
    assert_eq!(decision.reason_code, ReasonCode::DeescalatedBudgetHeadroom);
    assert_eq!(decision.budget.max_cost_usd, 0.0);

    // Compute pressure caps deliberation independently of the request.
    let degraded = TurnSignals {
        decision_degraded: true,
        ..complex
    };
    let decision = turn_budget(&degraded);
    assert_eq!(decision.tier, DeliberationTier::ShallowLocal);
    assert_eq!(decision.reason_code, ReasonCode::DeescalatedComputePressure);
}

// ---------------------------------------------------------------------------
// state_path
// ---------------------------------------------------------------------------

#[test]
fn state_path_planning_structurally_excludes_identity_protected_tools() {
    let names: Vec<String> = [
        "memory_used",
        "self_note",
        "self_inspect",
        "improve",
        "library_list",
        "library_read",
        "http_request",
        "unknown_tool",
        "task_*",
    ]
    .iter()
    .map(|name| (*name).to_owned())
    .collect();
    let registry = delegated_tool_registry(&names);

    // Sorted, deduped, prefix patterns dropped.
    assert!(registry.windows(2).all(|pair| pair[0].name < pair[1].name));
    assert!(!registry.iter().any(|tool| tool.name.ends_with('*')));

    // The runtime classifies self/canonical/approval tools as identity
    // protected, and no menu — mutating allowed or not — contains one.
    for name in ["memory_used", "self_note", "self_inspect", "improve"] {
        assert_eq!(tool_effect(name), EffectClass::IdentityProtected, "{name}");
    }
    let open = delegated_menu(&registry, true);
    let closed = delegated_menu(&registry, false);
    for menu in [&open, &closed] {
        assert!(
            menu.iter()
                .all(|name| tool_effect(name) != EffectClass::IdentityProtected),
            "identity-protected tool leaked into a delegated menu: {menu:?}"
        );
    }
    assert!(open.contains(&"library_list".to_owned()));
    assert!(closed.contains(&"library_list".to_owned()));
    // An unknown name is treated as mutating, so only an explicit allowance
    // offers it.
    assert!(open.contains(&"unknown_tool".to_owned()));
    assert!(!closed.contains(&"unknown_tool".to_owned()));

    // `runtime_state` is produced only by the identity-protected
    // `self_inspect`, so a plan for it is unreachable with an empty menu even
    // when mutating tools are allowed.
    let runtime_state: BTreeSet<String> = ["runtime_state".to_owned()].into();
    let plan = plan_delegated_menu(&registry, &BTreeSet::new(), &runtime_state, 8, true);
    assert_eq!(plan.status, PlanStatus::Unreachable);
    assert!(plan.menu.is_empty());

    // A delegable goal is planned, and any menu step is delegable.
    let research: BTreeSet<String> = ["research_material".to_owned()].into();
    let plan = plan_delegated_menu(&registry, &BTreeSet::new(), &research, 8, true);
    assert_eq!(plan.status, PlanStatus::Planned);
    assert!(!plan.menu.is_empty());
    assert!(
        plan.menu
            .iter()
            .all(|name| tool_effect(name) != EffectClass::IdentityProtected)
    );

    // Preconditions follow the tools' declarations, not lexical names.
    let enable = tool_spec("tool_enable");
    assert!(enable.requires.contains("tool_name"));
    assert_eq!(enable.effect, EffectClass::ReadOnly);
}

// ---------------------------------------------------------------------------
// A live turn reaches all three turn-time policies
// ---------------------------------------------------------------------------

struct ToolLanguage {
    calls: Mutex<VecDeque<Vec<ToolCallRecord>>>,
}

impl LanguageProvider for ToolLanguage {
    fn generate(&self, request: &LanguageRequest) -> Result<LanguageResult, ConversationError> {
        let mut result = MockLanguageProvider.generate(request)?;
        result.persona.response_intent = "了解しました".to_owned();
        result.persona.tool_calls = self.calls.lock().unwrap().pop_front().unwrap_or_default();
        Ok(result)
    }

    fn descriptor(&self) -> PersonaBackendDescriptor {
        MockLanguageProvider.descriptor()
    }
}

#[test]
fn one_turn_wires_failure_recall_budget_and_delegated_menu() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = Runtime::init(
        dir.path(),
        RuntimeOptions::deterministic(77),
        ResourceImplementation::FakeA,
    )
    .unwrap();
    // A tool-server declaration is what makes the session derive a delegated
    // registry (and therefore observably need tools this turn).
    let mut config = runtime.config().clone();
    config.tools = Some(ToolServerSetting {
        base_url: "http://127.0.0.1:1".to_owned(),
        auth_env: None,
        max_rounds: 4,
        timeout_ms: 1_000,
        allowed: vec![
            "library_list".to_owned(),
            "library_read".to_owned(),
            "http_request".to_owned(),
            "self_note".to_owned(),
            "self_inspect".to_owned(),
        ],
        core: None,
    });
    runtime.save_config(config).unwrap();
    let review = runtime.identity_status().unwrap();
    runtime.accept_identity(&review.review_token).unwrap();

    let ok_with_error_prose = call(
        "library_list",
        true,
        json!({"content": "IoError ENOENT is only text inside a successful result"}),
    );
    let failed = call(
        "library_read",
        false,
        json!({"error": {"kind": "IoError", "message": "ENOENT missing index"}}),
    );
    let mut session = DialogueSession::start_with_providers(
        &mut runtime,
        "alice",
        PrivacyConstraint::LocalOnly,
        Box::new(RuleBasedDecisionProvider),
        Some(Box::new(ToolLanguage {
            calls: Mutex::new(VecDeque::from(vec![vec![ok_with_error_prose, failed]])),
        })),
    )
    .unwrap();
    session.set_failure_cases(vec![case(
        "library_read",
        &["IoError", "ENOENT"],
        "run library_list before library_read",
    )]);
    session.set_debug_context(true);

    let reply = session
        .turn(&mut runtime, "資料を調べて", |_| Ok(()))
        .unwrap();
    let context = reply.debug_context.expect("debug context was requested");

    // failure_recall: exactly the failed call fired, not the Ok result that
    // only mentioned an error, and a matching past resolution was formatted.
    let recall = &context["tools"]["failure_recall"];
    assert_eq!(recall["failures"].as_array().map(Vec::len), Some(1));
    assert_eq!(recall["failures"][0]["tool_name"], json!("library_read"));
    assert!(
        recall["failures"]
            .as_array()
            .unwrap()
            .iter()
            .all(|failure| failure["tool_name"] != json!("library_list")),
        "an Ok result must not become a failure: {recall}"
    );
    let hints = recall["hints"].as_str().expect("hints are a string");
    assert!(hints.contains("run library_list before library_read"));
    assert!(hints.len() <= FAILURE_HINT_TURN_BYTES);

    // cognitive_budget: a declared tool need selects shallow-local, and the
    // LocalOnly session marks the budget local-only.
    assert_eq!(context["cognitive_budget"]["tier"], json!("shallow_local"));
    assert_eq!(
        context["cognitive_budget"]["reason_code"],
        json!("escalated_tool_needed")
    );
    assert_eq!(
        context["cognitive_budget"]["budget"]["privacy_local_only"],
        json!(true)
    );
    assert_eq!(
        context["cognitive_budget"]["signals"]["tool_needed"],
        json!(true)
    );

    // state_path: the delegated menu is derived and holds no identity-
    // protected tool; the plan likewise never names one.
    let menu: Vec<&str> = context["tools"]["delegated_menu"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|name| name.as_str())
        .collect();
    assert!(menu.contains(&"library_list"), "menu: {menu:?}");
    for forbidden in ["self_note", "self_inspect"] {
        assert!(!menu.contains(&forbidden), "{forbidden} in {menu:?}");
    }
    for step in context["tools"]["delegated_plan"]["menu"]
        .as_array()
        .unwrap()
    {
        let name = step.as_str().unwrap();
        assert_ne!(tool_effect(name), EffectClass::IdentityProtected);
    }
}
