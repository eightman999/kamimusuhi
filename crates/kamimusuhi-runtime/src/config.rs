//! Declarative runtime configuration.
//!
//! The config says which *implementation* currently fills each cognitive
//! *slot*, and how to reach it. It is runtime infrastructure and nothing else:
//! it holds no `IndividualId`, so losing or rewriting it cannot lose, fork or
//! migrate the individual. Swapping `fake-a` for `openai-compatible` is a
//! substitution of thinking capacity, never a migration of who is thinking.
//!
//! **No credential is stored here.** A provider entry names the *environment
//! variable* its bearer token lives in; the token itself is read at call time
//! and never written to this file, to the database, or to the trace. That is
//! why swapping providers cannot leak one provider's secret into another's
//! records, and why this file is safe to keep beside a runtime directory.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use kamimusuhi_core::ids::PersonaBackendId;
use kamimusuhi_core::ids::{NodeId, ResourceId};
use kamimusuhi_core::mutation::UnknownVocabulary;
use kamimusuhi_core::persona::PersonaCore;
use kamimusuhi_core::persona_seed::{PersonaSeed, V0_SEED_ID, v0_seed};
use kamimusuhi_core::resources::{CognitiveResource, ResourceRegistry, ResourceSlot};
use kamimusuhi_core::routing::{
    CostClass, HealthState, LatencyClass, LocalityClass, Modality, Precedence, PrivacyConstraint,
    QualityTier, ResourceCapabilities,
};
use kamimusuhi_persona_http::{OpenAiCompatiblePersona, PersonaBackendConfig};
use kamimusuhi_resource_http::{OpenAiCompatibleConfig, OpenAiCompatibleResource, TrustAnchors};
use kamimusuhi_testkit::FakePersonaCore;
use kamimusuhi_testkit::{FakeResource, UnavailableResource};
use serde::{Deserialize, Serialize};

use crate::error::RuntimeError;

/// The cognitive role the scenario fills. One slot is enough to prove that a
/// role outlives the implementation behind it.
pub const GENERAL_SLOT: &str = "general";

/// Which implementation fills a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResourceImplementation {
    FakeA,
    FakeB,
    /// Always fails. Present so the error path is configurable rather than
    /// only reachable from unit tests.
    FakeUnavailable,
    /// A real HTTP provider speaking the OpenAI chat-completions shape.
    /// Needs a matching [`ProviderConfig`] for the same slot.
    OpenaiCompatible,
}

impl ResourceImplementation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FakeA => "fake-a",
            Self::FakeB => "fake-b",
            Self::FakeUnavailable => "fake-unavailable",
            Self::OpenaiCompatible => "openai-compatible",
        }
    }

    /// Whether this implementation talks to something outside the process.
    pub const fn is_networked(self) -> bool {
        matches!(self, Self::OpenaiCompatible)
    }
}

impl fmt::Display for ResourceImplementation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ResourceImplementation {
    type Err = UnknownVocabulary;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "fake-a" => Self::FakeA,
            "fake-b" => Self::FakeB,
            "fake-unavailable" => Self::FakeUnavailable,
            "openai-compatible" => Self::OpenaiCompatible,
            other => return Err(UnknownVocabulary::new("resource_implementation", other)),
        })
    }
}

/// How to reach one HTTP provider.
///
/// Everything here is non-secret configuration. `auth_env` is the *name* of an
/// environment variable, not its value — that distinction is the whole reason
/// this struct can be serialized at all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// e.g. `http://127.0.0.1:11434/v1`.
    pub base_url: String,
    pub model: String,
    /// Name of the environment variable holding the bearer token. `None` for a
    /// local endpoint that needs no credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_env: Option<String>,
    /// Deadline for one logical call, retries included.
    pub timeout_ms: u64,
    /// Physical attempts the adapter may make. 1 disables retry.
    pub max_attempts: u32,
    /// Fixed pause between attempts.
    pub retry_backoff_ms: u64,
    /// Distinguishes two configured providers from each other in
    /// `resource_calls`. Stable per configured provider, not per request.
    pub resource_id: ResourceId,
    /// A PEM file of root certificates, for an endpoint served by a private
    /// CA. Absent means the bundled public root set. There is deliberately no
    /// setting that disables verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_root_ca_path: Option<std::path::PathBuf>,
    /// What the operator declares this provider to be, for routing. Asserted,
    /// not measured: a provider does not get to describe itself.
    #[serde(default = "default_provider_capabilities")]
    pub capabilities: ResourceCapabilities,
}

/// An external, cheap-but-not-free, interactive-speed, standard-quality
/// provider: the conservative reading of an endpoint an operator pointed us at.
fn default_provider_capabilities() -> ResourceCapabilities {
    ResourceCapabilities {
        locality: LocalityClass::External,
        precedence: Precedence::Ordinary,
        modalities: [Modality::Text].into_iter().collect(),
        context_capacity: 8_192,
        latency: LatencyClass::Fast,
        cost: CostClass::Low,
        quality: QualityTier::Standard,
        health: HealthState::Healthy,
    }
}

impl ProviderConfig {
    fn build(&self, slot: &str) -> Result<Arc<dyn CognitiveResource>, RuntimeError> {
        let config = OpenAiCompatibleConfig::new(
            self.resource_id,
            self.base_url.clone(),
            self.model.clone(),
        )
        .with_timeout_ms(self.timeout_ms)
        .with_max_attempts(self.max_attempts)
        .with_retry_backoff_ms(self.retry_backoff_ms)
        .with_auth_env(self.auth_env.clone())
        .with_capabilities(self.capabilities.clone())
        .with_trust_anchors(match &self.tls_root_ca_path {
            Some(path) => TrustAnchors::PemFile(path.clone()),
            None => TrustAnchors::Webpki,
        });
        config
            .validate()
            .map_err(|message| RuntimeError::ProviderConfig {
                slot: slot.to_owned(),
                message,
            })?;
        Ok(Arc::new(OpenAiCompatibleResource::new(config)))
    }
}

/// Which Persona Core speaks as the individual.
///
/// A separate namespace from [`RuntimeConfig::resources`] on purpose: a
/// Persona backend is what expresses, a resource is something a turn delegates
/// to. Nothing here is ever offered to the router, and a resource slot is
/// never used as the Persona execution backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PersonaBackendKind {
    /// The deterministic fixture. Not a model.
    Fake,
    /// A host-bound language organ. No default persona or HTTP fallback.
    Embedded,
    /// A model behind an OpenAI-compatible endpoint.
    OpenaiCompatible,
}

impl PersonaBackendKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fake => "fake",
            Self::Embedded => "embedded",
            Self::OpenaiCompatible => "openai-compatible",
        }
    }
}

impl fmt::Display for PersonaBackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PersonaBackendKind {
    type Err = UnknownVocabulary;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "fake" => Self::Fake,
            "embedded" => Self::Embedded,
            "openai-compatible" => Self::OpenaiCompatible,
            other => return Err(UnknownVocabulary::new("persona_backend", other)),
        })
    }
}

/// How to reach a model-backed Persona Core. Non-secret, like
/// [`ProviderConfig`]: `auth_env` names a variable, never a token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonaProviderConfig {
    pub backend_id: PersonaBackendId,
    /// Operator-declared data boundary. Missing declarations are external,
    /// never inferred from a hostname or from the model's own claims.
    #[serde(default = "default_persona_locality")]
    pub locality: LocalityClass,
    pub base_url: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_env: Option<String>,
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_root_ca_path: Option<std::path::PathBuf>,
    /// Overrides the default framing that tells the model which sections are
    /// the individual's own and which are borrowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_instruction: Option<String>,
    /// Whether the model thinks before answering. Off by default: ordinary
    /// dialogue and tool calls do not need reasoning tokens.
    #[serde(default)]
    pub reasoning: ReasoningSetting,
    /// Provider-specific fields merged into every chat request (for example
    /// sampling parameters). The turn's own keys cannot be replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_body: Option<serde_json::Map<String, serde_json::Value>>,
}

/// See [`kamimusuhi_persona_http::ReasoningMode`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningSetting {
    #[default]
    Off,
    On,
    /// Off, except for host-requested repair or clarification turns.
    Auto,
}

/// Which engine performs the host's bounded preparation and quality decisions.
/// Auto keeps a configured Jev, otherwise uses the primary Persona API. A
/// deterministic fixture without an API retains local rule-based decisions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionSetting {
    #[default]
    Auto,
    PersonaApi,
    Typesafe,
    RuleBased,
}

impl ReasoningSetting {
    pub const fn to_backend(self) -> kamimusuhi_persona_http::ReasoningMode {
        match self {
            Self::Off => kamimusuhi_persona_http::ReasoningMode::Off,
            Self::On => kamimusuhi_persona_http::ReasoningMode::On,
            Self::Auto => kamimusuhi_persona_http::ReasoningMode::Auto,
        }
    }
}

fn default_persona_locality() -> LocalityClass {
    LocalityClass::External
}

impl PersonaProviderConfig {
    /// Decision calls borrow this provider's transport, never its voice or
    /// tools. Memory authority continues to belong to the host/kernel.
    pub(crate) fn build_decision_backend(&self) -> Result<OpenAiCompatiblePersona, RuntimeError> {
        if self.locality == LocalityClass::InProcess {
            return Err(RuntimeError::PersonaConfig {
                message: "HTTP decision backend cannot declare in_process locality".to_owned(),
            });
        }
        let config =
            PersonaBackendConfig::new(self.backend_id, self.base_url.clone(), self.model.clone())
                .with_timeout_ms(self.timeout_ms)
                .with_auth_env(self.auth_env.clone())
                .with_trust_anchors(match &self.tls_root_ca_path {
                    Some(path) => TrustAnchors::PemFile(path.clone()),
                    None => TrustAnchors::Webpki,
                })
                .with_extra_body(self.extra_body.clone());
        config
            .validate()
            .map_err(|message| RuntimeError::PersonaConfig { message })?;
        Ok(OpenAiCompatiblePersona::new(config))
    }

    /// Validate and build one language-organ Persona without changing the
    /// configured primary Persona setting. Additional GUI-registered organs
    /// use this same adapter and the same secret boundary.
    pub fn build_persona(&self) -> Result<Box<dyn PersonaCore>, RuntimeError> {
        self.build_persona_with_tools(None)
    }

    /// As [`Self::build_persona`], offering the model an operator-configured
    /// read-only tool server (see [`ToolServerSetting`]).
    pub fn build_persona_with_tools(
        &self,
        tools: Option<&ToolServerSetting>,
    ) -> Result<Box<dyn PersonaCore>, RuntimeError> {
        self.build_persona_with(tools, &AvatarIdentity::default())
    }

    /// As [`Self::build_persona_with_tools`], also naming the individual's
    /// avatar (and what else refers to it) in dialogue.
    pub fn build_persona_with(
        &self,
        tools: Option<&ToolServerSetting>,
        identity: &AvatarIdentity<'_>,
    ) -> Result<Box<dyn PersonaCore>, RuntimeError> {
        if self.locality == LocalityClass::InProcess {
            return Err(RuntimeError::PersonaConfig {
                message: "HTTP Persona cannot declare in_process locality".to_owned(),
            });
        }
        let mut config =
            PersonaBackendConfig::new(self.backend_id, self.base_url.clone(), self.model.clone())
                .with_timeout_ms(self.timeout_ms)
                .with_auth_env(self.auth_env.clone())
                .with_trust_anchors(match &self.tls_root_ca_path {
                    Some(path) => TrustAnchors::PemFile(path.clone()),
                    None => TrustAnchors::Webpki,
                });
        if let Some(instruction) = &self.system_instruction {
            config = config.with_system_instruction(instruction.clone());
        }
        config = config
            .with_tools(tools.map(ToolServerSetting::to_backend))
            .with_display_name(identity.name)
            .with_identity(identity.aliases, identity.self_description)
            .with_reasoning(self.reasoning.to_backend())
            .with_extra_body(self.extra_body.clone());
        config
            .validate()
            .map_err(|message| RuntimeError::PersonaConfig { message })?;
        Ok(Box::new(OpenAiCompatiblePersona::new(config)))
    }
}

/// Which disposition the Persona backend starts from.
///
/// Configuration, and only configuration. There is deliberately no variant
/// that reads a seed from the database, from the Library, or from anything a
/// model produced: a seed is what an operator wrote, and the only way to
/// change one is to edit this setting. That is why changing a seed is not a
/// canonical mutation and cannot be dressed up as one — there is no code path
/// through which a mutation could reach it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "seed", rename_all = "snake_case")]
pub enum PersonaSeedSetting {
    /// The built-in v0 disposition.
    #[default]
    V0,
    /// A disposition the operator wrote out in full.
    Inline(Box<PersonaSeed>),
    /// No disposition at all. The backend is given no PERSONA_SEED section.
    None,
}

impl PersonaSeedSetting {
    /// Resolve to the seed itself, refusing one whose digest no longer matches
    /// its content — an edited seed with a stale digest is an operator
    /// mistake, and accepting it would make the digest meaningless.
    pub fn resolve(&self) -> Result<Option<PersonaSeed>, RuntimeError> {
        let seed = match self {
            Self::None => return Ok(None),
            Self::V0 => v0_seed(V0_SEED_ID),
            Self::Inline(seed) => (**seed).clone(),
        };
        seed.validate()
            .map_err(|message| RuntimeError::PersonaConfig {
                message: format!("persona seed: {message}"),
            })?;
        Ok(Some(seed))
    }
}

/// Build an HTTP reflector from a persona-style provider entry. Same wire
/// protocol as the persona backend; the reflection contract differs in what
/// the prompt asks for and how the output is validated.
fn build_http_reflector(
    provider: &PersonaProviderConfig,
) -> Result<Box<dyn kamimusuhi_core::c0::Reflector>, RuntimeError> {
    let config = kamimusuhi_persona_http::ReflectorBackendConfig::new(
        provider.backend_id,
        provider.base_url.clone(),
        provider.model.clone(),
    )
    .with_timeout_ms(provider.timeout_ms)
    .with_auth_env(provider.auth_env.clone())
    .with_trust_anchors(match &provider.tls_root_ca_path {
        Some(path) => TrustAnchors::PemFile(path.clone()),
        None => TrustAnchors::Webpki,
    });
    config
        .validate()
        .map_err(|message| RuntimeError::PersonaConfig { message })?;
    Ok(Box::new(
        kamimusuhi_persona_http::OpenAiCompatibleReflector::new(config),
    ))
}

/// The Persona namespace of the runtime config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonaSetting {
    pub backend: PersonaBackendKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<PersonaProviderConfig>,
    /// The disposition, independent of the backend running it. Replacing the
    /// backend leaves it untouched, which is the point of having it here.
    #[serde(default)]
    pub seed: PersonaSeedSetting,
}

impl Default for PersonaSetting {
    fn default() -> Self {
        Self {
            backend: PersonaBackendKind::Fake,
            provider: None,
            seed: PersonaSeedSetting::default(),
        }
    }
}

impl PersonaSetting {
    /// Apply the turn's privacy constraint before any dispatch or state write.
    /// Being a Persona rather than a resource is not permission to export
    /// the workspace. This check does not register the Persona in the router.
    pub fn check_privacy(&self, privacy: PrivacyConstraint) -> Result<(), RuntimeError> {
        let locality = match self.backend {
            PersonaBackendKind::Fake => LocalityClass::InProcess,
            PersonaBackendKind::Embedded => {
                if self.provider.is_some() || self.seed != PersonaSeedSetting::None {
                    return Err(RuntimeError::PersonaConfig {
                        message: "embedded organs cannot have a persona provider or seed".into(),
                    });
                }
                LocalityClass::InProcess
            }
            PersonaBackendKind::OpenaiCompatible => {
                let provider =
                    self.provider
                        .as_ref()
                        .ok_or_else(|| RuntimeError::PersonaConfig {
                            message: "openai-compatible needs a persona provider entry".to_owned(),
                        })?;
                if provider.locality == LocalityClass::InProcess {
                    return Err(RuntimeError::PersonaConfig {
                        message: "HTTP Persona cannot declare in_process locality".to_owned(),
                    });
                }
                provider.locality
            }
        };
        if !privacy.admits(locality) {
            return Err(RuntimeError::PersonaPrivacy { privacy, locality });
        }
        Ok(())
    }

    /// Build the Persona Core this setting describes.
    pub fn build(&self) -> Result<Box<dyn PersonaCore>, RuntimeError> {
        self.build_with_tools(None)
    }

    pub fn build_with_tools(
        &self,
        tools: Option<&ToolServerSetting>,
    ) -> Result<Box<dyn PersonaCore>, RuntimeError> {
        self.build_with(tools, &AvatarIdentity::default())
    }

    pub fn build_with(
        &self,
        tools: Option<&ToolServerSetting>,
        identity: &AvatarIdentity<'_>,
    ) -> Result<Box<dyn PersonaCore>, RuntimeError> {
        self.check_privacy(PrivacyConstraint::Unconstrained)?;
        match self.backend {
            PersonaBackendKind::Fake => Ok(Box::new(FakePersonaCore)),
            PersonaBackendKind::Embedded => Err(RuntimeError::PersonaConfig {
                message: "embedded language organ requires its host".into(),
            }),
            PersonaBackendKind::OpenaiCompatible => {
                let provider =
                    self.provider
                        .as_ref()
                        .ok_or_else(|| RuntimeError::PersonaConfig {
                            message: "openai-compatible needs a persona provider entry".to_owned(),
                        })?;
                provider.build_persona_with(tools, identity)
            }
        }
    }
}

/// Which implementation fills the reflection slot.
///
/// `Mirror` (the default) reuses whatever the persona slot is configured
/// with — a fake persona pairs with the fake reflector, an HTTP persona
/// endpoint is asked to reflect over the same wire protocol. The choice is
/// recorded in every reflection report, because "the model evaluated itself"
/// is a materially different claim than "a separate evaluator did".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReflectorBackend {
    /// Use the persona backend's implementation and provider entry.
    #[default]
    Mirror,
    /// The deterministic fixture reflector.
    Fake,
    /// A model behind an OpenAI-compatible endpoint.
    OpenaiCompatible,
}

impl ReflectorBackend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mirror => "mirror",
            Self::Fake => "fake",
            Self::OpenaiCompatible => "openai-compatible",
        }
    }
}

impl fmt::Display for ReflectorBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ReflectorBackend {
    type Err = UnknownVocabulary;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "mirror" => Self::Mirror,
            "fake" => Self::Fake,
            "openai-compatible" => Self::OpenaiCompatible,
            other => return Err(UnknownVocabulary::new("reflector_backend", other)),
        })
    }
}

/// The reflector slot: which implementation reflects on recent experience.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReflectorSetting {
    #[serde(default)]
    pub backend: ReflectorBackend,
    /// Provider entry for `openai-compatible`; ignored for `fake`, and for
    /// `mirror` (which always uses the persona provider entry).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<PersonaProviderConfig>,
}

/// C0 derived-lane configuration. Runtime infrastructure: intervals and
/// limits, not semantics — the gate, the policy and the store decide what
/// actually happens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct C0Config {
    /// Run a reflection cycle every N turns in `chat`. 0 = only on `/reflect`
    /// or the `reflect` command.
    pub reflection_interval_turns: u32,
    /// Bounds for input-free reflection; the resident's cognition config
    /// explicitly enables scheduling. Manual `reflect` remains independent.
    pub idle: crate::idle_cognition::IdleCognitionPolicy,
    /// Whether a gate-passed proposal activates immediately. When false the
    /// gate still runs and records its decision; activation stays manual.
    pub auto_activate: bool,
    /// Recent user inputs a proposal replay evaluates against.
    pub replay_turns: usize,
    #[serde(default)]
    pub reflector: ReflectorSetting,
}

impl Default for C0Config {
    fn default() -> Self {
        Self {
            reflection_interval_turns: 0,
            idle: crate::idle_cognition::IdleCognitionPolicy::default(),
            auto_activate: true,
            replay_turns: 4,
            reflector: ReflectorSetting::default(),
        }
    }
}

/// On-disk runtime configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeConfig {
    /// Config format version. Refuse what this build does not understand
    /// rather than guessing.
    pub config_version: u32,
    /// This host. Stable across restarts on the same machine, and part of the
    /// writer identity — but not the identity of the individual.
    pub node_id: NodeId,
    /// Who speaks as the individual. Its own namespace: never a router
    /// candidate, never confused with a delegated resource.
    #[serde(default)]
    pub persona: PersonaSetting,
    #[serde(default)]
    pub decision: DecisionSetting,
    /// Extra language organs registered by the operator. They are separate
    /// from the primary Persona and are offered to Jev as turn-local choices;
    /// none of them is a router resource or a source of canonical state.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub language_providers: BTreeMap<String, PersonaProviderConfig>,
    /// Host deadline per language race, decision call, or repair (1..=600000 ms).
    /// Independent of the provider's own cooperative transport timeout.
    #[serde(default = "default_provider_timeout_ms")]
    pub provider_timeout_ms: u64,
    /// C0 derived-lane runtime knobs. The lane itself lives in the store;
    /// this only configures how often reflection runs and which reflector
    /// fills the slot.
    #[serde(default)]
    pub c0: C0Config,
    /// Operator-selected experimental organism, separate from canonical identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mio: Option<crate::mio::MioBinding>,
    /// slot → implementation, for delegation. The router chooses among these
    /// and only these.
    pub resources: BTreeMap<String, ResourceImplementation>,
    /// slot → how to reach its provider, when the implementation is networked.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, ProviderConfig>,
    /// Read-only tool server offered to model-backed Persona/language organs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolServerSetting>,
    /// Reference material the host consults on every dialogue turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<crate::reference::ReferenceSetting>,
    /// The name the individual answers to in dialogue (avatar name). A
    /// presentation setting: it does not change the individual's identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_name: Option<String>,
    /// Other names for the same individual (e.g. `Mio`, `みお`). Presentation
    /// only, like `avatar_name`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub avatar_aliases: Vec<String>,
    /// Operator-authored description of what the individual is and runs on,
    /// given to the model so it answers questions about itself as itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_self_description: Option<String>,
    /// Whether the genome's `exploration_probability` may admit uncertain,
    /// non-baseline recall candidates into the workspace. Off by default:
    /// the legacy behaviour (uncertain candidates are dropped) is unchanged
    /// unless an operator or a harness turns this on. Opportunities and
    /// draws are still recorded while off, so the branch is observable
    /// before it is enabled.
    #[serde(default)]
    pub genome_exploration: bool,
}

/// Who the Persona speaks as: display name, aliases and self description.
#[derive(Debug, Clone, Copy, Default)]
pub struct AvatarIdentity<'a> {
    pub name: Option<&'a str>,
    pub aliases: &'a [String],
    pub self_description: Option<&'a str>,
}

/// An MCP-like tool server (the resident's `/v1/tools`). Every tool it
/// exposes is read-only; results are external material recorded per turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolServerSetting {
    /// e.g. `http://127.0.0.1:7860`.
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_env: Option<String>,
    #[serde(default = "default_tool_rounds")]
    pub max_rounds: u32,
    #[serde(default = "default_tool_timeout_ms")]
    pub timeout_ms: u64,
    /// Tool names offered. Empty offers every tool the server lists.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed: Vec<String>,
    /// Tools offered from the first round; the other allowed tools are
    /// discoverable via `tool_catalog` / `tool_enable`. Absent: built-in
    /// tools upfront, MCP tools (`mcp__*`) discoverable. `["*"]` offers all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core: Option<Vec<String>>,
}

const fn default_tool_rounds() -> u32 {
    16
}

const fn default_tool_timeout_ms() -> u64 {
    180_000
}

impl ToolServerSetting {
    pub fn to_backend(&self) -> kamimusuhi_persona_http::ToolServerConfig {
        let mut config = kamimusuhi_persona_http::ToolServerConfig::new(self.base_url.clone());
        config.auth_env = self.auth_env.clone();
        config.max_rounds = self.max_rounds;
        config.timeout_ms = self.timeout_ms;
        config.allowed = self.allowed.clone();
        config.core = self.core.clone();
        config
    }
}

const fn default_provider_timeout_ms() -> u64 {
    300_000
}

impl RuntimeConfig {
    pub const VERSION: u32 = 1;
    pub const FILE_NAME: &'static str = "runtime.json";

    pub fn new(node_id: NodeId, general: ResourceImplementation) -> Self {
        let mut resources = BTreeMap::new();
        resources.insert(GENERAL_SLOT.to_owned(), general);
        Self {
            config_version: Self::VERSION,
            node_id,
            persona: PersonaSetting::default(),
            decision: DecisionSetting::default(),
            language_providers: BTreeMap::new(),
            provider_timeout_ms: default_provider_timeout_ms(),
            c0: C0Config::default(),
            mio: None,
            resources,
            providers: BTreeMap::new(),
            tools: None,
            reference: None,
            avatar_name: None,
            avatar_aliases: Vec::new(),
            avatar_self_description: None,
            genome_exploration: false,
        }
    }

    /// Build the Persona Core. Deliberately separate from
    /// [`Self::build_registry`]: the two namespaces never mix.
    pub fn build_persona(&self) -> Result<Box<dyn PersonaCore>, RuntimeError> {
        self.persona
            .build_with(self.tools.as_ref(), &self.avatar_identity())
    }

    /// Replay evaluates an expression, never repeats its historical tools.
    pub fn build_replay_persona(&self) -> Result<Box<dyn PersonaCore>, RuntimeError> {
        self.persona.build_with(None, &self.avatar_identity())
    }

    /// Build an additional language organ with the same tool access as the
    /// primary Persona.
    pub fn build_language_provider(
        &self,
        provider: &PersonaProviderConfig,
    ) -> Result<Box<dyn PersonaCore>, RuntimeError> {
        provider.build_persona_with(self.tools.as_ref(), &self.avatar_identity())
    }

    fn avatar_identity(&self) -> AvatarIdentity<'_> {
        AvatarIdentity {
            name: self.avatar_name.as_deref(),
            aliases: &self.avatar_aliases,
            self_description: self.avatar_self_description.as_deref(),
        }
    }

    /// Build the reflector this config selects. `Mirror` resolves against the
    /// persona setting, so the default needs no extra configuration.
    pub fn reflector_locality(&self) -> Result<LocalityClass, RuntimeError> {
        match self.c0.reflector.backend {
            ReflectorBackend::Fake => Ok(LocalityClass::InProcess),
            ReflectorBackend::Mirror if self.persona.backend == PersonaBackendKind::Fake => {
                Ok(LocalityClass::InProcess)
            }
            ReflectorBackend::Mirror => self
                .persona
                .provider
                .as_ref()
                .map(|provider| provider.locality)
                .ok_or_else(|| RuntimeError::PersonaConfig {
                    message: "mirror reflector needs a persona provider entry".to_owned(),
                }),
            ReflectorBackend::OpenaiCompatible => self
                .c0
                .reflector
                .provider
                .as_ref()
                .map(|provider| provider.locality)
                .ok_or_else(|| RuntimeError::PersonaConfig {
                    message: "openai-compatible reflector needs a provider entry".to_owned(),
                }),
        }
    }

    pub fn check_reflector_privacy(&self, privacy: PrivacyConstraint) -> Result<(), RuntimeError> {
        let locality = self.reflector_locality()?;
        if privacy.admits(locality) {
            Ok(())
        } else {
            Err(RuntimeError::PersonaPrivacy { privacy, locality })
        }
    }

    pub fn build_reflector(&self) -> Result<Box<dyn kamimusuhi_core::c0::Reflector>, RuntimeError> {
        match self.c0.reflector.backend {
            ReflectorBackend::Fake => Ok(Box::new(kamimusuhi_testkit::FakeReflector::default())),
            ReflectorBackend::Mirror => match self.persona.backend {
                PersonaBackendKind::Embedded => Err(RuntimeError::PersonaConfig {
                    message: "embedded language organ is not a reflector".into(),
                }),
                PersonaBackendKind::Fake => {
                    Ok(Box::new(kamimusuhi_testkit::FakeReflector::default()))
                }
                PersonaBackendKind::OpenaiCompatible => {
                    let provider = self.persona.provider.as_ref().ok_or_else(|| {
                        RuntimeError::PersonaConfig {
                            message: "mirror reflector needs a persona provider entry".to_owned(),
                        }
                    })?;
                    build_http_reflector(provider)
                }
            },
            ReflectorBackend::OpenaiCompatible => {
                let provider = self.c0.reflector.provider.as_ref().ok_or_else(|| {
                    RuntimeError::PersonaConfig {
                        message: "openai-compatible reflector needs a provider entry".to_owned(),
                    }
                })?;
                build_http_reflector(provider)
            }
        }
    }

    /// The configured disposition, if any. Separate from
    /// [`Self::build_persona`]: the seed outlives any particular backend.
    pub fn persona_seed(&self) -> Result<Option<PersonaSeed>, RuntimeError> {
        self.persona.seed.resolve()
    }

    pub fn provider_timeout(&self) -> Result<std::time::Duration, RuntimeError> {
        if !(1..=1_800_000).contains(&self.provider_timeout_ms) {
            return Err(RuntimeError::Usage(
                "provider_timeout_ms must be 1..=1800000".to_owned(),
            ));
        }
        Ok(std::time::Duration::from_millis(self.provider_timeout_ms))
    }

    pub fn load(path: &Path) -> Result<Self, RuntimeError> {
        let text = std::fs::read_to_string(path).map_err(|source| RuntimeError::ConfigIo {
            path: path.display().to_string(),
            message: source.to_string(),
        })?;
        let config: Self =
            serde_json::from_str(&text).map_err(|source| RuntimeError::ConfigMalformed {
                path: path.display().to_string(),
                message: source.to_string(),
            })?;
        if config.config_version != Self::VERSION {
            return Err(RuntimeError::ConfigVersion {
                found: config.config_version,
                supported: Self::VERSION,
            });
        }
        config.provider_timeout()?;
        if config.node_id.is_nil() {
            return Err(RuntimeError::ConfigMalformed {
                path: path.display().to_string(),
                message: "node_id is nil".to_owned(),
            });
        }
        Ok(config)
    }

    pub fn save(&self, path: &Path) -> Result<(), RuntimeError> {
        let mut text =
            serde_json::to_string_pretty(self).map_err(|source| RuntimeError::ConfigMalformed {
                path: path.display().to_string(),
                message: source.to_string(),
            })?;
        text.push('\n');
        std::fs::write(path, text).map_err(|source| RuntimeError::ConfigIo {
            path: path.display().to_string(),
            message: source.to_string(),
        })
    }

    pub fn implementation(&self, slot: &str) -> Option<ResourceImplementation> {
        self.resources.get(slot).copied()
    }

    /// Point a slot at a different implementation.
    ///
    /// Returns what was there before. This is the whole of "replacing the
    /// resource": no canonical write happens, and the caller still has the
    /// same individual afterwards.
    pub fn set_implementation(
        &mut self,
        slot: &str,
        implementation: ResourceImplementation,
    ) -> Option<ResourceImplementation> {
        self.resources
            .insert(slot.to_owned(), implementation)
            .filter(|previous| *previous != implementation)
    }

    pub fn set_provider(&mut self, slot: &str, provider: ProviderConfig) {
        self.providers.insert(slot.to_owned(), provider);
    }

    pub fn set_language_provider(
        &mut self,
        id: &str,
        provider: PersonaProviderConfig,
    ) -> Result<Option<PersonaProviderConfig>, RuntimeError> {
        validate_language_provider_id(id)?;
        provider.build_persona()?;
        Ok(self.language_providers.insert(id.to_owned(), provider))
    }

    pub fn remove_language_provider(&mut self, id: &str) -> Option<PersonaProviderConfig> {
        self.language_providers.remove(id)
    }

    pub fn provider(&self, slot: &str) -> Option<&ProviderConfig> {
        self.providers.get(slot)
    }

    /// Build the registry this config describes.
    ///
    /// The registry is rebuilt from the file on every start and is never
    /// persisted as part of the individual.
    pub fn build_registry(&self) -> Result<ResourceRegistry, RuntimeError> {
        let mut registry = ResourceRegistry::new();
        for (slot, implementation) in &self.resources {
            let resource: Arc<dyn CognitiveResource> = match implementation {
                ResourceImplementation::FakeA => Arc::new(FakeResource::a()),
                ResourceImplementation::FakeB => Arc::new(FakeResource::b()),
                ResourceImplementation::FakeUnavailable => Arc::new(UnavailableResource),
                ResourceImplementation::OpenaiCompatible => self
                    .providers
                    .get(slot)
                    .ok_or_else(|| RuntimeError::ProviderConfig {
                        slot: slot.clone(),
                        message: "openai-compatible needs a provider entry for this slot"
                            .to_owned(),
                    })?
                    .build(slot)?,
            };
            registry
                .register(ResourceSlot::new(slot.clone()), resource)
                .map_err(|source| RuntimeError::ResourceRegistry {
                    message: source.to_string(),
                })?;
        }
        Ok(registry)
    }
}

pub fn validate_language_provider_id(id: &str) -> Result<(), RuntimeError> {
    if id.is_empty()
        || id.len() > 48
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(RuntimeError::PersonaConfig {
            message: "language provider id must be 1-48 ASCII letters, digits, '.', '_' or '-'"
                .to_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> RuntimeConfig {
        RuntimeConfig::new(NodeId::from_u128(0x0E), ResourceImplementation::FakeA)
    }

    fn provider() -> ProviderConfig {
        ProviderConfig {
            base_url: "http://127.0.0.1:1/v1".to_owned(),
            model: "test-model".to_owned(),
            auth_env: Some("KAMIMUSUHI_TEST_TOKEN".to_owned()),
            timeout_ms: 250,
            max_attempts: 2,
            retry_backoff_ms: 1,
            resource_id: ResourceId::from_u128(0x0B01),
            tls_root_ca_path: None,
            capabilities: default_provider_capabilities(),
        }
    }

    #[test]
    fn config_round_trips_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(RuntimeConfig::FILE_NAME);
        let mut written = config();
        written.set_implementation(GENERAL_SLOT, ResourceImplementation::OpenaiCompatible);
        written.set_provider(GENERAL_SLOT, provider());
        written.save(&path).unwrap();
        assert_eq!(RuntimeConfig::load(&path).unwrap(), written);
    }

    #[test]
    fn provider_deadline_defaults_for_old_configs_and_refuses_unbounded_values() {
        let mut value = serde_json::to_value(config()).unwrap();
        value.as_object_mut().unwrap().remove("provider_timeout_ms");
        let mut restored: RuntimeConfig = serde_json::from_value(value).unwrap();
        assert_eq!(
            restored.provider_timeout().unwrap(),
            std::time::Duration::from_secs(300)
        );
        for invalid in [0, 1_800_001, u64::MAX] {
            restored.provider_timeout_ms = invalid;
            assert!(restored.provider_timeout().is_err());
        }
        restored.provider_timeout_ms = 42;
        assert_eq!(
            restored.provider_timeout().unwrap(),
            std::time::Duration::from_millis(42)
        );
    }

    #[test]
    fn config_holds_no_individual_and_no_credential() {
        let mut with_provider = config();
        with_provider.set_provider(GENERAL_SLOT, provider());
        let text = serde_json::to_string(&with_provider).unwrap();
        assert!(!text.contains("individual"));
        // The variable's *name* is configuration; its value never lands here.
        assert!(text.contains("KAMIMUSUHI_TEST_TOKEN"));
        for forbidden in ["Bearer", "sk-", "password", "secret_value"] {
            assert!(!text.contains(forbidden), "config mentions {forbidden}");
        }
    }

    #[test]
    fn a_future_config_version_is_refused_rather_than_guessed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(RuntimeConfig::FILE_NAME);
        let mut future = config();
        future.config_version = 99;
        future.save(&path).unwrap();
        assert!(matches!(
            RuntimeConfig::load(&path),
            Err(RuntimeError::ConfigVersion {
                found: 99,
                supported: 1
            })
        ));
    }

    #[test]
    fn replacing_a_slot_reports_what_it_displaced() {
        let mut config = config();
        assert_eq!(
            config.set_implementation(GENERAL_SLOT, ResourceImplementation::FakeB),
            Some(ResourceImplementation::FakeA)
        );
        assert_eq!(
            config.implementation(GENERAL_SLOT),
            Some(ResourceImplementation::FakeB)
        );
        // Setting the same implementation again displaces nothing.
        assert_eq!(
            config.set_implementation(GENERAL_SLOT, ResourceImplementation::FakeB),
            None
        );
    }

    #[test]
    fn the_registry_is_built_from_the_file() {
        let registry = config().build_registry().unwrap();
        let descriptor = registry
            .descriptor(&ResourceSlot::new(GENERAL_SLOT))
            .expect("the general slot is filled");
        assert_eq!(descriptor.name, "fake-a");
        assert_eq!(descriptor.adapter, "fake");
        assert!(descriptor.read_only);
    }

    #[test]
    fn a_networked_slot_without_a_provider_entry_is_refused() {
        let mut config = config();
        config.set_implementation(GENERAL_SLOT, ResourceImplementation::OpenaiCompatible);
        assert!(matches!(
            config.build_registry(),
            Err(RuntimeError::ProviderConfig { .. })
        ));
    }

    #[test]
    fn a_configured_provider_becomes_a_registered_resource() {
        let mut config = config();
        config.set_implementation(GENERAL_SLOT, ResourceImplementation::OpenaiCompatible);
        config.set_provider(GENERAL_SLOT, provider());
        let registry = config.build_registry().unwrap();
        let descriptor = registry
            .descriptor(&ResourceSlot::new(GENERAL_SLOT))
            .unwrap();
        assert_eq!(descriptor.adapter, "openai-compatible");
        assert_eq!(descriptor.resource_id, ResourceId::from_u128(0x0B01));
        assert!(descriptor.read_only);
    }

    #[test]
    fn implementation_vocabulary_round_trips() {
        for implementation in [
            ResourceImplementation::FakeA,
            ResourceImplementation::FakeB,
            ResourceImplementation::FakeUnavailable,
            ResourceImplementation::OpenaiCompatible,
        ] {
            assert_eq!(
                implementation
                    .as_str()
                    .parse::<ResourceImplementation>()
                    .unwrap(),
                implementation
            );
        }
        assert!("gpt-4".parse::<ResourceImplementation>().is_err());
        assert!(ResourceImplementation::OpenaiCompatible.is_networked());
        assert!(!ResourceImplementation::FakeA.is_networked());
    }

    #[test]
    fn persona_provider_reasoning_defaults_off_and_round_trips() {
        let provider: PersonaProviderConfig = serde_json::from_value(serde_json::json!({
            "backend_id": "7230930b8007a073bc04b25b8f2016d5",
            "base_url": "http://127.0.0.1:7860/v1", "model": "kamimusuhi", "timeout_ms": 1000
        }))
        .unwrap();
        assert_eq!(provider.reasoning, ReasoningSetting::Off);
        assert!(provider.extra_body.is_none());
        let serialized = serde_json::to_value(&provider).unwrap();
        assert_eq!(serialized["reasoning"], "off");
        assert!(serialized.get("extra_body").is_none());

        let provider: PersonaProviderConfig = serde_json::from_value(serde_json::json!({
            "backend_id": "7230930b8007a073bc04b25b8f2016d5",
            "base_url": "http://127.0.0.1:7860/v1", "model": "kamimusuhi", "timeout_ms": 1000,
            "reasoning": "auto", "extra_body": {"temperature": 0.2}
        }))
        .unwrap();
        assert_eq!(
            provider.reasoning.to_backend(),
            kamimusuhi_persona_http::ReasoningMode::Auto
        );
        assert_eq!(provider.extra_body.unwrap()["temperature"], 0.2);
    }

    #[test]
    fn tool_server_core_reaches_the_backend() {
        let setting: ToolServerSetting = serde_json::from_value(serde_json::json!({
            "base_url": "http://127.0.0.1:7860", "allowed": ["json_get", "mcp__context7__*"],
            "core": ["json_*"]
        }))
        .unwrap();
        let backend = setting.to_backend();
        assert_eq!(backend.core.as_deref(), Some(&["json_*".to_owned()][..]));
        assert!(backend.is_core("json_get"));
        assert!(!backend.is_core("mcp__context7__query"));
        let default: ToolServerSetting =
            serde_json::from_value(serde_json::json!({"base_url": "http://127.0.0.1:7860"}))
                .unwrap();
        assert!(default.core.is_none());
        assert!(default.to_backend().is_core("task_list"));
        assert!(!default.to_backend().is_core("mcp__nas__read_text_file"));
    }
}
