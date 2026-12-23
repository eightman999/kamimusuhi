//! Text interaction over the existing individual and canonical evidence.
//! Raw conversation is recallable, but never activated as a belief. Generated
//! text and a successful write to the output surface have separate records.
//!
//! Three Wave 4 pure-core policies are wired into the turn, each through
//! helpers that stay total and model-free: 0ms failure recall
//! (`kamimusuhi_core::failure_recall`) keys on a tool call's typed outcome and
//! formats past resolutions within byte budgets; the cognitive budget
//! (`cognitive_budget`) selects the deliberation tier and tool-round cap from
//! what the turn observes; and the state-path planner (`state_path`) derives
//! the delegated tool menu, from which identity-protected tools are
//! structurally absent.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use kamimusuhi_core::cognitive_budget::{
    BudgetDecision, BudgetSignals, DeliberationTier, sanitize_headroom_usd, select_budget,
};
use kamimusuhi_core::continuity::WriterIdentity;
use kamimusuhi_core::digest::{content_digest, json_digest};
use kamimusuhi_core::evidence::{
    EvidenceKind, EvidenceLookup, EvidenceRelation, EvidenceSource, EvidenceStore, NewEvidence,
    NewEvidenceLink, NewSession, NewTurn, RetentionClass,
};
use kamimusuhi_core::failure_recall::{
    ErrorSignature, FailureCase, ToolOutcome, extract_error_signature, format_failure_hints,
};
use kamimusuhi_core::ids::{EvidenceId, IndividualId, MemoryId, SessionId, TurnId};
use kamimusuhi_core::memory::MemoryUsage;
use kamimusuhi_core::mutation::OriginClass;
use kamimusuhi_core::persona::{
    ConversationMessage, ConversationRole, CurrentInput, PersonaBackendDescriptor, PersonaEnvelope,
    PersonaTurnInput, ResponseGuidance, SessionWorkingState, ToolCallRecord, TurnContext,
};
use kamimusuhi_core::routing::{LocalityClass, PrivacyConstraint};
use kamimusuhi_core::state_path::{EffectClass, PlanResult, StatePathPlanner, ToolSpec};
use kamimusuhi_core::trace::{TraceCorrelation, TraceEventKind};
use kamimusuhi_core::workspace::WorkspaceBuilder;
use kamimusuhi_persona_http::tools::{TASK_DELEGATE, TOOL_CATALOG, TOOL_ENABLE};
use serde::{Deserialize, Serialize};

use crate::c0::{self, eval};
use crate::config::validate_language_provider_id;
use crate::dialogue_recall::RecallPool;
use crate::dialogue_recall_links::{MEMORY_USED_TOOL, usage_sources};
use crate::dialogue_setup::{
    language_provider_auth_available, language_provider_kind, public_endpoint_origin,
};
use crate::llm_jev::{
    CancellationToken, ConversationCoreState, ConversationError, ConversationTrace, Decision,
    DecisionEvidence, DecisionKind, DecisionProvider, DecisionRequest, GeneratedLanguageCandidate,
    LanguageProvider, LanguageProviderCandidate, LanguageProviderTelemetry,
    LanguageProviderTelemetrySnapshot, LanguageResponseCandidate, LanguageResponseSelectionRequest,
    LanguageResult, MAX_JEV_CANDIDATE_RESPONSE_BYTES, ObservationNeed,
    PRIMARY_LANGUAGE_PROVIDER_ID, RecallRelevance, ResponseAssessment, ResponseAssessmentRequest,
    RuleBasedDecisionProvider, TurnPreparationRequest,
};
use crate::provider_boundary::Boundary;
use crate::provider_process::ProcessCommand;
use crate::provider_worker::{ProcessDecisionProvider, ProcessLanguageProvider};
use crate::research::ResearchCatalog;
use crate::{Runtime, RuntimeError};

/// Locate the same-version worker, never fall back to in-process execution.
fn provider_worker_command() -> Result<ProcessCommand, ConversationError> {
    let path = if let Some(path) = std::env::var_os("KAMIMUSUHI_PROVIDER_WORKER") {
        let path = std::path::PathBuf::from(path);
        if !path.is_absolute() || !path.is_file() {
            return Err(ConversationError::InvalidConfig(
                "provider worker must be an existing absolute executable path".to_owned(),
            ));
        }
        path
    } else {
        let current = std::env::current_exe().map_err(|_| ConversationError::Transport)?;
        if current
            .file_name()
            .is_some_and(|name| name == "kamimusuhi-runtime")
        {
            current
        } else {
            let parent = current.parent().ok_or(ConversationError::Transport)?;
            [parent.join("kamimusuhi-runtime"), parent.parent().unwrap_or(parent).join("kamimusuhi-runtime")]
                .into_iter().find(|p| p.is_file()).ok_or_else(|| ConversationError::InvalidConfig(
                    "provider worker executable is missing; install kamimusuhi-runtime alongside the host or set KAMIMUSUHI_PROVIDER_WORKER".to_owned()))?
        }
    };
    Ok(ProcessCommand {
        program: path,
        args: vec!["provider-worker".to_owned()],
    })
}

pub const MAX_INPUT_BYTES: usize = 8_192;
/// Utterances one turn may add to the derived full-text index. A long-lived
/// individual's backlog drains over successive turns instead of stalling one.
const UTTERANCE_INDEX_SYNC_ROWS: usize = 2_000;
const HISTORY_BYTES: usize = 16_384;

/// Only the already selected, attributed turn context is exposed to the
/// decision provider. Provider configuration and authentication never enter it.
fn decision_evidence(input: &PersonaTurnInput) -> Result<DecisionEvidence, ConversationError> {
    let envelope = &input.envelope;
    DecisionEvidence::new(serde_json::json!({
        "turn": input.context,
        "user_input": input.input,
        "conversation_history": envelope.conversation_history,
        "relationship": envelope.relationship,
        "episodic": envelope.episodic,
        "recalled_evidence": envelope.recalled_evidence,
        "durable_self": envelope.durable_self,
        "continuity_context": envelope.continuity_context,
        "active_policy": envelope.active_policy,
        "observed_runtime": envelope.observed_runtime,
        "mio_observation": envelope.mio_observation,
        "research_findings": envelope.research_findings,
        "body_state": envelope.body_state,
        "library": envelope.library,
        "external_results": envelope.external_results,
        "response_guidance": envelope.response_guidance,
    }))
}

fn observation_guidance(
    need: ObservationNeed,
    recall_available: bool,
    research_available: bool,
) -> Option<ResponseGuidance> {
    let (reason_code, instruction) = match need {
        ObservationNeed::None => return None,
        ObservationNeed::Recall if recall_available => (
            "OBSERVE_RECALL",
            "今回選んだ記憶と発言記録を確認して答えてください。発言者と出典を保ち、根拠が足りなければ必要な情報を一つ質問してください。",
        ),
        ObservationNeed::Runtime => (
            "OBSERVE_RUNTIME",
            "このターンのOBSERVED_RUNTIMEとMIO_OBSERVATIONを確認して答えてください。未接続・記録済みの観測を現在の身体感覚と解釈せず、不明な点は確認してください。",
        ),
        ObservationNeed::Research if research_available => (
            "OBSERVE_RESEARCH",
            "今回取得したRESEARCH_FINDINGSの主張・失敗・制限を確認して答えてください。研究結果を自分の経験や獲得能力として述べないでください。",
        ),
        ObservationNeed::Recall | ObservationNeed::Research | ObservationNeed::Clarify => (
            "OBSERVE_CLARIFY",
            "回答に必要な根拠が不足しています。推測で回答せず、足りない情報を相手に一つだけ短く質問してください。",
        ),
    };
    Some(ResponseGuidance {
        reason_code: reason_code.to_owned(),
        instruction: instruction.to_owned(),
        previous_response_digest: None,
        previous_response: None,
    })
}

/// The degraded response gate: the deterministic local provider selects the
/// earliest ready structurally valid candidate and marks both halves of the
/// verdict `fallback` with the code that made Jev unreachable. The result
/// still goes through the session's content-binding validation afterwards.
fn local_assessment(
    request: &ResponseAssessmentRequest,
    reason: &str,
) -> Result<ResponseAssessment, ConversationError> {
    let mut assessment = RuleBasedDecisionProvider.assess_responses(request)?;
    assessment.selection.fallback = true;
    assessment.selection.fallback_reason = Some(reason.to_owned());
    assessment.gate.fallback = true;
    assessment.gate.fallback_reason = Some(reason.to_owned());
    Ok(assessment)
}

fn required_information(state: &ConversationCoreState) -> Vec<String> {
    match state.speech_act.as_str() {
        "report_problem" => vec![
            "the observed problem or failure".to_owned(),
            "one concrete next step or clarification".to_owned(),
        ],
        "answer_question" => vec!["the answer supported by the supplied context".to_owned()],
        "greeting" => vec!["a brief acknowledgement".to_owned()],
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// 0ms failure recall (`kamimusuhi_core::failure_recall`)
// ---------------------------------------------------------------------------

/// Bytes one past resolution may take in a failure-hint block.
pub const FAILURE_HINT_CASE_BYTES: usize = 240;
/// Bytes the whole failure-hint block may take in one turn or repair round.
pub const FAILURE_HINT_TURN_BYTES: usize = 720;
/// Past resolutions a session keeps for failure recall; the newest win.
pub const FAILURE_CASES_MAX: usize = 32;
/// Failure detail read per call, in characters, before signature extraction.
const FAILURE_DETAIL_CHARS: usize = 512;

/// A top-level error envelope: the result *is* the error the tool server
/// returned, not material a successful call produced. Only the envelope's
/// shape is read — never text inside a successful result.
fn is_error_envelope(result: &serde_json::Value) -> bool {
    result.get("error").is_some_and(|error| !error.is_null())
        || result.get("ok") == Some(&serde_json::Value::Bool(false))
}

/// The failure's class code when the envelope names one (`error.code`,
/// `error.kind`, `error.type`); `tool_error` otherwise. Generic words are
/// signature noise, so an unstructured failure contributes no class token.
fn error_kind(result: &serde_json::Value) -> String {
    for key in ["code", "kind", "type"] {
        if let Some(code) = result["error"].get(key).and_then(serde_json::Value::as_str)
            && !code.trim().is_empty()
        {
            return code.to_owned();
        }
    }
    "tool_error".to_owned()
}

/// The failure as the model saw it: the envelope's message when it has one,
/// else the envelope itself, else the whole result. Bounded on a character
/// boundary so a truncated tool result cannot grow the turn.
fn error_detail(result: &serde_json::Value) -> String {
    let error = result.get("error").filter(|error| !error.is_null());
    let text = match error {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(object @ serde_json::Value::Object(_)) => object["message"]
            .as_str()
            .map_or_else(|| object.to_string(), str::to_owned),
        Some(other) => other.to_string(),
        None => result.to_string(),
    };
    match text.char_indices().nth(FAILURE_DETAIL_CHARS) {
        Some((index, _)) => text[..index].to_owned(),
        None => text,
    }
}

/// The typed outcome failure recall keys on, read off one tool-call record.
///
/// Failure recall fires ONLY on an explicit failure: `ok == false`, or a
/// top-level error envelope in the result (`"error"`, or `"ok": false`). A
/// successful call is [`ToolOutcome::Ok`], which carries no payload at all,
/// so error-like prose inside a successful result can never yield a
/// signature.
pub fn tool_outcome(call: &ToolCallRecord) -> ToolOutcome {
    if call.ok && !is_error_envelope(&call.result) {
        return ToolOutcome::Ok;
    }
    ToolOutcome::Failed {
        tool_name: call.name.clone(),
        error_kind: error_kind(&call.result),
        detail: error_detail(&call.result),
    }
}

/// One failed tool call and the signature extracted from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolFailure {
    pub tool_name: String,
    pub error_kind: String,
    pub signature: ErrorSignature,
}

/// 0ms failure-triggered recall for one set of tool calls.
///
/// No model call and no memory write: failures are read off typed outcomes,
/// and past resolutions are formatted within strict UTF-8 byte budgets.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureRecall {
    /// Failed calls in call order. Empty when nothing failed.
    pub failures: Vec<ToolFailure>,
    /// Past resolutions matching those failures, within budget. Empty when
    /// nothing failed or no known resolution matches.
    pub hints: String,
}

impl FailureRecall {
    /// Whether any call failed — the only thing that ever triggers recall.
    pub fn fired(&self) -> bool {
        !self.failures.is_empty()
    }

    /// Whether a past resolution is about this failure: the same tool, or a
    /// shared signature token.
    fn resolves(failure: &ToolFailure, case: &FailureCase) -> bool {
        case.tool_name == failure.tool_name
            || case.error_signature.tokens.iter().any(|token| {
                failure
                    .signature
                    .tokens
                    .iter()
                    .any(|found| found.eq_ignore_ascii_case(token))
            })
    }
}

/// The 0ms failure recall for `calls` against the known `cases`.
///
/// A successful call contributes nothing, whatever its result contains. Each
/// failed call yields a signature; the cases that resolve a failure — same
/// tool or shared token — become the hint block, bounded to
/// [`FAILURE_HINT_TURN_BYTES`] with [`FAILURE_HINT_CASE_BYTES`] per case.
pub fn recall_failures(calls: &[ToolCallRecord], cases: &[FailureCase]) -> FailureRecall {
    let mut failures = Vec::new();
    for call in calls {
        let outcome = tool_outcome(call);
        // `Ok` carries no payload: it never yields a signature.
        let Some(signature) = extract_error_signature(&outcome) else {
            continue;
        };
        let ToolOutcome::Failed {
            tool_name,
            error_kind,
            ..
        } = outcome
        else {
            continue;
        };
        failures.push(ToolFailure {
            tool_name,
            error_kind,
            signature,
        });
    }
    let matching: Vec<FailureCase> = cases
        .iter()
        .filter(|case| {
            failures
                .iter()
                .any(|failure| FailureRecall::resolves(failure, case))
        })
        .cloned()
        .collect();
    FailureRecall {
        hints: format_failure_hints(&matching, FAILURE_HINT_TURN_BYTES, FAILURE_HINT_CASE_BYTES),
        failures,
    }
}

// ---------------------------------------------------------------------------
// Cognitive budget (`kamimusuhi_core::cognitive_budget`)
// ---------------------------------------------------------------------------

/// Context items at which a turn's context counts as fully broad.
const CONTEXT_SATURATION_ITEMS: usize = 8;

/// What a turn observes about its own request before generation — the
/// inputs its cognitive budget is selected from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TurnSignals {
    /// Characters of user input.
    pub input_chars: usize,
    /// Material the turn reasons over: history messages, surfaced memories
    /// and recalled evidence.
    pub context_items: usize,
    /// Recall candidates the judge could not decide, and judged in total.
    pub uncertain_candidates: usize,
    pub judged_candidates: usize,
    /// Whether a tool step may be needed: tools are offered this session, or
    /// the judge asked for research/runtime material.
    pub tool_needed: bool,
    /// The session's privacy constraint forbids leaving the local boundary.
    pub privacy_sensitive: bool,
    /// The decision provider failed this turn and the turn runs on local
    /// rules. The runtime has no load sensor; this is the one pressure it
    /// observes, and it caps the turn at shallow-local deliberation rather
    /// than paying for depth nothing can evaluate.
    pub decision_degraded: bool,
    /// Dollars the host allows this turn to spend; non-positive or
    /// non-finite means none.
    pub budget_headroom_usd: f64,
}

/// Complexity of the material a turn reasons over, `0.0..=1.0`.
///
/// Half is the input on a log scale up to [`MAX_INPUT_BYTES`] characters —
/// ten times the text is not ten times the complexity — and half is the
/// breadth of context, saturating at [`CONTEXT_SATURATION_ITEMS`] items.
pub fn turn_complexity(input_chars: usize, context_items: usize) -> f64 {
    0.5 * (1.0 + input_chars as f64).ln() / (1.0 + MAX_INPUT_BYTES as f64).ln()
        + 0.5
            * (context_items.min(CONTEXT_SATURATION_ITEMS) as f64 / CONTEXT_SATURATION_ITEMS as f64)
}

/// The budget signals of one turn: complexity from its material,
/// uncertainty from the share of recall candidates the judge left uncertain,
/// pressure from a degraded decision provider, and the session's privacy
/// and headroom.
pub fn turn_budget_signals(signals: &TurnSignals) -> BudgetSignals {
    let uncertainty = if signals.judged_candidates == 0 {
        0.0
    } else {
        signals.uncertain_candidates as f64 / signals.judged_candidates as f64
    };
    BudgetSignals::new(
        turn_complexity(signals.input_chars, signals.context_items),
        signals.tool_needed,
        uncertainty,
        signals.privacy_sensitive,
        u8::from(signals.decision_degraded) as f64,
        signals.budget_headroom_usd,
    )
}

/// The deliberation tier and budget one turn runs under. Deterministic in
/// its signals: the same turn always selects the same budget, so the tier,
/// the tool-round cap and every de-escalation are attributable.
pub fn turn_budget(signals: &TurnSignals) -> BudgetDecision {
    select_budget(&turn_budget_signals(signals))
}

// ---------------------------------------------------------------------------
// Delegated tool menus (`kamimusuhi_core::state_path`)
// ---------------------------------------------------------------------------

/// The built-in tool names the resident's `/v1/tools` surface exposes, used
/// for the registry when the configuration offers every server tool.
pub const BUILTIN_TOOL_NAMES: &[&str] = &[
    "task_list",
    "task_create",
    "task_update",
    TASK_DELEGATE,
    "task_status",
    "task_continue",
    "task_cancel",
    "agent_models",
    "agent_health",
    "commit_create",
    "commit_list",
    "commit_show",
    "commit_update",
    "commit_resume",
    "commit_close",
    "commit_abandon",
    "peer_list",
    "peer_say",
    "library_list",
    "library_tree",
    "library_read",
    "library_search",
    "library_rag_search",
    "json_get",
    "json_find",
    "http_request",
    "curl",
    "agenthub",
    "agora",
    "browser",
    "rustxng",
    "imozuru",
    "git",
    "service_control",
    "host_exec",
    "self_note",
    "improve",
    "self_improve",
    "self_inspect",
    MEMORY_USED_TOOL,
    TOOL_CATALOG,
    TOOL_ENABLE,
];

/// The delegated-authority boundary a tool crosses, derived from its name.
///
/// Absolute, per the Shikigami rule: tools that touch self-identity, canonical
/// memory or approval are [`EffectClass::IdentityProtected`] and never enter
/// a delegated menu, whatever the goal or `allow_mutating`. Everything else
/// is read-only, external-network or mutating; a name this does not know is
/// treated as mutating, so an unlisted tool is delegated only when mutating
/// tools are explicitly allowed.
pub fn tool_effect(name: &str) -> EffectClass {
    match name {
        MEMORY_USED_TOOL | "self_note" | "improve" | "self_improve" | "self_inspect"
        | "host_exec" | "service_control" => EffectClass::IdentityProtected,
        "task_list" | "task_status" | "agent_models" | "agent_health" | "commit_list"
        | "commit_show" | "peer_list" | "library_list" | "library_tree" | "library_read"
        | "library_search" | "library_rag_search" | "json_get" | "json_find" | TOOL_CATALOG
        | "tool_enable" => EffectClass::ReadOnly,
        TASK_DELEGATE | "task_continue" | "peer_say" | "http_request" | "curl" | "agenthub"
        | "agora" | "browser" | "rustxng" => EffectClass::ExternalNetwork,
        _ => EffectClass::Mutating,
    }
}

/// A declarative spec for one tool: the facts its required parameters name,
/// the facts it produces, and its effect class.
///
/// Facts follow the tools' own parameter dependencies. A tool that requires
/// `library` requires the fact `library_name`, which only `library_list`
/// produces; `task_update`/`task_status`/`task_continue` need a `task_id`
/// that `task_list`, `task_create` or `task_delegate` produce; `tool_enable`
/// needs a `tool_name` from `tool_catalog`. Research tools all produce
/// `research_material`; the runtime observation the judge may ask for is
/// produced only by `self_inspect`, which is identity-protected.
pub fn tool_spec(name: &str) -> ToolSpec {
    let (requires, produces): (&[&str], &[&str]) = match name {
        "library_list" => (&[], &["library_name"]),
        "library_tree" | "library_read" | "library_search" | "library_rag_search" | "json_get"
        | "json_find" => (&["library_name"], &["research_material"]),
        "task_list" | "task_create" | TASK_DELEGATE => (&[], &["task_id"]),
        "task_update" | "task_status" | "task_continue" | "task_cancel" => (&["task_id"], &[]),
        "commit_list" | "commit_create" => (&[], &["commitment_id"]),
        "commit_show" | "commit_update" | "commit_resume" | "commit_close" | "commit_abandon" => {
            (&["commitment_id"], &[])
        }
        "peer_list" => (&[], &["peer_id"]),
        "peer_say" => (&["peer_id"], &[]),
        "agent_models" | "agent_health" => (&[], &["executor_status"]),
        TOOL_CATALOG => (&[], &["tool_name"]),
        "tool_enable" => (&["tool_name"], &[]),
        "http_request" | "curl" | "agenthub" | "agora" | "browser" | "rustxng" | "imozuru" => {
            (&[], &["research_material"])
        }
        "self_inspect" | "host_exec" => (&[], &["runtime_state"]),
        "git" => (&[], &["research_material"]),
        "self_note" => (&["self_observation"], &[]),
        "improve" | "self_improve" => (&["operative_evidence"], &[]),
        _ => (&[], &[]),
    };
    ToolSpec {
        name: name.to_owned(),
        requires: requires.iter().map(|fact| (*fact).to_owned()).collect(),
        produces: produces.iter().map(|fact| (*fact).to_owned()).collect(),
        effect: tool_effect(name),
        keywords: Vec::new(),
    }
}

/// The registry of tools a session may delegate: one spec per name, sorted
/// by name, with duplicates and allowlist prefix patterns left out.
pub fn delegated_tool_registry(names: &[String]) -> Vec<ToolSpec> {
    let names: BTreeSet<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|name| !name.is_empty() && !name.ends_with('*'))
        .collect();
    names.into_iter().map(tool_spec).collect()
}

/// Which tools a delegated menu may offer at all: everything inside the
/// boundary, by name. Identity-protected tools are never in it.
pub fn delegated_menu(registry: &[ToolSpec], allow_mutating: bool) -> Vec<String> {
    registry
        .iter()
        .filter(|tool| tool.is_delegable(allow_mutating))
        .map(|tool| tool.name.clone())
        .collect()
}

/// The ordered menu a delegated agent may run to reach `goal_facts` from
/// `current_state`, within the `max_tool_rounds` a turn's budget allows.
/// A plan that cannot be made carries an empty menu — never a partial one.
pub fn plan_delegated_menu(
    registry: &[ToolSpec],
    current_state: &BTreeSet<String>,
    goal_facts: &BTreeSet<String>,
    max_tool_rounds: u32,
    allow_mutating: bool,
) -> PlanResult {
    StatePathPlanner::plan(
        registry,
        current_state,
        goal_facts,
        max_tool_rounds as usize,
        allow_mutating,
    )
}

/// The facts the judge's observation need asks for, in the tool fact
/// vocabulary. `None` and `Clarify` need nothing a tool can fetch.
fn observation_goal(observation: ObservationNeed) -> BTreeSet<String> {
    let facts: &[&str] = match observation {
        ObservationNeed::Recall => &["recalled_memory"],
        ObservationNeed::Runtime => &["runtime_state"],
        ObservationNeed::Research => &["research_material"],
        ObservationNeed::None | ObservationNeed::Clarify => &[],
    };
    facts.iter().map(|fact| (*fact).to_owned()).collect()
}

/// Per-turn C0 bookkeeping, surfaced for inspection.
#[derive(Debug, Clone, Serialize)]
pub struct TurnC0 {
    /// Derived-lane head this turn ran under.
    pub activation_seq: u64,
    /// Memory items surfaced into the workspace.
    pub memories_surfaced: usize,
    /// Canonical drafts submitted and how many were activated.
    pub drafts_submitted: usize,
    pub drafts_activated: usize,
    /// Evidence readback and admission counts, not a claim that memory is semantically correct.
    pub memory_writeback: serde_json::Value,
    /// In-scope records the recall layer skipped because their declared
    /// validity window does not cover this turn.
    pub recall_expired_skipped: usize,
    /// Declared-path candidates offered via link traversal / shared tags.
    pub recall_link_hits: usize,
    /// Link-frame hits at least two distinct records point at (the "knot").
    pub recall_knot_hits: usize,
    pub recall_tag_hits: usize,
    /// Raw utterances the derived full-text index offered the judge beyond
    /// the bounded recent pool.
    pub recall_index_hits: usize,
    /// Surfaced records the reply actually referenced (`mark_used` count).
    pub used_marked: usize,
    /// Turn metrics recorded by the deterministic evaluator.
    pub metrics: kamimusuhi_core::c0::TurnMetrics,
}

/// Correlate an evaluated attempt with the local HTTP worker, even when two
/// organs produce identical prose or a repair reuses the same provider.
fn route_attempt(input: EvidenceId, provider: &str, attempt: u8) -> String {
    json_digest(&serde_json::json!([input, provider, attempt]))
}

/// Only dimensions the evaluator actually judged contribute. The gate is
/// a measure of first-pass suitability, not a claim of factual correctness.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteAssessment {
    pub key: String,
    pub digest: String,
    pub selected: bool,
    pub accepted: Option<bool>,
}

impl RouteAssessment {
    fn new(input: EvidenceId, provider: &str, assessment: &ResponseAssessment) -> Self {
        Self {
            key: route_attempt(input, provider, assessment.attempt),
            digest: assessment.candidate_digest.clone(),
            selected: assessment.gate.decision == Decision::Accept,
            accepted: assessed_outcome(assessment),
        }
    }
}

fn assessed_outcome(assessment: &ResponseAssessment) -> Option<bool> {
    use crate::llm_jev::{AttributionAssessment, GroundingAssessment, TaskFitAssessment};
    if assessment.gate.fallback
        || assessment.selection.fallback
        || assessment.task_fit == TaskFitAssessment::NotEvaluated
        || assessment.grounding == GroundingAssessment::NotEvaluated
        || assessment.attribution == AttributionAssessment::NotEvaluated
    {
        return None;
    }
    match assessment.gate.decision {
        Decision::Accept => Some(true),
        Decision::Retry | Decision::Reject => Some(false),
        _ => None,
    }
}

#[derive(Debug, Serialize)]
pub struct DialogueReply {
    /// Private host protocol only. No raw candidates or judge payloads.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub route_assessments: Vec<RouteAssessment>,
    pub individual_id: IndividualId,
    pub session_id: SessionId,
    pub turn_id: TurnId,
    pub input_evidence_id: EvidenceId,
    pub generated_evidence_id: EvidenceId,
    pub history_messages: usize,
    pub observed_runtime: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mio_observation: Option<serde_json::Value>,
    pub research_findings: serde_json::Value,
    pub persona_backend: PersonaBackendDescriptor,
    pub response: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub c0: Option<TurnC0>,
    /// The assembled context exactly as the backend received it. Only
    /// populated when debug-context output was requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debug_context: Option<serde_json::Value>,
    /// Secret-free Jev/LLM/core trace, populated only in debug mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub llm_jev: Option<ConversationTrace>,
    /// Tools the Persona called this turn: name, outcome, latency and the
    /// evidence ID of each full record. Summaries only — results stay in
    /// the evidence records.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<serde_json::Value>,
    /// How many host-run reference lookups fed this turn.
    #[serde(default)]
    pub reference_lookups: usize,
    /// Retained memory records that reached the workspace, by domain.
    /// Counts of what was surfaced, not of what exists.
    #[serde(default)]
    pub episodic_recalled: usize,
    #[serde(default)]
    pub relationship_recalled: usize,
    /// Raw evidence records recalled from beyond the history window.
    #[serde(default)]
    pub evidence_recalled: usize,
    /// The exploration branch this turn: whether there was anything to
    /// explore, the draw, and what it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exploration: Option<ExplorationRecord>,
    /// Present (`"proposed_pending_verification"`) when `defer_delivery` was used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_state: Option<String>,
    /// SHA-256 content digest of `response`, present on social proposals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_digest: Option<String>,
    /// Categorized social-memory summary (`conversation_context`, `self_history`, `public_knowledge`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub social_memory: Option<serde_json::Value>,
}

/// The exploration decision for one turn, as recorded in the reply and the
/// workspace context.
///
/// The opportunity: recall candidates that the deterministic baseline
/// would not have retained (no lexical overlap) and that the judge left
/// `Uncertain`. Legacy behaviour drops them. Genome connection:
/// `exploration_probability` decides, per turn, whether the individual
/// instead admits them into its workspace — an unfamiliar record that might
/// answer the question, at the cost of a wider context.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExplorationRecord {
    /// `genome_exploration` in the runtime config. When false the draw is
    /// recorded but nothing is promoted.
    pub enabled: bool,
    /// Uncertain, non-baseline candidates offered this turn. 0 = no
    /// opportunity, and no draw was made.
    pub candidates: usize,
    pub probability: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draw: Option<f64>,
    pub explored: bool,
    /// Candidates promoted to `Relevant` by exploring.
    pub promoted: usize,
}

/// Apply the exploration branch to a turn's recall judgement in place.
fn explore_uncertain_recall(
    enabled: bool,
    phenotype: &kamimusuhi_core::genome::Phenotype,
    turn_key: u64,
    candidates: &[crate::llm_jev::RecallCandidate],
    recall: &mut std::collections::BTreeMap<String, crate::llm_jev::RecallRelevance>,
) -> ExplorationRecord {
    use crate::llm_jev::RecallRelevance;
    let uncertain_new: Vec<&str> = candidates
        .iter()
        .filter(|c| !c.baseline && recall.get(&c.id) == Some(&RecallRelevance::Uncertain))
        .map(|c| c.id.as_str())
        .collect();
    if uncertain_new.is_empty() {
        return ExplorationRecord {
            enabled,
            candidates: 0,
            probability: phenotype.exploration_probability,
            draw: None,
            explored: false,
            promoted: 0,
        };
    }
    let decision = phenotype.exploration_decision(turn_key);
    let mut promoted = 0;
    if enabled && decision.explore {
        for id in &uncertain_new {
            recall.insert((*id).to_owned(), RecallRelevance::Relevant);
            promoted += 1;
        }
    }
    ExplorationRecord {
        enabled,
        candidates: uncertain_new.len(),
        probability: decision.probability,
        draw: Some(decision.draw),
        explored: enabled && decision.explore,
        promoted,
    }
}

/// Fold a 128-bit turn ID into the exploration draw key.
fn exploration_key(turn_id: TurnId) -> u64 {
    let bits = turn_id.runtime_id().as_u128();
    (bits as u64) ^ ((bits >> 64) as u64)
}

struct LanguageAttempt {
    boundary_failure: bool,
    provider_id: String,
    elapsed_ms: u64,
    result: Result<crate::llm_jev::LanguageResult, crate::llm_jev::ConversationError>,
}

/// Cancels the shared race token when it drops — on acceptance, pool
/// exhaustion, or any early error return out of the race loop.
struct CancelOnDrop {
    token: CancellationToken,
    process_workers: Vec<std::thread::JoinHandle<()>>,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.token.cancel();
        for worker in self.process_workers.drain(..) {
            // These are only host supervisors of exec providers: cancellation
            // kills/reaps their children, so no non-cooperative trait runs here.
            let _ = worker.join();
        }
    }
}

/// Per-turn fail-soft state. Once the configured decision provider proves
/// unavailable the rest of the turn decides locally instead of paying the
/// same dead-endpoint timeout for every remaining call, and every
/// degradation is recorded for the trace.
#[derive(Default)]
struct DecisionFallback {
    /// First unavailability code this turn, while any.
    code: Option<String>,
    /// `stage:CODE` entries, one per degraded stage.
    events: Vec<String>,
}

impl DecisionFallback {
    /// The provider itself failed as unavailable: adopt the governing code
    /// and mark the stage that observed it.
    fn record(&mut self, stage: &str, code: &str) {
        if self.code.is_none() {
            self.code = Some(code.to_owned());
        }
        self.push(stage);
    }

    /// `stage` was served locally under an outage another stage already
    /// proved — the provider is not re-probed once degraded.
    fn degraded(&mut self, stage: &str) {
        self.push(stage);
    }

    fn push(&mut self, stage: &str) {
        if self
            .events
            .iter()
            .any(|event| event.split(':').next() == Some(stage))
        {
            return;
        }
        let code = self.code.clone().unwrap_or_default();
        self.events.push(format!("{stage}:{code}"));
    }
}

impl LanguageAttempt {
    fn generate(
        provider_id: &str,
        provider: &dyn LanguageProvider,
        request: &crate::llm_jev::LanguageRequest,
    ) -> Self {
        let started = Instant::now();
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| provider.generate(request)))
                .unwrap_or(Err(ConversationError::Transport));
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let result = result.and_then(|mut result| {
            if result.persona.response_intent.trim().is_empty() {
                return Err(ConversationError::InvalidCandidate("EMPTY_RESPONSE"));
            }
            if result.persona.response_intent.len() > MAX_JEV_CANDIDATE_RESPONSE_BYTES {
                return Err(ConversationError::InvalidCandidate("RESPONSE_TOO_LARGE"));
            }
            // Identity and timing are supplied by the host, not by returned material.
            result.provider_id = provider_id.to_owned();
            result.latency_ms = elapsed_ms;
            Ok(result)
        });
        Self {
            boundary_failure: false,
            provider_id: provider_id.to_owned(),
            elapsed_ms,
            result,
        }
    }
}

/// Reorder only admitted first-party statements. The runtime checks every index.
pub type StatementRanker = dyn Fn(&str, &[&str], usize) -> Option<Vec<usize>> + Send + Sync;

pub struct DialogueSession {
    session_id: SessionId,
    individual_id: IndividualId,
    subject: String,
    source_id: String,
    sequence: u64,
    privacy: PrivacyConstraint,
    started: Instant,
    research: ResearchCatalog,
    /// Operator-registered read-only reference sources, consulted per turn.
    reference: Option<crate::reference::ReferenceClient>,
    /// Writer epoch, claimed lazily on the first canonical draft submission.
    /// A conversation that only reads never takes the epoch.
    writer: Option<WriterIdentity>,
    /// Emit the assembled context on each turn (`--debug-context`).
    debug_context: bool,
    /// Emit the secret-free closed-loop trace (`--debug`).
    debug_trace: bool,
    /// Conversation-side K-CORE state. This is not `KCore::tick()` state.
    core_state: ConversationCoreState,
    decision_provider: Arc<dyn DecisionProvider>,
    decision_boundary: Boundary,
    decision_locality: LocalityClass,
    provider_boundaries: BTreeMap<String, Boundary>,
    provider_timeout: Duration,
    provider_config: crate::config::RuntimeConfig,
    identity_digest: String,
    statement_ranker: Option<Arc<StatementRanker>>,
    language_providers: BTreeMap<String, Arc<dyn LanguageProvider>>,
    language_candidates: Vec<LanguageProviderCandidate>,
    last_generated_candidates: Vec<GeneratedLanguageCandidate>,
    // Kept until a successful reply takes them, or a refused turn reports
    // them without any response through the private quiet protocol.
    pub(crate) route_assessments: Vec<RouteAssessment>,
    last_generation_latency_ms: u64,
    /// The last assembled workspace, for `/context` inspection.
    last_context: Option<serde_json::Value>,
    /// Past failure resolutions the session recalls when a tool call fails
    /// (0ms, no model call). Host-supplied and bounded; the runtime never
    /// invents a resolution.
    failure_cases: Vec<FailureCase>,
    /// Dollars the session may spend on deliberation. None until the host
    /// declares a headroom, so paid tiers are de-escalated by default.
    budget_headroom_usd: f64,
}

impl DialogueSession {
    pub fn start(
        runtime: &mut Runtime,
        subject: &str,
        privacy: PrivacyConstraint,
    ) -> Result<Self, RuntimeError> {
        Self::start_with_providers(
            runtime,
            subject,
            privacy,
            Box::new(ProcessDecisionProvider::for_runtime(
                provider_worker_command()?,
                runtime.config().provider_timeout()?,
                runtime.config(),
            )?),
            None,
        )
    }

    /// Start a session with a caller-selected decision provider. This keeps
    /// Jev behind the same interface while allowing fixture and mock tests to
    /// exercise the complete loop without contacting an external service.
    pub fn start_with_decision_provider(
        runtime: &mut Runtime,
        subject: &str,
        privacy: PrivacyConstraint,
        decision_provider: Box<dyn DecisionProvider>,
    ) -> Result<Self, RuntimeError> {
        Self::start_with_providers(runtime, subject, privacy, decision_provider, None)
    }

    /// Start a session with explicit providers. The language provider is
    /// optional because production sessions construct it from the configured
    /// Persona endpoint and `KAMIMUSUHI_LLM_*` settings.
    pub fn start_with_providers(
        runtime: &mut Runtime,
        subject: &str,
        privacy: PrivacyConstraint,
        decision_provider: Box<dyn DecisionProvider>,
        language_provider_override: Option<Box<dyn LanguageProvider>>,
    ) -> Result<Self, RuntimeError> {
        if subject.is_empty()
            || subject.len() > 80
            || !subject
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(RuntimeError::Usage(
                "--subject must be 1-80 ASCII letters, digits, '.', '_' or '-'".to_owned(),
            ));
        }
        let _identity_lease = runtime.lock_identity()?;
        runtime.ensure_identity()?;
        let manifest = runtime.identity_manifest()?;
        let provider_timeout = runtime.config().provider_timeout()?;
        // Configuration and destination failures precede any interaction write.
        runtime.config().persona.check_privacy(privacy)?;
        let language_model =
            if runtime.config().persona.backend == crate::PersonaBackendKind::Embedded {
                let model = language_provider_override
                    .as_ref()
                    .ok_or_else(|| RuntimeError::PersonaConfig {
                        message: "missing embedded language organ".into(),
                    })?
                    .descriptor()
                    .name;
                if !manifest.allows_model_name(&model) {
                    return Err(RuntimeError::PersonaConfig {
                        message: "undeclared embedded language organ".into(),
                    });
                }
                model
            } else {
                let persona = runtime.config().build_persona()?;
                runtime
                    .config()
                    .persona
                    .provider
                    .as_ref()
                    .map(|provider| provider.model.clone())
                    .unwrap_or_else(|| persona.descriptor().name.clone())
            };
        let override_selected = language_provider_override.is_some();
        let language_provider = match language_provider_override {
            Some(provider) => provider,
            None => Box::new(ProcessLanguageProvider::new(
                provider_worker_command()?,
                runtime.config().clone(),
                None,
                provider_timeout,
            )) as Box<dyn LanguageProvider>,
        };
        let primary_provider = if override_selected {
            "override".to_owned()
        } else {
            std::env::var(crate::llm_jev::LLM_PROVIDER_ENV)
                .unwrap_or_else(|_| "in-process".to_owned())
        };
        let mut language_providers: BTreeMap<String, Arc<dyn LanguageProvider>> = BTreeMap::new();
        language_providers.insert(
            PRIMARY_LANGUAGE_PROVIDER_ID.to_owned(),
            Arc::from(language_provider),
        );
        let mut language_candidates = vec![LanguageProviderCandidate {
            id: PRIMARY_LANGUAGE_PROVIDER_ID.to_owned(),
            provider: primary_provider,
            model: language_model,
            endpoint: runtime.config().persona.provider.as_ref().map_or_else(
                || "in-process".to_owned(),
                |provider| public_endpoint_origin(&provider.base_url),
            ),
            telemetry: LanguageProviderTelemetry::default().snapshot(),
        }];
        if !override_selected {
            for (id, provider_config) in &runtime.config().language_providers {
                validate_language_provider_id(id)?;
                if id == PRIMARY_LANGUAGE_PROVIDER_ID {
                    return Err(RuntimeError::PersonaConfig {
                        message: "language provider id 'primary' is reserved".to_owned(),
                    });
                }
                if !privacy.admits(provider_config.locality)
                    || !language_provider_auth_available(provider_config)
                {
                    continue;
                }
                let persona = runtime.config().build_language_provider(provider_config)?;
                let model = provider_config.model.clone();
                let provider_kind = language_provider_kind(provider_config);
                let _ = persona; // validate configuration before opening a session
                let provider = ProcessLanguageProvider::new(
                    provider_worker_command()?,
                    runtime.config().clone(),
                    Some(provider_config.clone()),
                    provider_timeout,
                );
                language_providers.insert(id.clone(), Arc::new(provider));
                language_candidates.push(LanguageProviderCandidate {
                    id: id.clone(),
                    provider: provider_kind.to_owned(),
                    model,
                    endpoint: public_endpoint_origin(&provider_config.base_url),
                    telemetry: LanguageProviderTelemetry::default().snapshot(),
                });
            }
        }
        let decision_provider: Arc<dyn DecisionProvider> = Arc::from(decision_provider);
        decision_provider.set_host_timeout(provider_timeout);
        let decision_boundary = Boundary::default();
        let metadata_provider = Arc::clone(&decision_provider);
        let decision_locality = if decision_provider.is_process_isolated() {
            metadata_provider.locality()
        } else {
            decision_boundary
                .call(provider_timeout, move || metadata_provider.locality())
                .map_err(|_| ConversationError::Timeout)?
        };
        for provider in language_providers.values() {
            provider.set_host_timeout(provider_timeout);
        }
        if !privacy.admits(decision_locality) {
            return Err(RuntimeError::PersonaPrivacy {
                privacy,
                locality: decision_locality,
            });
        }
        runtime.config().persona_seed()?;
        if let Some(mio) = &runtime.config().mio {
            mio.validate()?;
        }
        let research = ResearchCatalog::bundled()?;
        let session_id = SessionId::generate(runtime.ids().as_ref());
        if runtime.store().session(session_id)?.is_some() {
            return Err(RuntimeError::IdCollision {
                kind: "session",
                id: session_id.to_string(),
            });
        }
        research.sync(runtime.store())?;
        runtime.store().open_session(NewSession {
            session_id,
            individual_id: runtime.individual_id(),
        })?;
        runtime.set_trace_base(TraceCorrelation {
            session_id: Some(session_id),
            turn_id: None,
            episode_id: None,
            ..runtime.trace().base()
        });
        runtime
            .trace()
            .record(TraceEventKind::SessionStarted, TraceCorrelation::default());
        Ok(Self {
            session_id,
            individual_id: runtime.individual_id(),
            subject: subject.to_owned(),
            source_id: format!("text-chat:{subject}"),
            sequence: 0,
            privacy,
            started: Instant::now(),
            research,
            reference: runtime
                .config()
                .reference
                .clone()
                .map(crate::reference::ReferenceClient::new),
            writer: None,
            debug_context: false,
            debug_trace: false,
            core_state: ConversationCoreState::default(),
            decision_provider,
            decision_boundary,
            decision_locality,
            provider_boundaries: language_providers
                .keys()
                .map(|id| (id.clone(), Boundary::default()))
                .collect(),
            provider_timeout,
            provider_config: runtime.config().clone(),
            identity_digest: manifest.digest,
            statement_ranker: None,
            language_providers,
            language_candidates,
            last_generated_candidates: Vec::new(),
            route_assessments: Vec::new(),
            last_generation_latency_ms: 0,
            last_context: None,
            failure_cases: Vec::new(),
            budget_headroom_usd: 0.0,
        })
    }

    /// Install a local selector without a process-global socket or environment.
    pub fn set_statement_ranker(&mut self, ranker: Arc<StatementRanker>) {
        self.statement_ranker = Some(ranker);
    }

    /// Bound each provider stage independently, including decision and repair.
    /// An expired in-process call keeps its admission slot until it actually
    /// returns; subsequent calls cannot accumulate behind it.
    pub fn set_provider_timeout(&mut self, timeout: Duration) -> Result<(), RuntimeError> {
        if timeout.is_zero() || timeout > Duration::from_secs(600) {
            return Err(RuntimeError::Usage(
                "provider timeout must be >0 and <=600 seconds".to_owned(),
            ));
        }
        self.provider_timeout = timeout;
        self.decision_provider.set_host_timeout(timeout);
        for provider in self.language_providers.values() {
            provider.set_host_timeout(timeout);
        }
        Ok(())
    }

    /// Surface the assembled workspace on each turn (`--debug-context`).
    pub fn set_debug_context(&mut self, enabled: bool) {
        self.debug_context = enabled;
    }

    /// Include the secret-free Jev/LLM/core decision trace in replies.
    pub fn set_debug_trace(&mut self, enabled: bool) {
        self.debug_trace = enabled;
    }

    /// Past failure resolutions the session recalls on a failed tool call —
    /// the 0ms recall's only source of hints. The newest [`FAILURE_CASES_MAX`]
    /// are kept; the runtime itself never writes a resolution.
    pub fn set_failure_cases(&mut self, cases: Vec<FailureCase>) {
        let keep = cases.len().min(FAILURE_CASES_MAX);
        self.failure_cases = cases[cases.len() - keep..].to_vec();
    }

    pub fn failure_cases(&self) -> &[FailureCase] {
        &self.failure_cases
    }

    /// Dollars this session may spend on deliberation. Non-positive or
    /// non-finite means none: the budget policy then de-escalates its paid
    /// tiers (delegation, deep deliberation) with an explicit reason code.
    /// The default is none — a host that wants delegation declares what it
    /// can afford.
    pub fn set_budget_headroom_usd(&mut self, usd: f64) {
        self.budget_headroom_usd = sanitize_headroom_usd(usd);
    }

    /// The tools this session may delegate, derived from its tool-server
    /// declaration: the allowed names, or the built-ins when every server
    /// tool is allowed. Empty without a tool server.
    fn delegated_tool_registry(&self) -> Vec<ToolSpec> {
        let names: Vec<String> = match &self.provider_config.tools {
            Some(tools) if !tools.allowed.is_empty() => tools.allowed.clone(),
            Some(_) => BUILTIN_TOOL_NAMES
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
            None => Vec::new(),
        };
        delegated_tool_registry(&names)
    }

    fn ensure_session_identity(&self, runtime: &Runtime) -> Result<(), RuntimeError> {
        runtime.ensure_identity()?;
        if runtime.identity_manifest()?.digest != self.identity_digest {
            return Err(crate::identity_gate::GateError::Blocked("SESSION_IDENTITY_STALE").into());
        }
        Ok(())
    }

    /// Latest attempt metadata remains available even when Jev rejects or fails.
    pub fn last_generated_candidates(&self) -> &[GeneratedLanguageCandidate] {
        &self.last_generated_candidates
    }

    pub fn last_generation_latency_ms(&self) -> u64 {
        self.last_generation_latency_ms
    }

    /// The workspace assembled for the most recent turn, as inspectable JSON.
    pub fn last_context(&self) -> Option<&serde_json::Value> {
        self.last_context.as_ref()
    }

    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    pub fn subject(&self) -> &str {
        &self.subject
    }

    pub fn turn_count(&self) -> u64 {
        self.sequence
    }

    /// Return the subject-scoped conversation history for a frontend that
    /// needs to restore its transcript without taking ownership of the
    /// canonical store.  This is display/context data, not durable persona
    /// state.
    pub fn history_for_display(
        &self,
        runtime: &Runtime,
    ) -> Result<Vec<ConversationMessage>, RuntimeError> {
        let operative = c0::operative(runtime)?;
        self.history(runtime, operative.view.params.retrieval.history_messages)
    }

    /// Add or replace an operator-registered language organ for subsequent
    /// turns. The provider is usable only when the session privacy scope
    /// admits its declared locality; registration itself remains a config/UI
    /// concern and may be retained for a later unconstrained session.
    pub fn set_language_provider(
        &mut self,
        id: &str,
        provider_config: &crate::config::PersonaProviderConfig,
    ) -> Result<(), RuntimeError> {
        validate_language_provider_id(id)?;
        if id == PRIMARY_LANGUAGE_PROVIDER_ID {
            return Err(RuntimeError::PersonaConfig {
                message: "language provider id 'primary' is reserved".to_owned(),
            });
        }
        // A live session may only reattach the declaration it captured at
        // creation. New model/prompt declarations require review and a new
        // session; changing only the process cannot bypass FI3.
        let declared = self.provider_config.language_providers.get(id);
        if declared.and_then(|value| serde_json::to_value(value).ok())
            != serde_json::to_value(provider_config).ok()
        {
            return Err(crate::identity_gate::GateError::Blocked(
                "SESSION_PROVIDER_DECLARATION_CHANGED",
            )
            .into());
        }
        let _provider = provider_config.build_persona()?;
        self.provider_boundaries
            .insert(id.to_owned(), Boundary::default());
        self.language_providers.remove(id);
        self.language_candidates
            .retain(|candidate| candidate.id != id);
        if self.privacy.admits(provider_config.locality)
            && language_provider_auth_available(provider_config)
        {
            let model = provider_config.model.clone();
            let provider_kind = language_provider_kind(provider_config);
            self.language_providers.insert(
                id.to_owned(),
                Arc::new(ProcessLanguageProvider::new(
                    provider_worker_command()?,
                    {
                        let mut config = self.provider_config.clone();
                        // Dynamic UI organs previously had no tool access or
                        // avatar overlay. Preserve that boundary.
                        config.tools = None;
                        config.avatar_name = None;
                        config.avatar_aliases.clear();
                        config.avatar_self_description = None;
                        config
                    },
                    Some(provider_config.clone()),
                    self.provider_timeout,
                )),
            );
            self.language_candidates.push(LanguageProviderCandidate {
                id: id.to_owned(),
                provider: provider_kind.to_owned(),
                model,
                endpoint: public_endpoint_origin(&provider_config.base_url),
                telemetry: LanguageProviderTelemetry::default().snapshot(),
            });
        }
        Ok(())
    }

    /// Trusted embedding/test injection boundary: the host supplying executable
    /// Rust provider code is responsible for its declaration. This is not a
    /// configuration or remote-input API.
    /// Register an in-process language organ directly, bypassing the
    /// operator-config path used by `set_language_provider`. Tests and
    /// offline harnesses use this to attach scripted organs; the provider
    /// joins the same anonymous race, telemetry accounting and evidence
    /// binding as configured endpoints.
    pub fn add_language_provider(
        &mut self,
        id: &str,
        provider: Arc<dyn LanguageProvider>,
    ) -> Result<(), RuntimeError> {
        validate_language_provider_id(id)?;
        if id == PRIMARY_LANGUAGE_PROVIDER_ID {
            return Err(RuntimeError::PersonaConfig {
                message: "language provider id 'primary' is reserved".to_owned(),
            });
        }
        provider.set_host_timeout(self.provider_timeout);
        let boundary = Boundary::default();
        let metadata_provider = Arc::clone(&provider);
        let descriptor = boundary
            .call(self.provider_timeout, move || {
                metadata_provider.descriptor()
            })
            .map_err(|_| ConversationError::Timeout)?;
        self.provider_boundaries.insert(id.to_owned(), boundary);
        self.language_providers.insert(id.to_owned(), provider);
        self.language_candidates
            .retain(|candidate| candidate.id != id);
        self.language_candidates.push(LanguageProviderCandidate {
            id: id.to_owned(),
            provider: descriptor.kind,
            model: descriptor.name,
            endpoint: "in-process".to_owned(),
            telemetry: LanguageProviderTelemetry::default().snapshot(),
        });
        Ok(())
    }

    /// Remove an operator-registered language organ from subsequent turns.
    pub fn remove_language_provider(&mut self, id: &str) -> Result<(), RuntimeError> {
        if id == PRIMARY_LANGUAGE_PROVIDER_ID {
            return Err(RuntimeError::PersonaConfig {
                message: "the primary language provider cannot be removed".to_owned(),
            });
        }
        self.language_providers.remove(id);
        self.provider_boundaries.remove(id);
        self.language_candidates
            .retain(|candidate| candidate.id != id);
        Ok(())
    }

    /// Secret-free provider observations for the desktop connection panel.
    pub fn language_provider_telemetry(
        &self,
    ) -> BTreeMap<String, LanguageProviderTelemetrySnapshot> {
        self.language_candidates
            .iter()
            .map(|candidate| (candidate.id.clone(), candidate.telemetry.clone()))
            .collect()
    }

    /// Start every admitted language organ concurrently and return results in
    /// completion order. Each per-organ request clone carries the shared
    /// cancellation token so organs that can abort early observe the race
    /// closing; the caller drains whatever finished after acceptance as
    /// `late_candidates` rather than dropping it unobserved.
    fn start_language_race(
        &self,
        request: &crate::llm_jev::LanguageRequest,
        cancellation: &CancellationToken,
    ) -> (
        mpsc::Receiver<LanguageAttempt>,
        usize,
        Vec<std::thread::JoinHandle<()>>,
    ) {
        let (tx, rx) = mpsc::channel();
        let count = self.language_providers.len();
        let mut process_workers = Vec::new();
        for (provider_id, provider) in &self.language_providers {
            let isolated = provider.is_process_isolated();
            let tx = tx.clone();
            let provider_id = provider_id.clone();
            let provider = Arc::clone(provider);
            let mut request = request.clone();
            request.cancellation = Some(cancellation.clone());
            request.route_attempt = Some(route_attempt(
                request.persona_input.input.evidence_id,
                &provider_id,
                0,
            ));
            let failure_tx = tx.clone();
            let failure_id = provider_id.clone();
            let completed_id = provider_id.clone();
            let job = move || LanguageAttempt::generate(&provider_id, provider.as_ref(), &request);
            let sink =
                move |result: Result<LanguageAttempt, crate::provider_boundary::BoundaryError>| {
                    let attempt = result.unwrap_or(LanguageAttempt {
                        boundary_failure: true,
                        provider_id: completed_id,
                        elapsed_ms: 0,
                        result: Err(ConversationError::Timeout),
                    });
                    let _ = tx.send(attempt);
                };
            let boundary = &self.provider_boundaries[&failure_id];
            let spawned = if isolated {
                boundary
                    .try_spawn_joinable_into(job, sink)
                    .map(|handle| process_workers.push(handle))
            } else {
                boundary.try_spawn_into(job, sink)
            };
            if spawned.is_err() {
                let _ = failure_tx.send(LanguageAttempt {
                    boundary_failure: true,
                    provider_id: failure_id,
                    elapsed_ms: 0,
                    result: Err(ConversationError::Timeout),
                });
            }
        }
        drop(tx);
        (rx, count, process_workers)
    }

    /// Telemetry plus a secret-free record for one attempt. Late attempts are
    /// kept out of `last_generated_candidates` so the assessed pool and the
    /// observable stragglers stay distinct.
    fn attempt_record(
        &mut self,
        attempt: &LanguageAttempt,
        attempt_index: u8,
    ) -> GeneratedLanguageCandidate {
        let (response_bytes, response_digest, error_code) = match &attempt.result {
            Ok(result) => {
                self.record_provider_success(&attempt.provider_id, attempt.elapsed_ms);
                let response = &result.persona.response_intent;
                (
                    Some(response.len()),
                    Some(content_digest(response.as_bytes())),
                    None,
                )
            }
            Err(error) => {
                // A race-cancelled attempt is not a provider fault: record the
                // attempt for observability but keep the advisory telemetry —
                // the success rate Jev sees — free of our own aborts.
                if !attempt.boundary_failure && !matches!(error, ConversationError::Cancelled) {
                    self.record_provider_failure(
                        &attempt.provider_id,
                        attempt.elapsed_ms,
                        error.code(),
                    );
                }
                (None, None, Some(error.code().to_owned()))
            }
        };
        let metadata = self
            .language_candidates
            .iter()
            .find(|candidate| candidate.id == attempt.provider_id)
            .expect("generated provider is registered");
        GeneratedLanguageCandidate {
            id: attempt.provider_id.clone(),
            attempt: attempt_index,
            provider: attempt.result.as_ref().map_or_else(
                |_| metadata.provider.clone(),
                |result| result.provider.clone(),
            ),
            model: metadata.model.clone(),
            latency_ms: attempt.elapsed_ms,
            response_bytes,
            response_digest,
            error_code,
            telemetry: metadata.telemetry.clone(),
        }
    }

    fn record_language_attempt(&mut self, attempt: &LanguageAttempt, attempt_index: u8) {
        let record = self.attempt_record(attempt, attempt_index);
        self.last_generated_candidates.push(record);
    }

    fn record_provider_success(&mut self, provider_id: &str, latency_ms: u64) {
        if let Some(candidate) = self
            .language_candidates
            .iter_mut()
            .find(|candidate| candidate.id == provider_id)
        {
            let mut telemetry = LanguageProviderTelemetry {
                calls: candidate.telemetry.calls,
                successes: candidate.telemetry.successes,
                failures: candidate.telemetry.failures,
                last_latency_ms: candidate.telemetry.last_latency_ms,
                ewma_latency_ms: candidate.telemetry.ewma_latency_ms,
                last_error: candidate.telemetry.last_error.clone(),
            };
            telemetry.record_success(latency_ms);
            candidate.telemetry = telemetry.snapshot();
        }
    }

    fn record_provider_failure(&mut self, provider_id: &str, latency_ms: u64, error_code: &str) {
        if let Some(candidate) = self
            .language_candidates
            .iter_mut()
            .find(|candidate| candidate.id == provider_id)
        {
            let mut telemetry = LanguageProviderTelemetry {
                calls: candidate.telemetry.calls,
                successes: candidate.telemetry.successes,
                failures: candidate.telemetry.failures,
                last_latency_ms: candidate.telemetry.last_latency_ms,
                ewma_latency_ms: candidate.telemetry.ewma_latency_ms,
                last_error: candidate.telemetry.last_error.clone(),
            };
            telemetry.record_failure(latency_ms, error_code);
            candidate.telemetry = telemetry.snapshot();
        }
    }

    fn generate_language(
        &mut self,
        provider_id: &str,
        request: &crate::llm_jev::LanguageRequest,
    ) -> Result<crate::llm_jev::LanguageResult, RuntimeError> {
        let provider = self.language_providers.get(provider_id).ok_or_else(|| {
            RuntimeError::Conversation(crate::llm_jev::ConversationError::InvalidDecision(
                "selected language provider is not registered".to_owned(),
            ))
        })?;
        let provider = Arc::clone(provider);
        let id = provider_id.to_owned();
        let mut request = request.clone();
        request.route_attempt = Some(route_attempt(
            request.persona_input.input.evidence_id,
            provider_id,
            1,
        ));
        let started = Instant::now();
        let attempt_result = if provider.is_process_isolated() {
            Ok(LanguageAttempt::generate(&id, provider.as_ref(), &request))
        } else {
            self.provider_boundaries[provider_id].call(self.provider_timeout, move || {
                LanguageAttempt::generate(&id, provider.as_ref(), &request)
            })
        };
        let attempt = attempt_result.unwrap_or_else(|_| LanguageAttempt {
            boundary_failure: true,
            provider_id: provider_id.to_owned(),
            elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            result: Err(ConversationError::Timeout),
        });
        self.record_language_attempt(&attempt, 1);
        attempt.result.map_err(RuntimeError::Conversation)
    }

    /// Assess a ready batch through the configured decision provider. When
    /// the provider cannot answer at all (`ConversationError::is_unavailable`)
    /// the turn degrades to the local rule-based gate — marked `fallback` on
    /// the result and recorded in the trace. Once one call has degraded this
    /// turn, later calls go straight to the local gate rather than paying the
    /// same dead-endpoint timeout again. An answer that arrived but failed
    /// validation still fails closed.
    fn assess_language_responses(
        &self,
        request: &crate::llm_jev::LanguageRequest,
        results: &[LanguageResult],
        evidence: &DecisionEvidence,
        usage_candidates: &[String],
        fallback: &mut DecisionFallback,
    ) -> Result<(ResponseAssessment, usize), RuntimeError> {
        let telemetry = self.language_provider_telemetry();
        let candidate_ids = results
            .iter()
            .map(|result| {
                self.language_candidates
                    .iter()
                    .position(|candidate| candidate.id == result.provider_id)
                    .map(|index| format!("candidate-{index}"))
                    .ok_or_else(|| {
                        ConversationError::InvalidDecision(
                            "response provider has no anonymous candidate identity".to_owned(),
                        )
                    })
            })
            .collect::<Result<Vec<_>, ConversationError>>()?;
        let candidates = results
            .iter()
            .enumerate()
            .map(|(index, result)| LanguageResponseCandidate {
                id: candidate_ids[index].clone(),
                provider: result.provider.clone(),
                model: result.model.clone(),
                latency_ms: result.latency_ms,
                response_bytes: result.persona.response_intent.len(),
                response_digest: content_digest(result.persona.response_intent.as_bytes()),
                response: result.persona.response_intent.clone(),
                telemetry: telemetry[&result.provider_id].clone(),
            })
            .collect();
        let attempts: BTreeMap<String, u8> = results
            .iter()
            .enumerate()
            .map(|(index, result)| {
                let digest = content_digest(result.persona.response_intent.as_bytes());
                let attempt = self
                    .last_generated_candidates
                    .iter()
                    .rev()
                    .find(|candidate| {
                        candidate.id == result.provider_id
                            && candidate.error_code.is_none()
                            && candidate.response_digest.as_deref() == Some(digest.as_str())
                    })
                    .ok_or_else(|| {
                        ConversationError::InvalidDecision(
                            "candidate attempt is missing".to_owned(),
                        )
                    })?;
                Ok((candidate_ids[index].clone(), attempt.attempt))
            })
            .collect::<Result<_, ConversationError>>()?;
        let assessment_request = ResponseAssessmentRequest {
            selection: LanguageResponseSelectionRequest {
                user_text: request.user_text.clone(),
                speech_act: request.speech_act.clone(),
                state: request.core_state.clone(),
                candidates,
            },
            evidence: evidence.clone(),
            attempts: attempts.clone(),
            usage_candidates: usage_candidates.to_vec(),
        };
        let assessment = match fallback.code.clone() {
            Some(code) => {
                fallback.degraded("assess_responses");
                local_assessment(&assessment_request, &code)?
            }
            None => {
                let result = {
                    let provider = Arc::clone(&self.decision_provider);
                    let request = assessment_request.clone();
                    if provider.is_process_isolated() {
                        provider.assess_responses(&request)
                    } else {
                        self.decision_boundary
                            .call(self.provider_timeout, move || {
                                provider.assess_responses(&request)
                            })
                            .unwrap_or(Err(ConversationError::Timeout))
                    }
                };
                match result {
                    Ok(assessment) => {
                        // A provider-claimed fallback is still refused: the remote
                        // must not lower its own authority. Session-built
                        // degradation is the only marked fallback that binds here.
                        if assessment.selection.fallback || assessment.gate.fallback {
                            return Err(ConversationError::DecisionUnavailable(
                                "Jev fallback is not allowed for response assessment".to_owned(),
                            )
                            .into());
                        }
                        assessment
                    }
                    Err(error) if error.is_unavailable() => {
                        let code = error.code().to_owned();
                        let assessment = local_assessment(&assessment_request, &code)?;
                        fallback.record("assess_responses", &code);
                        assessment
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        };
        let selected_index = candidate_ids
            .iter()
            .position(|id| id == &assessment.selection.provider_id)
            .ok_or_else(|| {
                ConversationError::InvalidDecision(
                    "selected anonymous response candidate is not available".to_owned(),
                )
            })?;
        let selected = &results[selected_index];
        if assessment.candidate_id != candidate_ids[selected_index]
            || assessment.candidate_digest
                != content_digest(selected.persona.response_intent.as_bytes())
            || assessment.evidence_digest != evidence.snapshot_digest
            || attempts.get(&candidate_ids[selected_index]) != Some(&assessment.attempt)
        {
            return Err(ConversationError::InvalidDecision(
                "response assessment does not match the current candidate and evidence".to_owned(),
            )
            .into());
        }
        Ok((assessment, selected_index))
    }

    /// The writer cache, for reflection cycles run inside this session.
    pub fn writer_cache(&mut self) -> &mut Option<WriterIdentity> {
        &mut self.writer
    }

    /// `emit` must return only after the output surface has accepted/flushed
    /// the response. This is delivery to that surface, not human acknowledgement.
    pub fn turn(
        &mut self,
        runtime: &mut Runtime,
        text: &str,
        emit: impl FnOnce(&DialogueReply) -> std::io::Result<()>,
    ) -> Result<DialogueReply, RuntimeError> {
        self.turn_with_social(
            runtime,
            text,
            crate::social::TurnSocialOptions::default(),
            emit,
        )
    }

    /// Run one dialogue or social-embodiment turn.
    ///
    /// When `social.defer_delivery` is true, generation and evaluation complete
    /// and a `PendingSocialProposal` is persisted without recording `AgentUtterance`,
    /// warming memories, or submitting C0 drafts until `social::verify_delivery`.
    pub fn turn_with_social(
        &mut self,
        runtime: &mut Runtime,
        text: &str,
        social: crate::social::TurnSocialOptions,
        emit: impl FnOnce(&DialogueReply) -> std::io::Result<()>,
    ) -> Result<DialogueReply, RuntimeError> {
        self.route_assessments.clear();
        let _identity_lease = runtime.lock_identity()?;
        self.ensure_session_identity(runtime)?;
        let manifest = runtime.identity_manifest()?;
        let mut context = runtime.identity_context().clone();
        if context.is_null() {
            context = serde_json::json!({});
        }
        context["model_hashes"] = serde_json::json!(manifest.allowed_model_hashes);
        for provider in self.language_providers.values() {
            provider.set_identity_context(context.clone());
        }
        self.decision_provider.set_identity_context(context);
        let turn_started = Instant::now();
        self.last_generated_candidates.clear();
        self.last_generation_latency_ms = 0;
        if runtime.individual_id() != self.individual_id {
            return Err(RuntimeError::Usage(
                "dialogue belongs to another individual".to_owned(),
            ));
        }
        if text.trim().is_empty() || text.len() > MAX_INPUT_BYTES {
            return Err(RuntimeError::Usage(format!(
                "input must be nonempty and at most {MAX_INPUT_BYTES} UTF-8 bytes"
            )));
        }
        runtime.config().persona.check_privacy(self.privacy)?;
        if !self.privacy.admits(self.decision_locality) {
            return Err(RuntimeError::PersonaPrivacy {
                privacy: self.privacy,
                locality: self.decision_locality,
            });
        }
        for id in self.language_providers.keys() {
            if let Some(config) = runtime.config().language_providers.get(id)
                && !self.privacy.admits(config.locality)
            {
                return Err(RuntimeError::PersonaPrivacy {
                    privacy: self.privacy,
                    locality: config.locality,
                });
            }
        }
        let backend = self
            .language_providers
            .get(PRIMARY_LANGUAGE_PROVIDER_ID)
            .expect("primary language provider is always registered")
            .descriptor();
        let is_public = social
            .social_context
            .as_ref()
            .is_some_and(|ctx| ctx.visibility == crate::social::SocialVisibility::Public);
        let effective_source_id = match social.social_context.as_ref() {
            Some(ctx) if ctx.visibility == crate::social::SocialVisibility::Public => {
                format!("text:{}:public:{}", self.subject, ctx.channel_id)
            }
            _ => self.source_id.clone(),
        };
        // The operative view in force this turn: retrieval knobs, conversation
        // policy and the self model all come from the derived lane's head.
        let operative = c0::operative(runtime)?;
        let self_context = crate::self_context::prepare(runtime, &operative.view.self_model)?;
        // Genome connection: `cognition.working_memory_span` scales how much
        // conversation history this turn replays. The lane's parameter is
        // untouched; only this turn's window is scaled.
        let history_window = runtime
            .phenotype()
            .history_messages(operative.view.params.retrieval.history_messages);
        let history = self.history_for_source(runtime, &effective_source_id, history_window)?;
        let turn_id = TurnId::generate(runtime.ids().as_ref());
        let pending_writeback = if social.defer_delivery {
            None
        } else {
            Some(crate::memory_writeback::begin(
                runtime,
                self.session_id,
                turn_id,
            )?)
        };
        runtime.store().record_turn(NewTurn {
            turn_id,
            session_id: self.session_id,
            individual_id: self.individual_id,
            sequence: self.sequence,
        })?;
        let sequence = self.sequence;
        self.sequence += 1;
        runtime.set_trace_base(TraceCorrelation {
            session_id: Some(self.session_id),
            turn_id: Some(turn_id),
            episode_id: None,
            ..runtime.trace().base()
        });
        runtime
            .trace()
            .record(TraceEventKind::TurnStarted, TraceCorrelation::default());
        let input_evidence_id = if let Some(initiative) = &social.initiative {
            self.append_with_source(
                runtime,
                turn_id,
                EvidenceKind::SystemEvent,
                OriginClass::Observed,
                serde_json::json!({
                    "event": "social_initiative_observed",
                    "initiative": initiative,
                    "discord": social.social_context,
                }),
                &effective_source_id,
                RetentionClass::Standard,
                &BTreeSet::new(),
            )?
        } else {
            let (payload, retention) = match &social.social_context {
                Some(ctx) => (
                    serde_json::json!({"text": text, "discord": ctx}),
                    if ctx.is_operator {
                        RetentionClass::Standard
                    } else {
                        RetentionClass::Ephemeral
                    },
                ),
                None => (serde_json::json!({"text": text}), RetentionClass::Standard),
            };
            self.append_with_source(
                runtime,
                turn_id,
                EvidenceKind::UserUtterance,
                OriginClass::Reported,
                payload,
                &effective_source_id,
                retention,
                &BTreeSet::new(),
            )?
        };
        let current_input = CurrentInput {
            evidence_id: input_evidence_id,
            text: text.to_owned(),
        };
        // Retrieval is subject-bound everywhere: relationship and episodic
        // records are scoped to this interlocutor, and recalled evidence is
        // filtered to this channel's source id.
        let mut exclude: BTreeSet<EvidenceId> = history.iter().map(|m| m.evidence_id).collect();
        exclude.insert(input_evidence_id);
        // Genome connection: `temperament.curiosity` widens or narrows how
        // many episodic / evidence candidates this turn recalls. The C0 lane's
        // params are not rewritten; only this turn's retrieval view is scaled.
        let recall_params = scale_recall_params(&operative.view.params, &runtime.phenotype());
        // Catch the derived utterance index up with evidence appended since
        // the last turn, so recall can reach past the bounded recent pool.
        // Bounded per turn; a backlog drains over the following turns. This
        // writes only the derived index tables, and a failure here leaves
        // recall on its other lanes rather than failing the turn.
        let index_sync = (recall_params.retrieval.utterance_index_top_k > 0
            && recall_params.retrieval.evidence_top_k > 0)
            .then(|| {
                runtime
                    .store()
                    .utterance_index_sync(UTTERANCE_INDEX_SYNC_ROWS)
            });
        let ranker: Option<&StatementRanker> =
            if social.social_context.is_some() || self.privacy != PrivacyConstraint::LocalOnly {
                None
            } else if let Some(ranker) = &self.statement_ranker {
                Some(ranker.as_ref())
            } else if std::env::var("KAMIMUSUHI_FUSION_STATEMENTS").as_deref() == Ok("1") {
                Some(&kamimusuhi_statements::selector::order)
            } else {
                None
            };
        let recall_pool = RecallPool::load_for_dialogue(
            runtime.store(),
            self.individual_id,
            &self.subject,
            &effective_source_id,
            text,
            &recall_params,
            &exclude,
            runtime.now(),
            ranker,
        )?;
        let (mut memories, mut recalled_evidence) = recall_pool.baseline();
        if is_public {
            filter_public_memory_scope(runtime.store(), &mut memories, &mut recalled_evidence)?;
        }
        let head = runtime.head()?;
        // The individual's own working notes: the newest `self_notes_max`
        // from the bounded file beside the store, staged under their own
        // domain so they arrive marked self-authored — never canonical
        // evidence, memory or seed. The lane reads its unscaled param.
        let self_notes = crate::self_context::working_notes(
            runtime,
            operative.view.params.retrieval.self_notes_max,
        )?;
        let mut workspace = WorkspaceBuilder::new(self.individual_id, runtime.now())
            .with_continuity(&head)
            .with_current_input(&current_input)
            .with_memories(&memories)
            .with_self_state(&self_context.snapshot)
            .with_active_policy(&operative.view.params, operative.activation_seq)
            .with_recalled_evidence(&recalled_evidence)
            .with_self_notes(&self_notes)
            .build();
        let mio = runtime
            .config()
            .mio
            .as_ref()
            .map(|binding| binding.observe(runtime.clocks().wall.as_ref()));
        let mio_context = if let Some(observation) = &mio {
            let value = serde_json::json!(observation);
            let evidence_id = self.append(
                runtime,
                turn_id,
                EvidenceKind::SystemEvent,
                OriginClass::Observed,
                serde_json::json!({"event": "mio_observed", "observation": value}),
            )?;
            Some(serde_json::json!({"evidence_id": evidence_id, "observation": value}))
        } else {
            None
        };
        // Reuse this turn's already validated MIO snapshot for recall cues.
        let mut research_query = text.to_owned();
        if ["mio", "状態", "調子", "個体"]
            .iter()
            .any(|term| text.to_lowercase().contains(term))
            && let Some(observation) = &mio
        {
            research_query.push_str(observation.research_topics());
        }
        let mut research_context =
            serde_json::json!(self.research.context(runtime.store(), &research_query)?);
        let recalled = research_context["selected"].as_array().map_or(0, Vec::len);
        if recalled > 0 {
            let evidence_id = self.append(
                runtime,
                turn_id,
                EvidenceKind::LibraryExcerpt,
                OriginClass::Reported,
                serde_json::json!({"event": "research_recalled", "context": research_context}),
            )?;
            research_context["evidence_id"] = serde_json::json!(evidence_id);
        }
        // Host-run consultation of registered reference sources. Best-effort:
        // an unavailable source yields recorded errors, never a failed turn.
        let mut reference_context = self.reference.as_mut().and_then(|r| r.consult(text));
        if let Some(material) = &mut reference_context
            && material["lookups"]
                .as_array()
                .is_some_and(|l| !l.is_empty())
        {
            let evidence_id = self.append(
                runtime,
                turn_id,
                EvidenceKind::LibraryExcerpt,
                OriginClass::Reported,
                serde_json::json!({"event": "reference_consulted", "material": material.clone()}),
            )?;
            material["evidence_id"] = serde_json::json!(evidence_id);
        }
        let core_state = ConversationCoreState::for_input(&self.core_state, sequence, text);
        let mut observed = serde_json::json!({
            "observed_at": runtime.now(),
            "individual_id": self.individual_id,
            "continuity_generation": head.generation.0,
            "session_turn": sequence + 1,
            "session_uptime_seconds": self.started.elapsed().as_secs(),
            "os": std::env::consts::OS,
            "architecture": std::env::consts::ARCH,
            "interface": "text",
            "history_messages_available": history.len(),
            "retained_memory_records_available": memories.len(),
            "research_findings_recalled": recalled,
            "conversation_core_state": core_state.clone(),
            "speech_output": "not_connected",
            "body_sensors": "not_connected_to_this_interface",
            "experimental_neural_state": match mio.as_ref().map(|m| m.connection.as_str()) {
                Some("connected") => "recorded_mio_evaluations_only",
                Some(_) => "mio_unavailable",
                None => "not_connected_to_this_interface",
            }
        });
        let mut input = PersonaTurnInput::with_workspace(
            TurnContext {
                individual_id: self.individual_id,
                session_id: self.session_id,
                turn_id,
            },
            current_input,
            &workspace,
            SessionWorkingState {
                turn_sequence: sequence,
                resumed: sequence == 0 && !history.is_empty(),
                delegations: 0,
            },
        );
        if let Some(seed) = runtime.config().persona_seed()? {
            input.envelope = input.envelope.with_seed(seed);
        }
        input.envelope.continuity_context = Some(crate::self_context::index(
            runtime,
            &self.subject,
            &self_context,
            Some(turn_id),
        )?);
        input.envelope.conversation_history = history.clone();
        input.envelope.observed_runtime = Some(observed.clone());
        input.envelope.mio_observation = mio_context.clone();
        input.envelope.research_findings = Some(research_context.clone());
        input.envelope.reference_material = reference_context.clone();
        input.envelope.conversation_core =
            Some(serde_json::to_value(&core_state).map_err(|error| {
                RuntimeError::Conversation(crate::llm_jev::ConversationError::Serialization(
                    error.to_string(),
                ))
            })?);
        let preparation_evidence = decision_evidence(&input)?;
        let preparation_request = TurnPreparationRequest {
            invocation: DecisionRequest {
                kind: DecisionKind::InvocationGate,
                user_text: text.to_owned(),
                speech_act: core_state.speech_act.clone(),
                required_information: required_information(&core_state),
                candidate_response: None,
                candidate_digest: None,
                state: core_state.clone(),
            },
            evidence: preparation_evidence.clone(),
            recall_candidates: recall_pool.candidates(),
        };
        let mut decision_fallback = DecisionFallback::default();
        // Fail-soft: a decision provider that cannot answer at all degrades
        // the turn to the local rule-based gate — the same mode an
        // unconfigured deployment runs — rather than hanging or dropping the
        // turn. The degraded result is marked `fallback` and traced. A
        // provider that answered with an invalid contract stays fail-closed.
        let preparation_result = {
            let provider = Arc::clone(&self.decision_provider);
            let request = preparation_request.clone();
            if provider.is_process_isolated() {
                provider.prepare_turn(&request)
            } else {
                self.decision_boundary
                    .call(self.provider_timeout, move || {
                        provider.prepare_turn(&request)
                    })
                    .unwrap_or(Err(ConversationError::Timeout))
            }
        };
        let mut preparation = match preparation_result {
            Ok(preparation) => preparation,
            Err(error) if error.is_unavailable() => {
                let code = error.code().to_owned();
                let mut degraded = RuleBasedDecisionProvider.prepare_turn(&preparation_request)?;
                degraded.invocation.fallback = true;
                degraded.invocation.fallback_reason = Some(code.clone());
                decision_fallback.record("prepare_turn", &code);
                degraded
            }
            Err(error) => return Err(error.into()),
        };
        if preparation.evidence_digest != preparation_evidence.snapshot_digest {
            return Err(ConversationError::InvalidDecision(
                "preparation does not match the current evidence".to_owned(),
            )
            .into());
        }
        let invocation_gate = preparation.invocation.clone();
        if invocation_gate.fallback && decision_fallback.code.is_none() {
            return Err(ConversationError::DecisionUnavailable(
                "Jev fallback is not allowed for turn preparation".to_owned(),
            )
            .into());
        }
        if !matches!(
            invocation_gate.decision,
            Decision::Speak | Decision::ObserveMore
        ) || (matches!(invocation_gate.decision, Decision::ObserveMore)
            && matches!(preparation.observation, ObservationNeed::None))
        {
            self.core_state = core_state;
            return Err(ConversationError::GateRefused(
                invocation_gate.decision.as_str().to_owned(),
            )
            .into());
        }
        // Genome connection: the exploration branch. Runs after the judge so
        // an explicit Relevant/Irrelevant verdict is never overridden; only
        // what the judge could not decide is up to the individual's disposition.
        let exploration = explore_uncertain_recall(
            runtime.config().genome_exploration,
            &runtime.phenotype(),
            exploration_key(turn_id),
            &preparation_request.recall_candidates,
            &mut preparation.recall,
        );
        (memories, recalled_evidence) = recall_pool.apply(&preparation.recall)?;
        if is_public {
            filter_public_memory_scope(runtime.store(), &mut memories, &mut recalled_evidence)?;
        }
        let recall_stats = recall_pool.stats();
        runtime.trace().record_with(
            TraceEventKind::MemoryRetrieved,
            TraceCorrelation::default(),
            serde_json::json!({
                "memories_surfaced": memories.len(),
                "evidence_recalled": recalled_evidence.len(),
                "expired_skipped": recall_stats.expired_skipped,
                "declared_link_hits": recall_stats.link_hits,
                "declared_knot_hits": recall_stats.knot_hits,
                "declared_tag_hits": recall_stats.tag_hits,
            }),
        );
        // Rebuild the actual language workspace from the chosen original
        // records, preserving their types and provenance. No memory is written.
        workspace = WorkspaceBuilder::new(self.individual_id, runtime.now())
            .with_continuity(&head)
            .with_current_input(&input.input)
            .with_memories(&memories)
            .with_self_state(&self_context.snapshot)
            .with_active_policy(&operative.view.params, operative.activation_seq)
            .with_recalled_evidence(&recalled_evidence)
            .with_self_notes(&self_notes)
            .build();
        let selected = PersonaEnvelope::from_workspace(&workspace, input.envelope.session);
        input.envelope.relationship = selected.relationship;
        input.envelope.episodic = selected.episodic;
        input.envelope.recalled_evidence = selected.recalled_evidence;
        input.envelope.self_notes = selected.self_notes;
        observed["retained_memory_records_available"] = serde_json::json!(memories.len());
        if matches!(preparation.observation, ObservationNeed::Runtime) {
            // One bounded local refresh. No sensor or cloud polling is implied.
            observed["observed_at"] = serde_json::json!(runtime.now());
            observed["session_uptime_seconds"] =
                serde_json::json!(self.started.elapsed().as_secs());
        }
        input.envelope.observed_runtime = Some(observed.clone());
        input.envelope.response_guidance = observation_guidance(
            preparation.observation,
            !memories.is_empty() || !recalled_evidence.is_empty(),
            recalled > 0,
        );
        // The turn's cognitive budget and delegated tool plan, derived
        // deterministically from what the turn observes. Nothing here calls
        // a model or binds the backend's own tool loop: it is the contract
        // the trace, the repair round and any delegated agent read. The
        // planner may spend at most the budget's tool rounds, and may offer
        // mutating tools only once the tier earned delegation — never an
        // identity-protected one, at any tier.
        let tool_registry = self.delegated_tool_registry();
        let signals = TurnSignals {
            input_chars: text.chars().count(),
            context_items: history.len() + memories.len() + recalled_evidence.len(),
            uncertain_candidates: preparation
                .recall
                .values()
                .filter(|relevance| **relevance == RecallRelevance::Uncertain)
                .count(),
            judged_candidates: preparation.recall.len(),
            tool_needed: !tool_registry.is_empty()
                || matches!(
                    preparation.observation,
                    ObservationNeed::Research | ObservationNeed::Runtime
                ),
            privacy_sensitive: self.privacy != PrivacyConstraint::Unconstrained,
            decision_degraded: decision_fallback.code.is_some(),
            budget_headroom_usd: self.budget_headroom_usd,
        };
        let budget = turn_budget(&signals);
        let allow_mutating =
            budget.tier >= DeliberationTier::Delegated && !budget.budget.privacy_local_only;
        let delegated_menu = delegated_menu(&tool_registry, allow_mutating);
        let delegated_plan = plan_delegated_menu(
            &tool_registry,
            &BTreeSet::new(),
            &observation_goal(preparation.observation),
            budget.budget.max_tool_rounds,
            allow_mutating,
        );
        let assessment_evidence = decision_evidence(&input)?;
        // Surfaced durable records the response judge attributes usage for.
        // Their content is already in the evidence snapshot; only the ids are
        // named here, once each and bounded, so the batch stays small.
        let mut usage_candidates: Vec<String> = Vec::new();
        for memory in &memories {
            let id = memory.record.state_record_id.to_string();
            if usage_candidates.len() < crate::llm_jev::MAX_USAGE_CANDIDATES
                && !usage_candidates.contains(&id)
            {
                usage_candidates.push(id);
            }
        }
        let mut context_digest = json_digest(&serde_json::json!(input));
        let history_messages = input.envelope.conversation_history.len();
        // The inspectable context: what the model was actually shown, in the
        // shape the C0 spec asks `--debug-context` to expose.
        let mut workspace_context = serde_json::json!({
            "activation_seq": operative.activation_seq,
            "recent_context": input.envelope.conversation_history,
            "relationship_memories": input.envelope.relationship,
            "episodic_memories": input.envelope.episodic,
            "recalled_evidence": input.envelope.recalled_evidence,
            "self_state": input.envelope.durable_self,
            "continuity_context": input.envelope.continuity_context,
            "active_policy": input.envelope.active_policy,
            "self_notes": input.envelope.self_notes,
            "open_threads": self.open_threads(runtime, &operative.view)?,
            "body_state": input.envelope.body_state,
            "conversation_core": input.envelope.conversation_core,
            "response_guidance": input.envelope.response_guidance,
            "decision_evidence_digest": assessment_evidence.snapshot_digest,
            "generation_input_digest": context_digest,
            "workspace_digest": workspace.digest(),
            "recall": {
                "expired_skipped": recall_stats.expired_skipped,
                "link_hits": recall_stats.link_hits,
                "knot_hits": recall_stats.knot_hits,
                "tag_hits": recall_stats.tag_hits,
                "index_hits": recall_stats.index_hits,
                "utterance_index": {
                    "offered": recall_stats.index_hits,
                    "unavailable": recall_stats.index_unavailable,
                    "synced": index_sync.as_ref().and_then(|sync| sync.as_ref().ok()).map(|sync| sync.indexed),
                    "sync_pending": index_sync.as_ref().and_then(|sync| sync.as_ref().ok()).map(|sync| sync.pending),
                    "sync_failed": index_sync.as_ref().is_some_and(Result::is_err),
                },
                "used_marked": 0,
            },
            "cognitive_budget": {
                "tier": budget.tier,
                "reason_code": budget.reason_code,
                "rationale": budget.rationale,
                "budget": budget.budget,
                "signals": turn_budget_signals(&signals),
            },
            "tools": {
                "delegated_menu": delegated_menu,
                "delegated_plan": {
                    "status": delegated_plan.status,
                    "menu": delegated_plan.menu,
                    "terminal_state": delegated_plan.terminal_state,
                },
                "failure_recall": FailureRecall::default(),
            },
            "exploration": exploration,
        });
        self.last_context = Some(workspace_context.clone());
        runtime.trace().record_with(
            TraceEventKind::PersonaInvoked,
            TraceCorrelation {
                persona_backend_id: Some(backend.backend_id),
                ..TraceCorrelation::default()
            },
            serde_json::json!({
                "input_digest": context_digest,
                "history_messages": history_messages,
                "core_state": core_state.clone(),
                "invocation_gate": invocation_gate.clone(),
                "preparation": preparation,
            }),
        );
        let provider_candidates = self.language_candidates.clone();
        let language_request = crate::llm_jev::LanguageRequest {
            user_text: text.to_owned(),
            speech_act: core_state.speech_act.clone(),
            goal: core_state.active_goal.clone(),
            core_state: core_state.clone(),
            attention: core_state.attention.clone(),
            memories: vec![
                format!("relationship_records={}", memories.len()),
                format!("recalled_evidence={}", recalled_evidence.len()),
                format!("research_findings={recalled}"),
            ],
            constraints: vec![
                "respond_in_short_japanese".to_owned(),
                "do_not_invent_memory_or_observation".to_owned(),
                "do_not_mutate_canonical_state_from_prose".to_owned(),
            ],
            recent_turns: history.clone(),
            persona_input: input,
            cancellation: None,
            route_attempt: None,
        };
        let generation_started = Instant::now();
        // One shared token per race: cancelled when the loop exits for any
        // reason — acceptance, exhaustion, or an early error — so cooperative
        // organs stop instead of running to their own timeout unnoticed.
        let cancellation = CancellationToken::new();
        let (attempt_rx, provider_count, process_workers) =
            self.start_language_race(&language_request, &cancellation);
        let cancel_guard = CancelOnDrop {
            token: cancellation,
            process_workers,
        };
        let mut first_error = None;
        // Every valid generated candidate stays in the pool so a repair
        // re-assessment can reselect among all of them, not only the one the
        // race happened to pick first.
        let mut language_results: Vec<LanguageResult> = Vec::new();
        let mut accepted: Option<(usize, ResponseAssessment)> = None;
        let mut retry_fallback: Option<(usize, ResponseAssessment)> = None;
        let mut rejected_fallback: Option<(usize, ResponseAssessment)> = None;
        let mut race_assessments = Vec::new();
        let mut received = 0_usize;

        let race_deadline = Instant::now() + self.provider_timeout;
        let mut completed = BTreeSet::new();
        'race: while received < provider_count {
            let first = match attempt_rx
                .recv_timeout(race_deadline.saturating_duration_since(Instant::now()))
            {
                Ok(attempt) => attempt,
                Err(_) => break,
            };
            received += 1;
            let mut ready = vec![first];

            // Give simultaneously-finishing local/fast organs a tiny shared
            // grace window. This is one deadline for the whole ready batch,
            // never one delay per configured provider.
            let grace_deadline = Instant::now() + Duration::from_millis(10);
            while received < provider_count && ready.len() < 2 {
                let remaining = grace_deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                match attempt_rx.recv_timeout(remaining) {
                    Ok(attempt) => {
                        received += 1;
                        ready.push(attempt);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => {
                        break;
                    }
                }
            }

            let mut ready_results = Vec::new();
            for attempt in ready {
                completed.insert(attempt.provider_id.clone());
                self.record_language_attempt(&attempt, 0);
                match attempt.result {
                    Ok(result) => ready_results.push(result),
                    Err(error) => {
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                    }
                }
            }

            if ready_results.is_empty() {
                continue;
            }

            // Compare at most two simultaneously-ready responses. The overall
            // provider count is unbounded, but every Jev assessment remains
            // bounded to this tiny anonymous active pool.
            let (candidate_assessment, selected_ready) = self.assess_language_responses(
                &language_request,
                &ready_results,
                &assessment_evidence,
                &usage_candidates,
                &mut decision_fallback,
            )?;
            if kamimusuhi_resource_http::http::current_turn().is_some() {
                self.route_assessments.push(RouteAssessment::new(
                    input_evidence_id,
                    &ready_results[selected_ready].provider_id,
                    &candidate_assessment,
                ));
            }
            let base_index = language_results.len();
            language_results.extend(ready_results);
            let selected_index = base_index + selected_ready;
            let gate = candidate_assessment.gate.decision;
            race_assessments.push(candidate_assessment.clone());
            match gate {
                Decision::Accept => {
                    accepted = Some((selected_index, candidate_assessment));
                    break 'race;
                }
                Decision::Retry => {
                    if retry_fallback.is_none() {
                        retry_fallback = Some((selected_index, candidate_assessment));
                    }
                }
                Decision::Reject => {
                    rejected_fallback = Some((selected_index, candidate_assessment));
                }
                Decision::Speak | Decision::Wait | Decision::ObserveMore => {
                    return Err(RuntimeError::Conversation(
                        ConversationError::InvalidDecision(
                            "response assessment returned an invocation choice".to_owned(),
                        ),
                    ));
                }
            }
        }
        if accepted.is_none() && received < provider_count {
            for id in self
                .language_providers
                .keys()
                .filter(|id| !completed.contains(*id))
                .cloned()
                .collect::<Vec<_>>()
            {
                self.record_language_attempt(
                    &LanguageAttempt {
                        boundary_failure: true,
                        provider_id: id,
                        elapsed_ms: u64::try_from(generation_started.elapsed().as_millis())
                            .unwrap_or(u64::MAX),
                        result: Err(ConversationError::Timeout),
                    },
                    0,
                );
            }
            if first_error.is_none() {
                first_error = Some(ConversationError::Timeout);
            }
        }
        // The race is over: cancel cooperative organs now, then keep the
        // receiver alive a little longer so whatever was already finishing —
        // cancelled organs and slow stragglers — is recorded rather than
        // silently dropped.
        cancel_guard.token.cancel();
        drop(cancel_guard);
        self.last_generation_latency_ms =
            u64::try_from(generation_started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let (mut selected_index, mut assessment) = accepted
            .or(retry_fallback)
            .or(rejected_fallback)
            .ok_or_else(|| {
                RuntimeError::Conversation(first_error.unwrap_or(
                    ConversationError::InvalidDecision("NO_VALID_CANDIDATES".to_owned()),
                ))
            })?;
        let mut assessments = race_assessments;
        let mut repaired_context = None;
        let mut response_gate = None;
        let mut retry_count = 0_u8;
        for attempt in 0..=1 {
            if attempt > 0 {
                // Replace only the retried organ's candidate, then let Jev compare
                // the repaired candidate. The old candidate can no longer be accepted.
                let mut repair_request = language_request.clone();
                let repair_instruction = assessment
                    .repair_reason
                    .instruction_for_evidence(&assessment_evidence);
                let mut repair = repair_instruction.unwrap_or_else(|| {
                    "先の候補を見直し、相手の質問と提示された根拠に合う短い日本語の回答を作り直してください。"
                        .to_owned()
                });
                // 0ms failure recall: what past resolutions say about the
                // tools this candidate failed on, bounded, so the repair
                // does not repeat the failure. Nothing fails, nothing is added.
                let repair_hints = recall_failures(
                    &language_results[selected_index].persona.tool_calls,
                    &self.failure_cases,
                )
                .hints;
                if !repair_hints.is_empty() {
                    repair.push_str(
                        "\n過去に失敗したツールと判明している回避策です。同じ呼び出しを繰り返さないでください: ",
                    );
                    repair.push_str(&repair_hints);
                }
                // Preserve any observation/clarification instruction as well
                // as the original input. Grounding repair rebuilds from its
                // evidence, without re-presenting the unsupported prose.
                let instruction = match &language_request.persona_input.envelope.response_guidance {
                    Some(guidance) => format!("{}\n{repair}", guidance.instruction),
                    None => repair.clone(),
                };
                repair_request.persona_input.envelope.response_guidance = Some(ResponseGuidance {
                    reason_code: assessment.repair_reason.as_str().to_owned(),
                    instruction,
                    previous_response_digest: Some(assessment.candidate_digest.clone()),
                    previous_response: (assessment.repair_reason
                        != crate::llm_jev::RepairReason::Grounding)
                        .then(|| {
                            language_results[selected_index]
                                .persona
                                .response_intent
                                .clone()
                        }),
                });
                repair_request.constraints.push(repair.clone());
                let retried_provider_id = language_results[selected_index].provider_id.clone();
                repaired_context = Some((
                    retried_provider_id.clone(),
                    json_digest(&serde_json::json!(repair_request.persona_input)),
                    repair_request
                        .persona_input
                        .envelope
                        .response_guidance
                        .clone(),
                ));
                language_results[selected_index] =
                    self.generate_language(&retried_provider_id, &repair_request)?;
                (assessment, selected_index) = self.assess_language_responses(
                    &language_request,
                    &language_results,
                    &assessment_evidence,
                    &usage_candidates,
                    &mut decision_fallback,
                )?;
            }
            if attempt > 0 && kamimusuhi_resource_http::http::current_turn().is_some() {
                self.route_assessments.push(RouteAssessment::new(
                    input_evidence_id,
                    &language_results[selected_index].provider_id,
                    &assessment,
                ));
            }
            if attempt > 0 || assessments.is_empty() {
                assessments.push(assessment.clone());
            }
            let gate = assessment.gate.clone();
            match gate.decision {
                Decision::Accept => {
                    response_gate = Some(gate);
                    break;
                }
                Decision::Retry if attempt == 0 => {
                    retry_count = 1;
                }
                Decision::Retry => {
                    return Err(RuntimeError::Conversation(
                        crate::llm_jev::ConversationError::GateRefused(
                            "RETRY_AFTER_LIMIT".to_owned(),
                        ),
                    ));
                }
                Decision::Reject => {
                    return Err(RuntimeError::Conversation(
                        crate::llm_jev::ConversationError::GateRefused("REJECT".to_owned()),
                    ));
                }
                Decision::Speak | Decision::Wait | Decision::ObserveMore => {
                    return Err(RuntimeError::Conversation(
                        crate::llm_jev::ConversationError::InvalidDecision(
                            "response gate returned an invocation choice".to_owned(),
                        ),
                    ));
                }
            }
        }
        let response_gate = response_gate.ok_or_else(|| {
            RuntimeError::Conversation(crate::llm_jev::ConversationError::GateRefused(
                "RESPONSE_GATE_MISSING".to_owned(),
            ))
        })?;
        let provider_selection = assessment.selection.clone();
        let selected_provider_id = language_results[selected_index].provider_id.clone();
        // The factual assessment snapshot remains fixed across retries, while
        // the selected generator's actual input also includes repair guidance.
        // Keep that input's provenance accurate when the repaired candidate wins.
        if let Some((repaired_id, repaired_digest, guidance)) = repaired_context
            && repaired_id == selected_provider_id
            && assessment.attempt == 1
        {
            context_digest = repaired_digest;
            workspace_context["generation_input_digest"] = serde_json::json!(context_digest);
            workspace_context["response_guidance"] = serde_json::json!(guidance);
        }
        self.last_context = Some(workspace_context.clone());
        // Organs that finished after the race closed — cancelled or simply
        // slow. Bounded: the channel disconnects once every spawned organ
        // thread has finished, so the drain ends as soon as nothing is left
        // in flight, and a 10ms cap keeps non-cancellable stragglers cheap.
        let mut late_candidates = Vec::new();
        let drain_deadline = Instant::now() + Duration::from_millis(10);
        loop {
            let remaining = drain_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match attempt_rx.recv_timeout(remaining.min(Duration::from_millis(5))) {
                Ok(attempt) => late_candidates.push(self.attempt_record(&attempt, 0)),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
            }
        }
        drop(attempt_rx);
        let language_result = language_results.swap_remove(selected_index);
        let generated_candidates = self.last_generated_candidates.clone();
        let provider_selection_trace = provider_selection.clone();
        let next_core_state = core_state.after_response(
            response_gate.decision,
            &language_result.persona.response_intent,
        );
        self.core_state = next_core_state.clone();
        let conversation_trace = ConversationTrace {
            core_state_before: core_state.clone(),
            invocation_gate: invocation_gate.clone(),
            preparation: Some(preparation.clone()),
            assessments: assessments.clone(),
            provider_candidates: provider_candidates.clone(),
            provider_selection: Some(provider_selection),
            provider_telemetry: self.language_provider_telemetry(),
            generation_latency_ms: self.last_generation_latency_ms,
            total_turn_latency_ms: u64::try_from(turn_started.elapsed().as_millis())
                .unwrap_or(u64::MAX),
            generated_candidates: generated_candidates.clone(),
            late_candidates,
            decision_fallbacks: decision_fallback.events.clone(),
            language_provider_id: selected_provider_id,
            language_provider: language_result.provider.clone(),
            language_model: language_result.model.clone(),
            language_latency_ms: language_result.latency_ms,
            response_gate: response_gate.clone(),
            candidate_digest: content_digest(language_result.persona.response_intent.as_bytes()),
            retry_count,
            core_state_after: next_core_state,
        };
        let language_provider_name = language_result.provider.clone();
        let language_model = language_result.model.clone();
        let language_latency_ms = language_result.latency_ms;
        self.ensure_session_identity(runtime)?;
        let mut result = language_result.persona;
        crate::faithfulness::reject_persona_references(
            &mut result.proposals,
            &language_request.persona_input,
        );
        // FIO rule: a record warms only when the reply actually used it.
        // Injected-but-unused items are never warmed, matching FIO's measured
        // frozen-attractor failure where prompt injection itself re-warmed
        // memories. Three redundant sources say "used", each clamped to the
        // records surfaced this turn: the id appearing verbatim in the reply
        // or a tool call, the language organ's own `memory_used` declaration,
        // and the response judge's attribution for the delivered candidate.
        // A missing declaration or verdict marks nothing and cools nothing.
        // The mark is usage bookkeeping on a side table, never canonical
        // record content, so it does not go through the Continuity Kernel.
        let surfaced_ids: Vec<MemoryId> = memories
            .iter()
            .map(|memory| memory.record.state_record_id)
            .collect();
        let usage = usage_sources(
            &result.response_intent,
            &result.tool_calls,
            &assessment.usage,
            &surfaced_ids,
        );
        let used = usage.used(&surfaced_ids);
        let used_marked = used.len();
        let social_memory = serde_json::json!({
            "visibility": social.social_context.as_ref().map_or("private", |c| c.visibility.as_str()),
            "source_id": effective_source_id,
            "conversation_context": {
                "history_messages": history.len(),
                "recalled_utterances": recalled_evidence.len(),
            },
            "self_history": {
                "durable_self_fields": self_context.snapshot.fields.len(),
                "episodic_memories": memories
                    .iter()
                    .filter(|m| m.record.domain == kamimusuhi_core::mutation::MutationDomain::Episodic)
                    .count(),
                "relationship_memories": memories
                    .iter()
                    .filter(|m| m.record.domain == kamimusuhi_core::mutation::MutationDomain::Relationship)
                    .count(),
            },
            "public_knowledge": {
                "research_findings": recalled,
                "reference_lookups": reference_context
                    .as_ref()
                    .and_then(|m| m["lookups"].as_array())
                    .map_or(0, Vec::len),
            },
        });
        workspace_context["social_memory"] = social_memory.clone();
        // What each redundant source named, kept apart so a trace shows where
        // the self-declaration and the judge agree. Counts only, never ids.
        workspace_context["recall"]["usage_sources"] = serde_json::json!({
            "judge_candidates": usage_candidates.len(),
            "referenced": usage.referenced.len(),
            "declared": usage.declared.len(),
            "declared_rejected": usage.declared_rejected,
            "judged": usage.judged.len(),
            "agreed": usage.agreed(),
        });
        if !social.defer_delivery {
            runtime.store().mark_used(&used, runtime.now());
            workspace_context["recall"]["used_marked"] = serde_json::json!(used_marked);
        }
        // 0ms failure recall over the delivered turn's tool calls: a
        // signature only for calls that explicitly failed — never for a
        // successful result — and hints only from resolutions the host
        // supplied. No model call, no memory write; recorded for the trace
        // and whatever reads the context next.
        let failure_recall = recall_failures(&result.tool_calls, &self.failure_cases);
        workspace_context["tools"]["failure_recall"] = serde_json::json!(failure_recall);
        self.last_context = Some(workspace_context.clone());
        // Tool use is recorded as external results, one record per call, so
        // what was consulted stays auditable next to what was said.
        let mut tool_evidence_ids = Vec::new();
        for call in &result.tool_calls {
            tool_evidence_ids.push(self.append_with_source(
                runtime,
                turn_id,
                EvidenceKind::ResourceResult,
                OriginClass::Reported,
                serde_json::json!({"event": "tool_called", "call": call}),
                &effective_source_id,
                RetentionClass::Standard,
                &BTreeSet::new(),
            )?);
        }
        // Persona drafts are proposals, not state: submit each through the
        // canonical kernel so the mutation policy decides. The writer epoch
        // is claimed lazily here — a turn with no drafts never takes it.
        let (draft_outcomes, drafts_activated) = if social.defer_delivery {
            (Vec::new(), 0)
        } else {
            let outcomes = c0::submit_drafts(
                runtime,
                Some(self.session_id),
                Some(turn_id),
                &mut self.writer,
                result.proposals.clone(),
            )?;
            let activated = outcomes.iter().filter(|o| o.activated).count();
            (outcomes, activated)
        };
        runtime.trace().record_with(
            TraceEventKind::PersonaCompleted,
            TraceCorrelation {
                persona_backend_id: Some(result.backend.backend_id),
                ..TraceCorrelation::default()
            },
            serde_json::json!({
                "draft_count": if social.defer_delivery { result.proposals.len() } else { draft_outcomes.len() },
                "drafts_activated": drafts_activated,
                "used_marked": if social.defer_delivery { 0 } else { used_marked },
                "cognitive_budget": {
                    "tier": budget.tier,
                    "reason_code": budget.reason_code,
                    "max_tool_rounds": budget.budget.max_tool_rounds,
                    "max_cost_usd": budget.budget.max_cost_usd,
                    "privacy_local_only": budget.budget.privacy_local_only,
                },
                "delegated_menu": delegated_menu,
                "delegated_plan_status": delegated_plan.status,
                "failure_recall": {
                    "fired": failure_recall.fired(),
                    "failures": failure_recall.failures.len(),
                    "hint_bytes": failure_recall.hints.len(),
                },
                "invocation_gate": invocation_gate,
                "provider_selection": provider_selection_trace,
                "provider_candidates": conversation_trace.provider_candidates.clone(),
                "provider_telemetry": conversation_trace.provider_telemetry.clone(),
                "generated_candidates": generated_candidates,
                "late_candidates": conversation_trace.late_candidates.clone(),
                "generation_latency_ms": self.last_generation_latency_ms,
                "total_turn_latency_ms": conversation_trace.total_turn_latency_ms,
                "decision_fallbacks": decision_fallback.events,
                "response_gate": response_gate,
                "assessments": assessments,
                "language_provider": language_provider_name,
                "language_model": language_model,
                "language_latency_ms": language_latency_ms,
                "retry_count": retry_count,
                "core_state_after": self.core_state,
            }),
        );
        let generated_delivery_label = if social.defer_delivery {
            "proposed_pending_verification"
        } else {
            "not_yet_emitted"
        };
        let generated_evidence_id = self.append_with_source(
            runtime,
            turn_id,
            EvidenceKind::SystemEvent,
            OriginClass::Observed,
            serde_json::json!({
                "event": "response_generated", "text": result.response_intent,
                "backend": result.backend, "input_evidence_id": input_evidence_id,
                "input_digest": context_digest, "observed_runtime": observed,
                "mio_observation": mio_context,
                "research_findings": research_context,
                "reference_material": reference_context,
                "tool_calls": result.tool_calls.iter().zip(&tool_evidence_ids).map(|(c, id)| {
                    serde_json::json!({"name": c.name, "ok": c.ok, "evidence_id": id})
                }).collect::<Vec<_>>(),
                "conversation_trace": conversation_trace.clone(),
                "delivery": generated_delivery_label,
            }),
            &effective_source_id,
            RetentionClass::Standard,
            &BTreeSet::new(),
        )?;
        let response_digest = content_digest(result.response_intent.as_bytes());
        let include_social_fields =
            social.defer_delivery || social.social_context.is_some() || social.initiative.is_some();
        let reply = DialogueReply {
            route_assessments: std::mem::take(&mut self.route_assessments),
            individual_id: self.individual_id,
            session_id: self.session_id,
            turn_id,
            input_evidence_id,
            generated_evidence_id,
            history_messages,
            observed_runtime: observed,
            mio_observation: mio_context,
            research_findings: research_context,
            persona_backend: result.backend,
            response: result.response_intent,
            c0: None,
            debug_context: None,
            llm_jev: self.debug_trace.then_some(conversation_trace),
            tool_calls: result
                .tool_calls
                .iter()
                .zip(&tool_evidence_ids)
                .map(|(c, id)| {
                    let mut entry = serde_json::json!({"name": c.name, "ok": c.ok,
                                       "latency_ms": c.latency_ms, "evidence_id": id});
                    // A delegated task keeps running after the turn; its id
                    // lets the surface show that work started and where.
                    if c.ok
                        && let Some(task_id) = c.result["task_id"].as_str()
                    {
                        entry["task"] = serde_json::json!({"id": task_id,
                            "executor": c.result["executor"], "model": c.result["model"]});
                    }
                    entry
                })
                .collect(),
            reference_lookups: reference_context
                .as_ref()
                .and_then(|m| m["lookups"].as_array())
                .map_or(0, Vec::len),
            episodic_recalled: memories
                .iter()
                .filter(|m| m.record.domain == kamimusuhi_core::mutation::MutationDomain::Episodic)
                .count(),
            relationship_recalled: memories
                .iter()
                .filter(|m| {
                    m.record.domain == kamimusuhi_core::mutation::MutationDomain::Relationship
                })
                .count(),
            evidence_recalled: recalled_evidence.len(),
            exploration: Some(exploration),
            delivery_state: social
                .defer_delivery
                .then(|| "proposed_pending_verification".to_owned()),
            response_digest: include_social_fields.then_some(response_digest.clone()),
            social_memory: include_social_fields.then_some(social_memory),
        };
        // Conservatively connect new utterances to the retained material the
        // model was shown. Later source corrections must also retire echoes.
        let mut roots = BTreeSet::from([input_evidence_id]);
        roots.extend(history.iter().map(|message| message.evidence_id));
        for note in &self_notes {
            for reference in &note.evidence_refs {
                if let Ok(id) = reference
                    .strip_prefix("evidence:")
                    .unwrap_or(reference)
                    .parse::<EvidenceId>()
                    && runtime
                        .store()
                        .get(id)?
                        .is_some_and(|record| record.individual_id == self.individual_id)
                {
                    roots.insert(id);
                }
            }
        }
        for entry in self_context.snapshot.fields.values().flatten() {
            roots.extend(entry.evidence_refs.iter().copied());
        }
        for memory in &memories {
            roots.extend(memory.record.evidence_refs.iter().copied());
        }
        roots.extend(recalled_evidence.iter().map(|r| r.evidence_id));
        let metrics = eval::measure_turn(
            text,
            &reply.response,
            &history,
            &workspace,
            operative.view.params.conversation.max_response_chars,
        );
        if social.defer_delivery {
            let pending = crate::social::PendingSocialProposal {
                individual_id: self.individual_id,
                session_id: self.session_id,
                turn_id,
                subject: self.subject.clone(),
                source_id: effective_source_id,
                is_initiative: social.initiative.is_some(),
                input_evidence_id,
                generated_evidence_id,
                response: reply.response.clone(),
                response_digest,
                persona_backend: reply.persona_backend.clone(),
                roots,
                surfaced_memory_ids: surfaced_ids,
                used_memory_ids: used,
                proposals: result.proposals,
                metrics,
                social_context: social.social_context,
                initiative: social.initiative,
                created_at: runtime.now(),
            };
            crate::social::save_pending_proposal(runtime, &pending)?;
            emit(&reply)
                .map_err(|error| RuntimeError::Usage(format!("response output failed: {error}")))?;
            return Ok(DialogueReply {
                debug_context: self.debug_context.then_some(workspace_context),
                ..reply
            });
        }
        emit(&reply)
            .map_err(|error| RuntimeError::Usage(format!("response output failed: {error}")))?;
        let emitted_evidence_id = self.append_with_source(
            runtime,
            turn_id,
            EvidenceKind::AgentUtterance,
            OriginClass::Observed,
            serde_json::json!({
                "text": reply.response, "generated_evidence_id": generated_evidence_id,
                "backend": reply.persona_backend, "delivery": "output_surface_accepted",
                "human_acknowledgement": false
            }),
            &effective_source_id,
            RetentionClass::Standard,
            &roots,
        )?;
        runtime.trace().record_with(
            TraceEventKind::FinalExpression,
            TraceCorrelation {
                persona_backend_id: Some(reply.persona_backend.backend_id),
                ..TraceCorrelation::default()
            },
            serde_json::json!({"expression_digest": content_digest(reply.response.as_bytes())}),
        );
        runtime
            .trace()
            .record(TraceEventKind::ResponseEmitted, TraceCorrelation::default());
        // Deterministic per-turn metrics, recorded in the lane — the
        // reflection cycle reads them, and they are the before/after record.
        runtime
            .store()
            .c0_record_evaluation(&kamimusuhi_store_sqlite::c0::C0Evaluation {
                evaluation_id: kamimusuhi_core::ids::C0EvaluationId::generate(
                    runtime.ids().as_ref(),
                ),
                individual_id: self.individual_id,
                scope: "turn".to_owned(),
                subject_key: Some(self.subject.clone()),
                turn_id: Some(turn_id),
                proposal_id: None,
                metrics: serde_json::to_value(&metrics).unwrap_or(serde_json::Value::Null),
                evaluator: kamimusuhi_core::c0::EVALUATOR_KIND.to_owned(),
                created_at: runtime.now(),
            })?;
        let pending_writeback =
            pending_writeback.expect("immediate delivery always opens writeback marker");
        let writeback = crate::memory_writeback::finish(
            runtime,
            pending_writeback,
            input_evidence_id,
            generated_evidence_id,
            emitted_evidence_id,
            &draft_outcomes,
        )?;
        workspace_context["memory_writeback"] = writeback.clone();
        self.last_context = Some(workspace_context.clone());
        Ok(DialogueReply {
            c0: Some(TurnC0 {
                activation_seq: operative.activation_seq,
                memories_surfaced: metrics.memories_surfaced,
                drafts_submitted: draft_outcomes.len(),
                drafts_activated,
                memory_writeback: writeback,
                recall_expired_skipped: recall_stats.expired_skipped,
                recall_link_hits: recall_stats.link_hits,
                recall_knot_hits: recall_stats.knot_hits,
                recall_tag_hits: recall_stats.tag_hits,
                recall_index_hits: recall_stats.index_hits,
                used_marked,
                metrics,
            }),
            debug_context: self.debug_context.then_some(workspace_context),
            ..reply
        })
    }

    /// Open threads for the inspectable context: pending derived-lane
    /// proposals plus the self model's open questions. Deterministic — read
    /// from state, not inferred from prose.
    fn open_threads(
        &self,
        runtime: &Runtime,
        view: &kamimusuhi_core::c0::OperativeView,
    ) -> Result<serde_json::Value, RuntimeError> {
        let pending = runtime.store().c0_proposals(
            self.individual_id,
            Some(kamimusuhi_core::c0::ProposalStatus::Pending),
        )?;
        let open_questions: Vec<serde_json::Value> = view
            .self_model
            .field(kamimusuhi_core::c0::SelfField::OpenQuestions)
            .iter()
            .map(|e| e.value.clone())
            .collect();
        Ok(serde_json::json!({
            "pending_proposals": pending
                .iter()
                .map(|p| serde_json::json!({"proposal_id": p.proposal_id, "target": p.target}))
                .collect::<Vec<_>>(),
            "open_questions": open_questions,
        }))
    }

    fn history(
        &self,
        runtime: &Runtime,
        limit: usize,
    ) -> Result<Vec<ConversationMessage>, RuntimeError> {
        self.history_for_source(runtime, &self.source_id, limit)
    }

    fn history_for_source(
        &self,
        runtime: &Runtime,
        source_id: &str,
        limit: usize,
    ) -> Result<Vec<ConversationMessage>, RuntimeError> {
        let records = runtime.store().recent_conversation(
            self.individual_id,
            source_id,
            limit.clamp(1, 128),
        )?;
        let facts = runtime
            .store()
            .facts(&records.iter().map(|r| r.evidence_id).collect::<Vec<_>>())?;
        let mut bytes = 0;
        let mut messages = Vec::new();
        for record in records.into_iter().rev() {
            if facts
                .get(record.evidence_id)
                .is_none_or(|f| f.is_corrected || f.root_evidence.is_empty())
            {
                continue;
            }
            let Some(text) = record.payload.get("text").and_then(|v| v.as_str()) else {
                continue;
            };
            if bytes + text.len() > HISTORY_BYTES {
                break;
            }
            bytes += text.len();
            messages.push(ConversationMessage {
                evidence_id: record.evidence_id,
                role: if record.kind == EvidenceKind::UserUtterance {
                    ConversationRole::User
                } else {
                    ConversationRole::Assistant
                },
                text: text.to_owned(),
            });
        }
        messages.reverse();
        Ok(messages)
    }

    fn append(
        &self,
        runtime: &Runtime,
        turn_id: TurnId,
        kind: EvidenceKind,
        origin_class: OriginClass,
        payload: serde_json::Value,
    ) -> Result<EvidenceId, RuntimeError> {
        self.append_with_sources(
            runtime,
            turn_id,
            kind,
            origin_class,
            payload,
            &BTreeSet::new(),
        )
    }

    fn append_with_sources(
        &self,
        runtime: &Runtime,
        turn_id: TurnId,
        kind: EvidenceKind,
        origin_class: OriginClass,
        payload: serde_json::Value,
        roots: &BTreeSet<EvidenceId>,
    ) -> Result<EvidenceId, RuntimeError> {
        self.append_with_source(
            runtime,
            turn_id,
            kind,
            origin_class,
            payload,
            &self.source_id,
            RetentionClass::Standard,
            roots,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn append_with_source(
        &self,
        runtime: &Runtime,
        turn_id: TurnId,
        kind: EvidenceKind,
        origin_class: OriginClass,
        payload: serde_json::Value,
        source_id: &str,
        retention_class: RetentionClass,
        roots: &BTreeSet<EvidenceId>,
    ) -> Result<EvidenceId, RuntimeError> {
        let evidence_id = EvidenceId::generate(runtime.ids().as_ref());
        let digest = json_digest(&payload);
        let links = roots
            .iter()
            .map(|root| NewEvidenceLink {
                from_evidence_id: evidence_id,
                to_evidence_id: *root,
                relation: EvidenceRelation::DerivedFrom,
            })
            .collect::<Vec<_>>();
        runtime.store().append_with_links(
            NewEvidence {
                evidence_id,
                individual_id: self.individual_id,
                session_id: Some(self.session_id),
                turn_id: Some(turn_id),
                kind,
                origin_class,
                payload,
                source: EvidenceSource {
                    source_id: Some(source_id.to_owned()),
                    source_sequence: None,
                    content_digest: Some(digest.clone()),
                },
                retention_class,
            },
            &links,
        )?;
        runtime.trace().record_with(
            TraceEventKind::EvidenceRecorded,
            TraceCorrelation {
                evidence_id: Some(evidence_id),
                ..TraceCorrelation::default()
            },
            serde_json::json!({"kind": kind, "content_digest": digest}),
        );
        Ok(evidence_id)
    }
}

fn filter_public_memory_scope(
    store: &kamimusuhi_store_sqlite::SqliteStore,
    memories: &mut Vec<kamimusuhi_core::memory::AttributedMemory>,
    recalled_evidence: &mut Vec<kamimusuhi_core::evidence::EvidenceRecord>,
) -> Result<(), RuntimeError> {
    let mut kept = Vec::with_capacity(memories.len());
    for memory in memories.drain(..) {
        if memory.record.domain == kamimusuhi_core::mutation::MutationDomain::Relationship {
            continue;
        }
        let mut has_private_source = false;
        for ev_id in &memory.record.evidence_refs {
            if let Some(ev) = store.get(*ev_id)?
                && ev
                    .payload
                    .pointer("/discord/visibility")
                    .and_then(serde_json::Value::as_str)
                    == Some("private")
            {
                has_private_source = true;
                break;
            }
        }
        if !has_private_source {
            kept.push(memory);
        }
    }
    *memories = kept;
    recalled_evidence.retain(|ev| {
        ev.payload
            .pointer("/discord/visibility")
            .and_then(serde_json::Value::as_str)
            != Some("private")
    });
    Ok(())
}

#[cfg(test)]
mod fanout_tests {
    use super::*;
    use crate::llm_jev::{LanguageRequest, MockLanguageProvider, RuleBasedDecisionProvider};
    use crate::{ResourceImplementation, RuntimeOptions};
    use kamimusuhi_core::mutation::{MutationDomain, MutationOperation};
    use kamimusuhi_core::persona::ProposalDraft;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    struct CoordinatedProvider {
        id: String,
        started: mpsc::Sender<String>,
        released: Arc<AtomicBool>,
    }

    impl LanguageProvider for CoordinatedProvider {
        fn generate(&self, request: &LanguageRequest) -> Result<LanguageResult, ConversationError> {
            self.started.send(self.id.clone()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !self.released.load(Ordering::SeqCst) {
                if Instant::now() >= deadline {
                    return Err(ConversationError::Timeout);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            if self.id != "primary" {
                std::thread::sleep(Duration::from_millis(40));
            }
            let mut result = MockLanguageProvider.generate(request)?;
            result.persona.response_intent = format!("{} response", self.id);
            if self.id != "primary" {
                result.persona.proposals.push(ProposalDraft {
                    domain: MutationDomain::Relationship,
                    operation: MutationOperation::Fact,
                    subject_key: Some("alice".to_owned()),
                    candidate: serde_json::json!({ "marker": "UNSELECTED_PROPOSAL" }),
                    evidence_refs: vec![request.persona_input.input.evidence_id],
                    supersedes: None,
                    origin_class: OriginClass::Inferred,
                });
            }
            // Deliberately retains MockLanguageProvider's primary ID. The host
            // must bind this response to the registered organ that made it.
            Ok(result)
        }

        fn descriptor(&self) -> PersonaBackendDescriptor {
            MockLanguageProvider.descriptor()
        }
    }

    #[test]
    fn all_organs_start_but_fast_selected_response_stops_result_collection() {
        let dir = tempfile::tempdir().unwrap();
        let mut runtime = Runtime::init(
            dir.path(),
            RuntimeOptions::deterministic(42),
            ResourceImplementation::FakeA,
        )
        .unwrap();
        let mut session = DialogueSession::start_with_providers(
            &mut runtime,
            "alice",
            PrivacyConstraint::LocalOnly,
            Box::new(RuleBasedDecisionProvider),
            Some(Box::new(MockLanguageProvider)),
        )
        .unwrap();
        session.set_debug_trace(true);
        let (started_tx, started_rx) = mpsc::channel();
        let released = Arc::new(AtomicBool::new(false));
        for id in ["primary", "extra-a", "extra-b"] {
            if id != "primary" {
                let mut metadata = session.language_candidates[0].clone();
                metadata.id = id.to_owned();
                session.language_candidates.push(metadata);
            }
            session
                .provider_boundaries
                .insert(id.to_owned(), Boundary::default());
            session.language_providers.insert(
                id.to_owned(),
                Arc::new(CoordinatedProvider {
                    id: id.to_owned(),
                    started: started_tx.clone(),
                    released: Arc::clone(&released),
                }),
            );
        }
        let controller = std::thread::spawn(move || {
            let mut seen = BTreeSet::new();
            for _ in 0..3 {
                match started_rx.recv_timeout(Duration::from_secs(2)) {
                    Ok(id) => {
                        seen.insert(id);
                    }
                    Err(_) => break,
                }
            }
            released.store(true, Ordering::SeqCst);
            seen
        });
        let reply = session
            .turn(&mut runtime, "こんにちは", |_| Ok(()))
            .unwrap();
        assert_eq!(
            controller.join().unwrap(),
            BTreeSet::from([
                "primary".to_owned(),
                "extra-a".to_owned(),
                "extra-b".to_owned()
            ])
        );
        assert_eq!(reply.response, "primary response");
        assert_eq!(reply.c0.as_ref().unwrap().drafts_submitted, 0);
        assert!(session.writer.is_none());
        let trace = reply.llm_jev.unwrap();
        assert_eq!(trace.generated_candidates.len(), 1);
        assert_eq!(trace.generated_candidates[0].id, "primary");
        assert_eq!(trace.provider_telemetry["primary"].calls, 1);
        assert_eq!(trace.provider_telemetry["primary"].successes, 1);
        assert_eq!(trace.provider_telemetry["extra-a"].calls, 0);
        assert_eq!(trace.provider_telemetry["extra-b"].calls, 0);
        let metadata = serde_json::to_string(&trace).unwrap();
        assert!(!metadata.contains("UNSELECTED_PROPOSAL"));
        assert!(!metadata.contains("extra-a response"));
        let history = session.history_for_display(&runtime).unwrap();
        assert!(
            history
                .iter()
                .all(|message| !message.text.contains("extra-"))
        );
    }
}

/// Apply the phenotype's recall breadth to one turn's retrieval parameters.
/// A domain the lane switched off (`top_k == 0`) stays off.
fn scale_recall_params(
    params: &kamimusuhi_core::c0::OperativeParams,
    phenotype: &kamimusuhi_core::genome::Phenotype,
) -> kamimusuhi_core::c0::OperativeParams {
    let mut scaled = params.clone();
    scaled.retrieval.episodic_top_k = phenotype.recall_top_k(params.retrieval.episodic_top_k);
    scaled.retrieval.evidence_top_k = phenotype.recall_top_k(params.retrieval.evidence_top_k);
    scaled
}

#[cfg(test)]
mod genome_connection_tests {
    use super::scale_recall_params;
    use kamimusuhi_core::c0::OperativeParams;
    use kamimusuhi_core::genome::Genome;

    #[test]
    fn curiosity_scales_recall_top_k_without_touching_other_params() {
        let mut params = OperativeParams::default();
        params.retrieval.episodic_top_k = 4;
        params.retrieval.evidence_top_k = 0;
        let mut genome = Genome::with_id("gen-t");
        genome.set_gene("temperament.curiosity", 1.0).unwrap();
        let scaled = scale_recall_params(&params, &genome.phenotype());
        assert_eq!(scaled.retrieval.episodic_top_k, 6);
        assert_eq!(scaled.retrieval.evidence_top_k, 0);
        assert_eq!(
            scaled.retrieval.history_messages,
            params.retrieval.history_messages
        );
        assert_eq!(scaled.conversation, params.conversation);
        let neutral = scale_recall_params(&params, &Genome::with_id("gen-n").phenotype());
        assert_eq!(neutral, params);
    }
}
