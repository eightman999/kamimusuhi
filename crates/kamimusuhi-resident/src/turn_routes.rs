//! Correlate replies with their actual local generation requests.
//! Only small, text-free summaries survive the turn. Neither attempt keys
//! nor response digests are exposed on the resident API or in the journal.
use crate::state::{RouteEvent, Shared};
use kamimusuhi_core::digest::content_digest;
use kamimusuhi_runtime::dialogue::RouteAssessment;
use serde_json::{Value, json};

#[derive(Default)]
pub(crate) struct TurnRoutes {
    calls: Vec<Call>,
    truncated: bool,
}

struct Call {
    event: RouteEvent,
    stage: &'static str,
    key: Option<String>,
    digest: Option<String>,
}

impl TurnRoutes {
    pub fn push(&mut self, event: RouteEvent, marker: Option<&str>, body: &Value) {
        if self.calls.len() >= 64 {
            self.truncated = true;
            return;
        }
        let (stage, key) = match marker {
            Some("decision") => ("decision", None),
            Some("evaluation") => ("evaluation", None),
            Some(s) if s.starts_with("generation:") => (
                "generation",
                s.strip_prefix("generation:").map(str::to_owned),
            ),
            _ => ("unknown", None),
        };
        let message = &body["choices"][0]["message"];
        let digest = if key.is_some()
            && event.ok
            && message["tool_calls"].as_array().is_none_or(Vec::is_empty)
        {
            message["content"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(|s| content_digest(s.as_bytes()))
        } else {
            None
        };
        self.calls.push(Call {
            event,
            stage,
            key,
            digest,
        });
    }

    pub fn last(self) -> Option<RouteEvent> {
        self.calls.into_iter().next_back().map(|c| c.event)
    }

    /// Match only a host-validated answer to a unique completed generation.
    /// Multiple tool rounds may share the same key. A changed expression
    /// or an ambiguous match gets no label.
    pub fn finish(self, shared: &Shared, reply: &Value) -> (Value, Vec<Value>, bool) {
        let assessments =
            serde_json::from_value::<Vec<RouteAssessment>>(reply["route_assessments"].clone())
                .unwrap_or_default();
        let mut selected = assessments.iter().filter(|a| a.selected);
        let valid = !self.truncated
            && if reply["error"] == "GATE_REFUSED" {
                reply.get("response").is_none()
                    && assessments
                        .iter()
                        .all(|a| !a.selected && a.accepted != Some(true))
            } else {
                selected.next().is_some_and(|a| {
                    a.accepted != Some(false)
                        && reply["response"]
                            .as_str()
                            .is_some_and(|s| content_digest(s.as_bytes()) == a.digest)
                }) && selected.next().is_none()
            };
        let mut primary = None;
        let mut routes = Vec::new();
        for call in &self.calls {
            let r = &call.event;
            let assessment = call
                .key
                .as_deref()
                .zip(call.digest.as_deref())
                .filter(|_| valid)
                .and_then(|(key, digest)| {
                    let mut matches = assessments.iter().filter(|a| a.key == key);
                    let item = matches.next()?;
                    if matches.next().is_some()
                        || item.digest != digest
                        || self
                            .calls
                            .iter()
                            .filter(|other| other.key == call.key && other.digest == call.digest)
                            .count()
                            != 1
                    {
                        return None;
                    }
                    Some(item)
                });
            let selected = assessment.is_some_and(|a| a.selected);
            let quality = assessment.and_then(|a| a.accepted);
            let recorded = if let (Some(pass), Some(tier), Some(model), Some(lane)) = (
                quality,
                &r.tier,
                &r.model,
                r.grounds.as_ref().and_then(|g| g.lane),
            ) && lane.is_chat()
                && shared.config.tiers.iter().any(|t| {
                    t.name == *tier
                        && (t.model == *model || t.identity_model_aliases.contains(model))
                }) {
                let mut health = shared
                    .route_health
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                health.get_mut(tier).lane_records[lane.index()]
                    .observe_chat_grade(pass, std::time::Instant::now());
                true
            } else {
                false
            };
            let summary = json!({
                "stage": call.stage, "lane": r.lane, "selected": selected,
                "quality_recorded": recorded,
                "quality_bps": quality.map(|pass| if pass { 10000 } else { 0 }),
                "ok": r.ok, "tier": r.tier, "model": r.model, "billing": r.billing,
                "selection_reason": r.selection_reason, "latency_ms": r.latency_ms,
                "prompt_tokens": r.prompt_tokens, "completion_tokens": r.completion_tokens,
                "cached_tokens": r.cached_tokens, "cache_write_tokens": r.cache_write_tokens,
                "cost_usd": r.cost_usd, "cost_kind": r.cost_kind,
            });
            if selected {
                primary = Some(summary.clone());
            }
            routes.push(summary);
        }
        // Preserve compatibility with single-call older hosts. Never show a
        // judge's route as the generator when no matching answer was found.
        if primary.is_none() && routes.len() == 1 && routes[0]["stage"] == "unknown" {
            primary = Some(routes[0].clone());
        }
        (primary.unwrap_or(Value::Null), routes, self.truncated)
    }
}

#[cfg(test)]
mod tests;
