//! Wave 7 properties for the JEV blinding fixes.
//!
//! These pin the historical fixes that removed provider/model identity from
//! both the judge's routing criteria and the serialized response-assessment
//! state. The properties are exercised through the real public request path
//! against a loopback fixture, so they observe the bytes that would leave the
//! process rather than a reimplementation of the body builder.

use std::collections::BTreeMap;

use kamimusuhi_core::digest::content_digest;
use kamimusuhi_runtime::llm_jev::{
    ConversationCoreState, ConversationError, DecisionEvidence, DecisionProvider,
    JevDecisionProvider, LanguageProviderCandidate, LanguageProviderTelemetry,
    LanguageResponseCandidate, LanguageResponseSelectionRequest, ProviderSelectionRequest,
    ResponseAssessmentRequest, TypesafeConfig,
};
use kamimusuhi_testkit::http_fixture::{FixtureResponse, FixtureServer};
use proptest::prelude::*;

const JUDGE_MODEL: &str = "judge-fixture-model";

fn vendor_tag() -> impl Strategy<Value = String> {
    "[a-z0-9]{10,20}"
}

fn vendor_pairs() -> impl Strategy<Value = Vec<(String, String)>> {
    prop::collection::vec(vendor_tag(), 1..5).prop_map(|tags| {
        tags.into_iter()
            .map(|tag| (format!("vendor-{tag}"), format!("model-{tag}")))
            .collect()
    })
}

fn raw_json(value: serde_json::Value) -> FixtureResponse {
    let body = value.to_string();
    FixtureResponse::RawHttp {
        response: format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
    }
}

fn typed_choice(choice: &str, choices: &[String]) -> serde_json::Value {
    let probabilities = choices
        .iter()
        .map(|candidate| {
            (
                candidate.clone(),
                if candidate == choice { 1.0 } else { 0.0 },
            )
        })
        .collect::<BTreeMap<_, _>>();
    serde_json::json!({
        "type": "choice",
        "choice": choice,
        "probabilities": probabilities,
        "confidence": 1.0,
    })
}

fn provider_selection_response(choice: &str, ids: &[String]) -> FixtureResponse {
    raw_json(serde_json::json!({
        "answers": {"language_provider": typed_choice(choice, ids)},
    }))
}

fn response_selection_response(choice: &str, ids: &[String]) -> FixtureResponse {
    raw_json(serde_json::json!({
        "answers": {"response_candidate": typed_choice(choice, ids)},
    }))
}

fn assessment_response(selected: &str, ids: &[String]) -> FixtureResponse {
    let mut answers = serde_json::Map::new();
    answers.insert("response_candidate".to_owned(), typed_choice(selected, ids));
    for id in ids {
        answers.insert(
            format!("grounding_{id}"),
            typed_choice(
                "SUPPORTED",
                &[
                    "SUPPORTED".to_owned(),
                    "CONTRADICTED".to_owned(),
                    "INSUFFICIENT".to_owned(),
                    "NOT_APPLICABLE".to_owned(),
                ],
            ),
        );
        answers.insert(
            format!("attribution_{id}"),
            typed_choice(
                "CONSISTENT",
                &[
                    "CONSISTENT".to_owned(),
                    "CONFLICT".to_owned(),
                    "UNCLEAR".to_owned(),
                    "NOT_APPLICABLE".to_owned(),
                ],
            ),
        );
        answers.insert(
            format!("task_fit_{id}"),
            typed_choice(
                "MET",
                &["MET".to_owned(), "UNMET".to_owned(), "UNCLEAR".to_owned()],
            ),
        );
        answers.insert(
            format!("response_gate_{id}"),
            typed_choice(
                "ACCEPT",
                &["ACCEPT".to_owned(), "RETRY".to_owned(), "REJECT".to_owned()],
            ),
        );
        answers.insert(
            format!("repair_reason_{id}"),
            typed_choice(
                "NONE",
                &[
                    "NONE".to_owned(),
                    "GROUNDING".to_owned(),
                    "ATTRIBUTION".to_owned(),
                    "TASK_FIT".to_owned(),
                    "LANGUAGE".to_owned(),
                ],
            ),
        );
    }
    raw_json(serde_json::json!({"answers": answers}))
}

fn judge(server: &FixtureServer) -> JevDecisionProvider {
    JevDecisionProvider::new(TypesafeConfig {
        base_url: format!("http://127.0.0.1:{}", server.port()),
        model: JUDGE_MODEL.to_owned(),
        auth_env: String::new(),
        timeout_ms: 2_000,
    })
}

fn candidate_ids(count: usize) -> Vec<String> {
    (0..count)
        .map(|index| format!("candidate-{index}"))
        .collect()
}

fn provider_candidates(pairs: &[(String, String)]) -> Vec<LanguageProviderCandidate> {
    pairs
        .iter()
        .enumerate()
        .map(|(index, (provider, model))| LanguageProviderCandidate {
            id: format!("candidate-{index}"),
            provider: provider.clone(),
            model: model.clone(),
            endpoint: format!("http://127.0.0.1:{}/v1", 9000 + index),
            telemetry: LanguageProviderTelemetry::default().snapshot(),
        })
        .collect()
}

fn response_candidates(pairs: &[(String, String)]) -> Vec<LanguageResponseCandidate> {
    pairs
        .iter()
        .enumerate()
        .map(|(index, (provider, model))| {
            let response = format!("応答-{index}-です");
            LanguageResponseCandidate {
                id: format!("candidate-{index}"),
                provider: provider.clone(),
                model: model.clone(),
                latency_ms: index as u64,
                response_bytes: response.len(),
                response_digest: content_digest(response.as_bytes()),
                response,
                telemetry: LanguageProviderTelemetry::default().snapshot(),
            }
        })
        .collect()
}

fn assert_no_marker(haystack: &str, pairs: &[(String, String)], context: &str) {
    for (provider, model) in pairs {
        assert!(
            !haystack.contains(provider),
            "{context} leaked provider {provider}"
        );
        assert!(!haystack.contains(model), "{context} leaked model {model}");
    }
}

fn state_of(body: &serde_json::Value) -> serde_json::Value {
    serde_json::from_str(body["state"].as_str().expect("state is a JSON string"))
        .expect("state is valid JSON")
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::with_cases(24)
    })]

    /// Legacy provider routing is blinded: the wire only carries the
    /// anonymous id and telemetry, never the configured provider or model
    /// name, and identical requests produce identical bytes.
    #[test]
    fn provider_routing_blinds_vendor_identity_and_is_deterministic(
        pairs in vendor_pairs(),
    ) {
        let ids = candidate_ids(pairs.len());
        let server = FixtureServer::start(vec![provider_selection_response(&ids[0], &ids)])
            .expect("provider selection fixture");
        let provider = judge(&server);
        let request = ProviderSelectionRequest {
            user_text: "質問です".to_owned(),
            speech_act: "answer_question".to_owned(),
            state: ConversationCoreState::default(),
            candidates: provider_candidates(&pairs),
        };

        let first = provider.select_language_provider(&request).unwrap();
        let second = provider.select_language_provider(&request).unwrap();
        prop_assert_eq!(&first.provider_id, &ids[0]);
        prop_assert_eq!(&second.provider_id, &ids[0]);

        let requests = server.requests();
        prop_assert_eq!(requests.len(), 2);
        prop_assert_eq!(&requests[0].body, &requests[1].body);
        assert_no_marker(&requests[0].body, &pairs, "provider routing request");

        let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
        let state = state_of(&body);
        let wire = state["candidates"].as_array().unwrap();
        prop_assert_eq!(wire.len(), ids.len());
        for (index, candidate) in wire.iter().enumerate() {
            let object = candidate.as_object().unwrap();
            prop_assert_eq!(object.len(), 2);
            prop_assert!(object.contains_key("id"));
            prop_assert!(object.contains_key("telemetry"));
            prop_assert_eq!(object["id"].as_str(), Some(ids[index].as_str()));
        }
        let criteria = body["questions"]["language_provider"]["criteria"]
            .as_object()
            .unwrap();
        prop_assert_eq!(criteria.len(), ids.len());
        for id in &ids {
            prop_assert!(criteria.contains_key(id));
            prop_assert!(criteria[id].as_str().unwrap().contains("anonymous"));
        }
    }

    /// Response selection has the same blindness: the serialized candidate
    /// list omits `provider` and `model`, keeps only anonymous ids, and does
    /// not change between two identical calls.
    #[test]
    fn response_selection_blinds_vendor_identity_and_is_deterministic(
        pairs in vendor_pairs(),
    ) {
        let candidates = response_candidates(&pairs);
        let ids = candidates
            .iter()
            .map(|candidate| candidate.id.clone())
            .collect::<Vec<_>>();
        let server = FixtureServer::start(vec![response_selection_response(&ids[0], &ids)])
            .expect("response selection fixture");
        let provider = judge(&server);
        let request = LanguageResponseSelectionRequest {
            user_text: "質問です".to_owned(),
            speech_act: "answer_question".to_owned(),
            state: ConversationCoreState::default(),
            candidates,
        };

        let first = provider.select_language_response(&request).unwrap();
        let second = provider.select_language_response(&request).unwrap();
        prop_assert_eq!(&first.provider_id, &ids[0]);
        prop_assert_eq!(&second.provider_id, &ids[0]);

        let requests = server.requests();
        prop_assert_eq!(requests.len(), 2);
        prop_assert_eq!(&requests[0].body, &requests[1].body);
        assert_no_marker(&requests[0].body, &pairs, "response selection request");

        let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
        let state = state_of(&body);
        let wire = state["candidates"].as_array().unwrap();
        prop_assert_eq!(wire.len(), ids.len());
        for (index, candidate) in wire.iter().enumerate() {
            let object = candidate.as_object().unwrap();
            prop_assert!(!object.contains_key("provider"));
            prop_assert!(!object.contains_key("model"));
            prop_assert_eq!(object["id"].as_str(), Some(ids[index].as_str()));
        }
        let criteria = body["questions"]["response_candidate"]["criteria"]
            .as_object()
            .unwrap();
        prop_assert_eq!(criteria.len(), ids.len());
        for id in &ids {
            prop_assert!(criteria.contains_key(id));
            prop_assert!(criteria[id].as_str().unwrap().contains("anonymous"));
        }
    }

    /// The assessment batch is blinded too, and its question keys are bound
    /// to the anonymous candidate ids rather than to a provider position.
    /// The returned assessment names the anonymous id only.
    #[test]
    fn assessment_batch_blinds_vendor_identity_and_binds_anonymous_ids(
        pairs in vendor_pairs(),
    ) {
        let candidates = response_candidates(&pairs);
        let ids = candidates
            .iter()
            .map(|candidate| candidate.id.clone())
            .collect::<Vec<_>>();
        let server = FixtureServer::start(vec![assessment_response(&ids[0], &ids)])
            .expect("assessment fixture");
        let provider = judge(&server);
        let attempts = ids
            .iter()
            .map(|id| (id.clone(), 1_u8))
            .collect::<BTreeMap<_, _>>();
        let request = ResponseAssessmentRequest {
            selection: LanguageResponseSelectionRequest {
                user_text: "質問です".to_owned(),
                speech_act: "answer_question".to_owned(),
                state: ConversationCoreState::default(),
                candidates,
            },
            evidence: DecisionEvidence::new(serde_json::json!({
                "conversation_history": [],
            }))
            .unwrap(),
            attempts,
            usage_candidates: Vec::new(),
        };

        let first = provider.assess_responses(&request).unwrap();
        let second = provider.assess_responses(&request).unwrap();
        prop_assert_eq!(&first.candidate_id, &ids[0]);
        prop_assert_eq!(&second.candidate_id, &ids[0]);

        let requests = server.requests();
        prop_assert_eq!(requests.len(), 2);
        prop_assert_eq!(&requests[0].body, &requests[1].body);
        assert_no_marker(&requests[0].body, &pairs, "assessment request");

        let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
        let state = state_of(&body);
        let wire = state["selection"]["candidates"].as_array().unwrap();
        for (index, candidate) in wire.iter().enumerate() {
            let object = candidate.as_object().unwrap();
            prop_assert!(!object.contains_key("provider"));
            prop_assert!(!object.contains_key("model"));
            prop_assert_eq!(object["id"].as_str(), Some(ids[index].as_str()));
        }
        let questions = body["questions"].as_object().unwrap();
        for id in &ids {
            let grounding = format!("grounding_{}", id);
            let attribution = format!("attribution_{}", id);
            let task_fit = format!("task_fit_{}", id);
            let response_gate = format!("response_gate_{}", id);
            let repair_reason = format!("repair_reason_{}", id);
            prop_assert!(questions.contains_key(&grounding));
            prop_assert!(questions.contains_key(&attribution));
            prop_assert!(questions.contains_key(&task_fit));
            prop_assert!(questions.contains_key(&response_gate));
            prop_assert!(questions.contains_key(&repair_reason));
        }
        prop_assert_eq!(
            questions["response_candidate"]["criteria"].as_object().unwrap().len(),
            ids.len()
        );
    }

    /// Distinct candidate ids are accepted; a duplicate id is refused at the
    /// assessment boundary before any bytes reach the judge.
    #[test]
    fn duplicate_anonymous_ids_are_refused_before_the_wire(
        tag in vendor_tag(),
    ) {
        let duplicate = format!("candidate-{tag}");
        let candidates = (0..2)
            .map(|index| {
                let response = format!("duplicate-{index}");
                LanguageResponseCandidate {
                    id: duplicate.clone(),
                    provider: "vendor-a".to_owned(),
                    model: "model-a".to_owned(),
                    latency_ms: 0,
                    response_bytes: response.len(),
                    response_digest: content_digest(response.as_bytes()),
                    response,
                    telemetry: LanguageProviderTelemetry::default().snapshot(),
                }
            })
            .collect::<Vec<_>>();
        let request = ResponseAssessmentRequest {
            selection: LanguageResponseSelectionRequest {
                user_text: "質問です".to_owned(),
                speech_act: "answer_question".to_owned(),
                state: ConversationCoreState::default(),
                candidates,
            },
            evidence: DecisionEvidence::new(serde_json::json!({"conversation_history": []}))
                .unwrap(),
            attempts: BTreeMap::from([(duplicate, 1_u8)]),
            usage_candidates: Vec::new(),
        };
        let provider = JevDecisionProvider::new(TypesafeConfig {
            base_url: "http://127.0.0.1:1".to_owned(),
            model: JUDGE_MODEL.to_owned(),
            auth_env: String::new(),
            timeout_ms: 100,
        });
        match provider.assess_responses(&request) {
            Err(ConversationError::InvalidDecision(reason)) => {
                prop_assert!(reason.contains("unique"), "{reason}");
            }
            other => prop_assert!(false, "duplicate ids were not refused: {other:?}"),
        }
    }
}
