//! ETRIEL Figure 1 inspired verification contracts.
//!
//! Three pure, deterministic structures:
//!
//! - [`VerificationCascade`] is a fixed ordered, fail-closed sequence of
//!   verification stages. A higher stage cannot be recorded until every lower
//!   stage has passed, a cross-family check must not reuse the adversarial
//!   model family, and a failure blocks higher stages until a confirmation
//!   re-check and a successful retry.
//! - [`ClaimsLedger`] records claims with verbatim provenance. Fitness is
//!   earned only by promoted, non-self-reported claims that have passed a
//!   contiguous prefix of the cascade; unverified progress never scores.
//! - [`ClosedDoorsRegistry`] remembers dead ends (target + approach, cause of
//!   death and the condition that would justify retrying) so an agent checks
//!   the index before repeating a known-bad approach.
//!
//! Everything here is in-memory and synchronous. There is no clock, network,
//! filesystem or database access; callers supply timestamps and persist the
//! serialisable values themselves.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The fixed verification cascade, ordered from weakest to strongest.
///
/// The declaration order is the cascade order and is enforced by
/// [`VerificationCascade`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStage {
    /// An adversarial check performed by the same model family that produced
    /// the claim.
    AdversarialSameFamily,
    /// An adversarial check performed by a different model family.
    CrossFamily,
    /// A confirmation re-check after a fix, or the normal confirmation step.
    Confirmation,
    /// Verification by a verifier independent of the producing pipeline.
    IndependentVerifier,
    /// Deterministic, reproducible kernel verification.
    DeterministicKernel,
}

impl VerificationStage {
    /// Every stage in cascade order.
    pub const ALL: [Self; 5] = [
        Self::AdversarialSameFamily,
        Self::CrossFamily,
        Self::Confirmation,
        Self::IndependentVerifier,
        Self::DeterministicKernel,
    ];

    /// Zero-based position in the fixed cascade.
    #[must_use]
    pub const fn rank(self) -> usize {
        self as usize
    }

    /// Stable human-readable name used in notes and error messages.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::AdversarialSameFamily => "adversarial_same_family",
            Self::CrossFamily => "cross_family",
            Self::Confirmation => "confirmation",
            Self::IndependentVerifier => "independent_verifier",
            Self::DeterministicKernel => "deterministic_kernel",
        }
    }

    /// The next stronger stage, or `None` at the kernel.
    #[must_use]
    pub const fn next(self) -> Option<Self> {
        match self {
            Self::AdversarialSameFamily => Some(Self::CrossFamily),
            Self::CrossFamily => Some(Self::Confirmation),
            Self::Confirmation => Some(Self::IndependentVerifier),
            Self::IndependentVerifier => Some(Self::DeterministicKernel),
            Self::DeterministicKernel => None,
        }
    }

    /// Fitness weight earned once this stage is the highest contiguous pass.
    ///
    /// The weights are deliberately coarse and monotonic: a claim never earns
    /// partial credit for a stage it has not reached.
    #[must_use]
    pub fn weight(self) -> f64 {
        const WEIGHTS: [f64; 5] = [0.2, 0.4, 0.6, 0.8, 1.0];
        WEIGHTS[self.rank()]
    }
}

impl std::fmt::Display for VerificationStage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

/// One verification attempt at one stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageCheck {
    /// Stage being attempted.
    pub stage: VerificationStage,
    /// Identifier of the verifier or the verification run.
    pub verifier_id: String,
    /// Model family that performed the check. Case-insensitive for the
    /// cross-family comparison.
    pub model_family: String,
    /// Whether the check passed.
    pub passed: bool,
    /// Digest of the evidence the verifier inspected.
    pub evidence_digest: String,
    /// Optional short note. Notes never affect verification outcomes.
    pub note: String,
}

impl StageCheck {
    /// Build a check. [`VerificationCascade::record`] validates it before use.
    #[must_use]
    pub fn new(
        stage: VerificationStage,
        verifier_id: impl Into<String>,
        model_family: impl Into<String>,
        passed: bool,
        evidence_digest: impl Into<String>,
        note: impl Into<String>,
    ) -> Self {
        Self {
            stage,
            verifier_id: verifier_id.into(),
            model_family: model_family.into(),
            passed,
            evidence_digest: evidence_digest.into(),
            note: note.into(),
        }
    }

    fn validate(&self) -> Result<(), CascadeError> {
        if self.verifier_id.trim().is_empty() {
            return Err(CascadeError::EmptyVerifier { stage: self.stage });
        }
        if self.evidence_digest.trim().is_empty() {
            return Err(CascadeError::EmptyEvidenceDigest { stage: self.stage });
        }
        Ok(())
    }
}

/// Failure modes of the cascade and the claims ledger.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CascadeError {
    /// A check named no verifier.
    #[error("stage {stage} needs a non-empty verifier id")]
    EmptyVerifier {
        /// Stage whose check was malformed.
        stage: VerificationStage,
    },
    /// A check carried no evidence digest.
    #[error("stage {stage} needs a non-empty evidence digest")]
    EmptyEvidenceDigest {
        /// Stage whose check was malformed.
        stage: VerificationStage,
    },
    /// A cross-family check reused the adversarial family.
    #[error("cross-family check reuses adversarial family {family}")]
    CrossFamilySameFamily {
        /// The reused family.
        family: String,
    },
    /// A cross-family check was attempted without an adversarial baseline.
    #[error("cross-family check needs an adversarial same-family baseline")]
    CrossFamilyWithoutBaseline,
    /// A higher stage was attempted while a lower stage was failed.
    #[error("stage {stage} is blocked by failed stage {failed}")]
    BlockedByFailure {
        /// Stage that was attempted.
        stage: VerificationStage,
        /// Lower stage that failed and has not been repaired.
        failed: VerificationStage,
    },
    /// A stage was recorded below the highest stage already attempted.
    #[error("stage {stage} cannot move backwards from {highest}")]
    OutOfOrder {
        /// Stage that was attempted.
        stage: VerificationStage,
        /// Highest stage already recorded.
        highest: VerificationStage,
    },
    /// A stage was attempted before its lower stages were verified.
    #[error("stage {stage} cannot skip unverified lower stages (highest verified: {highest:?})")]
    NotContiguous {
        /// Stage that was attempted.
        stage: VerificationStage,
        /// Highest contiguous stage that had passed.
        highest: Option<VerificationStage>,
    },
    /// A claim ID was not found.
    #[error("unknown claim {claim_id}")]
    UnknownClaim {
        /// The missing claim.
        claim_id: String,
    },
    /// A claim ID was inserted twice.
    #[error("claim {claim_id} already exists")]
    DuplicateClaim {
        /// The duplicate claim.
        claim_id: String,
    },
    /// A claim had no identifier.
    #[error("claim id must not be empty")]
    EmptyClaimId,
    /// A claim had no verbatim sources.
    #[error("claim {claim_id} has no verbatim sources")]
    EmptySources {
        /// The claim being promoted.
        claim_id: String,
    },
    /// A claim still has a failed stage.
    #[error("claim {claim_id} still has failed stage {failed}")]
    UnresolvedFailure {
        /// The claim being promoted.
        claim_id: String,
        /// The failed stage.
        failed: VerificationStage,
    },
    /// A claim did not reach the required verification stage.
    #[error(
        "claim {claim_id} requires stage {required} but highest contiguous pass is {highest:?}"
    )]
    StageNotVerified {
        /// The claim being promoted.
        claim_id: String,
        /// Stage demanded by the caller.
        required: VerificationStage,
        /// Highest contiguous stage that had passed.
        highest: Option<VerificationStage>,
    },
    /// A claim's stored history is not a valid cascade.
    #[error("claim {claim_id} has an invalid verification history: {source}")]
    InvalidCheckHistory {
        /// The claim whose history was rejected.
        claim_id: String,
        /// The underlying cascade error.
        #[source]
        source: Box<CascadeError>,
    },
    /// A verbatim source had an empty required field.
    #[error("verbatim source {uri:?} has an empty {field}")]
    EmptySourceField {
        /// URI of the malformed source.
        uri: String,
        /// The empty field name.
        field: &'static str,
    },
}

/// A fixed, fail-closed, ordered verification cascade.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationCascade {
    checks: Vec<StageCheck>,
}

impl VerificationCascade {
    /// An empty cascade. Nothing is verified yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replay a history through the same rules used by [`Self::record`].
    pub fn from_checks(checks: Vec<StageCheck>) -> Result<Self, CascadeError> {
        let mut cascade = Self::new();
        for check in checks {
            cascade.record(check)?;
        }
        Ok(cascade)
    }

    /// The recorded check history, oldest first.
    #[must_use]
    pub fn checks(&self) -> &[StageCheck] {
        &self.checks
    }

    /// Consume the cascade and return its history.
    #[must_use]
    pub fn into_checks(self) -> Vec<StageCheck> {
        self.checks
    }

    /// Number of recorded checks (including failed attempts and retries).
    #[must_use]
    pub fn len(&self) -> usize {
        self.checks.len()
    }

    /// Whether no check has been recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.checks.is_empty()
    }

    /// Record one check, enforcing ordering and fail-closed progression.
    ///
    /// A `CrossFamily` check is rejected before any other state change if it
    /// reuses the family of any recorded `AdversarialSameFamily` check.
    pub fn record(&mut self, check: StageCheck) -> Result<(), CascadeError> {
        check.validate()?;

        let stage = check.stage;
        let failed_stage = self.failed_stage();
        let remediation = stage == VerificationStage::Confirmation && failed_stage.is_some();

        if stage == VerificationStage::CrossFamily {
            let mut baseline_seen = false;
            for prior in &self.checks {
                if prior.stage == VerificationStage::AdversarialSameFamily {
                    baseline_seen = true;
                    if families_match(&prior.model_family, &check.model_family) {
                        return Err(CascadeError::CrossFamilySameFamily {
                            family: check.model_family.clone(),
                        });
                    }
                }
            }
            if !baseline_seen {
                return Err(CascadeError::CrossFamilyWithoutBaseline);
            }
        }

        if let Some(highest) = self.highest_recorded() {
            let failed_retry = failed_stage == Some(stage) && self.failure_cleared(stage);
            if stage < highest && !remediation && !failed_retry {
                return Err(CascadeError::OutOfOrder { stage, highest });
            }
        }

        if let Some(failed) = failed_stage {
            if stage == failed {
                if stage != VerificationStage::Confirmation && !self.failure_cleared(failed) {
                    return Err(CascadeError::BlockedByFailure { stage, failed });
                }
            } else if stage > failed && !remediation && !self.failure_cleared(failed) {
                return Err(CascadeError::BlockedByFailure { stage, failed });
            }
        }

        if !remediation && !self.lower_stages_verified(stage) {
            return Err(CascadeError::NotContiguous {
                stage,
                highest: self.highest_verified_stage(),
            });
        }

        self.checks.push(check);
        Ok(())
    }

    /// The latest check recorded for a stage, if any.
    #[must_use]
    pub fn latest_check(&self, stage: VerificationStage) -> Option<&StageCheck> {
        self.checks.iter().rev().find(|check| check.stage == stage)
    }

    /// Whether the latest check for a stage passed.
    #[must_use]
    pub fn stage_passed(&self, stage: VerificationStage) -> Option<bool> {
        self.latest_check(stage).map(|check| check.passed)
    }

    /// The lowest stage whose latest check failed, if any.
    #[must_use]
    pub fn failed_stage(&self) -> Option<VerificationStage> {
        VerificationStage::ALL
            .into_iter()
            .find(|stage| self.stage_passed(*stage) == Some(false))
    }

    /// The highest contiguous stage whose latest check passed.
    ///
    /// A failure or missing check breaks the chain; higher passes beyond the
    /// break are deliberately not counted.
    #[must_use]
    pub fn highest_verified_stage(&self) -> Option<VerificationStage> {
        let mut highest = None;
        for stage in VerificationStage::ALL {
            if self.stage_passed(stage) == Some(true) {
                highest = Some(stage);
            } else {
                break;
            }
        }
        highest
    }

    /// Whether every stage up to and including `stage` has passed.
    #[must_use]
    pub fn is_stage_verified(&self, stage: VerificationStage) -> bool {
        self.highest_verified_stage()
            .is_some_and(|highest| highest >= stage)
    }

    /// Fitness weight of the highest contiguous passed stage, or `0.0`.
    #[must_use]
    pub fn verified_fitness(&self) -> f64 {
        self.highest_verified_stage()
            .map_or(0.0, VerificationStage::weight)
    }

    fn highest_recorded(&self) -> Option<VerificationStage> {
        self.checks.iter().map(|check| check.stage).max()
    }

    fn lower_stages_verified(&self, stage: VerificationStage) -> bool {
        VerificationStage::ALL
            .into_iter()
            .take_while(|candidate| *candidate < stage)
            .all(|candidate| self.stage_passed(candidate) == Some(true))
    }

    fn failure_cleared(&self, failed: VerificationStage) -> bool {
        let Some(last_failure) = self
            .checks
            .iter()
            .rposition(|check| check.stage == failed && !check.passed)
        else {
            return true;
        };
        self.checks
            .iter()
            .skip(last_failure + 1)
            .any(|check| check.stage == VerificationStage::Confirmation && check.passed)
    }
}

fn families_match(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}

/// A verbatim quotation backing a claim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerbatimSource {
    /// Where the quotation came from.
    pub uri: String,
    /// Locator inside the source (page, anchor, line range, ...).
    pub locator: String,
    /// SHA-256 of the verbatim excerpt. Never empty.
    pub quote_sha256: String,
    /// The verbatim excerpt itself.
    pub excerpt: String,
}

impl VerbatimSource {
    /// Build a source and compute its excerpt digest.
    pub fn new(
        uri: impl Into<String>,
        locator: impl Into<String>,
        excerpt: impl Into<String>,
    ) -> Result<Self, CascadeError> {
        let excerpt = excerpt.into();
        let quote_sha256 = quote_digest(&excerpt);
        Self::with_digest(uri, locator, quote_sha256, excerpt)
    }

    /// Build a source whose digest was computed elsewhere.
    ///
    /// The digest must be non-empty; matching it to the excerpt is the
    /// caller's responsibility when a digest is supplied directly.
    pub fn with_digest(
        uri: impl Into<String>,
        locator: impl Into<String>,
        quote_sha256: impl Into<String>,
        excerpt: impl Into<String>,
    ) -> Result<Self, CascadeError> {
        let source = Self {
            uri: uri.into(),
            locator: locator.into(),
            quote_sha256: quote_sha256.into(),
            excerpt: excerpt.into(),
        };
        source.validate()?;
        Ok(source)
    }

    /// Reject missing provenance fields, including an empty quote digest.
    pub fn validate(&self) -> Result<(), CascadeError> {
        for (field, value) in [
            ("uri", self.uri.as_str()),
            ("locator", self.locator.as_str()),
            ("quote_sha256", self.quote_sha256.as_str()),
            ("excerpt", self.excerpt.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(CascadeError::EmptySourceField {
                    uri: self.uri.clone(),
                    field,
                });
            }
        }
        Ok(())
    }

    /// Whether every provenance field is present.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.validate().is_ok()
    }
}

/// Lowercase hex SHA-256 of a verbatim quote.
#[must_use]
pub fn quote_digest(excerpt: &str) -> String {
    let digest = Sha256::digest(excerpt.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Provenance tier of a claim author.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorTier {
    /// The author reports its own result. Never earns fitness.
    SelfReported,
    /// A peer-reviewed or otherwise externally checked author.
    PeerReviewed,
    /// An author from a different model family.
    CrossFamily,
    /// An independent verifier.
    Independent,
    /// A deterministic source.
    Deterministic,
}

impl AuthorTier {
    /// Self-reported claims never earn verified fitness.
    #[must_use]
    pub const fn is_self_reported(self) -> bool {
        matches!(self, Self::SelfReported)
    }
}

/// Novelty judgement attached to a claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoveltyStatus {
    /// Not assessed yet.
    #[default]
    Unassessed,
    /// A new result.
    Novel,
    /// An incremental extension of known work.
    Incremental,
    /// Already known or reproduced.
    Known,
}

impl NoveltyStatus {
    /// Whether the claim is marked novel.
    #[must_use]
    pub const fn is_novel(self) -> bool {
        matches!(self, Self::Novel)
    }
}

/// A claim with provenance, verification history and promotion state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimEntry {
    /// Stable claim identifier.
    pub id: String,
    /// Short human-readable title.
    pub title: String,
    /// Trust tier of the author.
    pub author_tier: AuthorTier,
    /// Model or system that authored the claim.
    pub author_model: String,
    /// Verbatim sources backing the claim.
    pub sources: Vec<VerbatimSource>,
    /// Verification attempts in cascade order.
    pub checks: Vec<StageCheck>,
    /// Parts of the claim explicitly left unverified.
    pub unverified_scope: Vec<String>,
    /// Novelty judgement.
    pub novelty: NoveltyStatus,
    /// Whether the claim has been promoted into the verified set.
    pub promoted: bool,
}

impl ClaimEntry {
    /// Build an unpromoted claim with no sources, checks or unverified scope.
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        author_tier: AuthorTier,
        author_model: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            author_tier,
            author_model: author_model.into(),
            sources: Vec::new(),
            checks: Vec::new(),
            unverified_scope: Vec::new(),
            novelty: NoveltyStatus::default(),
            promoted: false,
        }
    }

    /// Attach verbatim sources.
    #[must_use]
    pub fn with_sources(mut self, sources: Vec<VerbatimSource>) -> Self {
        self.sources = sources;
        self
    }

    /// Attach a verification history.
    #[must_use]
    pub fn with_checks(mut self, checks: Vec<StageCheck>) -> Self {
        self.checks = checks;
        self
    }

    /// Attach a novelty judgement.
    #[must_use]
    pub fn with_novelty(mut self, novelty: NoveltyStatus) -> Self {
        self.novelty = novelty;
        self
    }

    /// Replay the stored checks through the cascade rules.
    pub fn validated_cascade(&self) -> Result<VerificationCascade, CascadeError> {
        VerificationCascade::from_checks(self.checks.clone())
    }

    /// Highest contiguous verified stage in this claim's history.
    #[must_use]
    pub fn highest_verified_stage(&self) -> Option<VerificationStage> {
        self.validated_cascade()
            .ok()
            .and_then(|cascade| cascade.highest_verified_stage())
    }

    /// Fitness earned by this claim, in `[0.0, 1.0]`.
    ///
    /// Unpromoted, self-reported, source-less, invalid or partly unverified
    /// claims always score `0.0`. A promoted claim with a valid contiguous
    /// cascade earns the weight of its highest contiguous pass.
    #[must_use]
    pub fn verified_fitness(&self) -> f64 {
        if !self.promoted
            || self.author_tier.is_self_reported()
            || self.sources.is_empty()
            || !self.unverified_scope.is_empty()
        {
            return 0.0;
        }
        if self.sources.iter().any(|source| !source.is_valid()) {
            return 0.0;
        }
        let Ok(cascade) = self.validated_cascade() else {
            return 0.0;
        };
        let fitness = cascade.verified_fitness();
        if fitness.is_finite() {
            fitness.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

/// Compact summary of verified versus unverified claims.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LedgerSummary {
    /// Total claims in the ledger.
    pub total: usize,
    /// Claims with non-zero verified fitness.
    pub verified: usize,
    /// Claims with zero verified fitness.
    pub unverified: usize,
    /// Claims explicitly promoted.
    pub promoted: usize,
    /// Self-reported claims, which can never be verified.
    pub self_reported: usize,
    /// Claims whose fitness reached `1.0`.
    pub fully_verified: usize,
    /// Mean fitness across all claims, rounded to three decimals.
    pub mean_fitness: f64,
    /// Maximum fitness across all claims, rounded to three decimals.
    pub max_fitness: f64,
}

impl LedgerSummary {
    /// Serialise the compact summary as JSON.
    #[must_use]
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_owned())
    }
}

/// Claims ledger with verbatim provenance and verified-only fitness.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimsLedger {
    claims: BTreeMap<String, ClaimEntry>,
}

impl ClaimsLedger {
    /// An empty ledger.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a claim.
    ///
    /// The claim ID must be non-empty and unique, and every attached source
    /// must have complete provenance. A malformed check history is retained
    /// (it is evidence of an invalid claim) but can never earn fitness or be
    /// promoted.
    pub fn insert(&mut self, claim: ClaimEntry) -> Result<(), CascadeError> {
        if claim.id.trim().is_empty() {
            return Err(CascadeError::EmptyClaimId);
        }
        if self.claims.contains_key(&claim.id) {
            return Err(CascadeError::DuplicateClaim { claim_id: claim.id });
        }
        for source in &claim.sources {
            source.validate()?;
        }
        self.claims.insert(claim.id.clone(), claim);
        Ok(())
    }

    /// Alias for [`Self::insert`].
    pub fn add_claim(&mut self, claim: ClaimEntry) -> Result<(), CascadeError> {
        self.insert(claim)
    }

    /// Look up a claim.
    #[must_use]
    pub fn claim(&self, claim_id: &str) -> Option<&ClaimEntry> {
        self.claims.get(claim_id)
    }

    /// Mutably look up a claim.
    #[must_use]
    pub fn claim_mut(&mut self, claim_id: &str) -> Option<&mut ClaimEntry> {
        self.claims.get_mut(claim_id)
    }

    /// All claims in deterministic ID order.
    pub fn claims(&self) -> impl Iterator<Item = &ClaimEntry> {
        self.claims.values()
    }

    /// All claim IDs in deterministic order.
    pub fn claim_ids(&self) -> impl Iterator<Item = &str> {
        self.claims.keys().map(String::as_str)
    }

    /// Number of claims.
    #[must_use]
    pub fn len(&self) -> usize {
        self.claims.len()
    }

    /// Whether the ledger is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.claims.is_empty()
    }

    /// Append and validate one verification check for a claim.
    ///
    /// The update is atomic: an invalid check leaves the stored history
    /// untouched.
    pub fn record_check(&mut self, claim_id: &str, check: StageCheck) -> Result<(), CascadeError> {
        let Some(claim) = self.claims.get_mut(claim_id) else {
            return Err(CascadeError::UnknownClaim {
                claim_id: claim_id.to_owned(),
            });
        };
        let mut checks = claim.checks.clone();
        checks.push(check);
        let cascade = VerificationCascade::from_checks(checks)?;
        claim.checks = cascade.into_checks();
        Ok(())
    }

    /// Promote a claim only when the required stage is verified and verbatim
    /// sources exist.
    ///
    /// Any unresolved failed stage also blocks promotion, even when the
    /// requested stage sits below the failure.
    pub fn promote(
        &mut self,
        claim_id: &str,
        required_stage: VerificationStage,
    ) -> Result<(), CascadeError> {
        let Some(claim) = self.claims.get_mut(claim_id) else {
            return Err(CascadeError::UnknownClaim {
                claim_id: claim_id.to_owned(),
            });
        };
        if claim.sources.is_empty() {
            return Err(CascadeError::EmptySources {
                claim_id: claim_id.to_owned(),
            });
        }
        for source in &claim.sources {
            source.validate()?;
        }

        let cascade =
            claim
                .validated_cascade()
                .map_err(|source| CascadeError::InvalidCheckHistory {
                    claim_id: claim_id.to_owned(),
                    source: Box::new(source),
                })?;

        if let Some(failed) = cascade.failed_stage() {
            return Err(CascadeError::UnresolvedFailure {
                claim_id: claim_id.to_owned(),
                failed,
            });
        }
        if !cascade.is_stage_verified(required_stage) {
            return Err(CascadeError::StageNotVerified {
                claim_id: claim_id.to_owned(),
                required: required_stage,
                highest: cascade.highest_verified_stage(),
            });
        }

        claim.promoted = true;
        Ok(())
    }

    /// Verified-only fitness for a claim; unknown claims score `0.0`.
    #[must_use]
    pub fn verified_fitness(&self, claim_id: &str) -> f64 {
        self.claims
            .get(claim_id)
            .map_or(0.0, ClaimEntry::verified_fitness)
    }

    /// Compact verified/unverified summary.
    #[must_use]
    pub fn summary(&self) -> LedgerSummary {
        let mut summary = LedgerSummary {
            total: 0,
            verified: 0,
            unverified: 0,
            promoted: 0,
            self_reported: 0,
            fully_verified: 0,
            mean_fitness: 0.0,
            max_fitness: 0.0,
        };
        let mut sum: f64 = 0.0;
        let mut max: f64 = 0.0;
        for claim in self.claims.values() {
            let fitness = claim.verified_fitness();
            summary.total += 1;
            if claim.promoted {
                summary.promoted += 1;
            }
            if claim.author_tier.is_self_reported() {
                summary.self_reported += 1;
            }
            if fitness > 0.0 {
                summary.verified += 1;
            } else {
                summary.unverified += 1;
            }
            if fitness >= 1.0 {
                summary.fully_verified += 1;
            }
            sum += fitness;
            max = max.max(fitness);
        }
        summary.mean_fitness = round_three(if summary.total == 0 {
            0.0
        } else {
            sum / summary.total as f64
        });
        summary.max_fitness = round_three(max);
        summary
    }

    /// Compact summary serialised as JSON.
    #[must_use]
    pub fn summary_json(&self) -> String {
        self.summary().to_json()
    }
}

fn round_three(value: f64) -> f64 {
    if value.is_finite() {
        (value * 1000.0).round() / 1000.0
    } else {
        0.0
    }
}

/// A dead end remembered by the closed-doors index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosedDoorEntry {
    /// Target that was attempted.
    pub target: String,
    /// Approach that was attempted against the target.
    pub approach: String,
    /// Why the approach failed.
    pub cause_of_death: String,
    /// Condition that would justify trying again.
    pub retry_condition: String,
    /// When the dead end was recorded, supplied by the caller.
    pub recorded_at_epoch: u64,
}

/// Failure modes of the closed-doors registry.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClosedDoorError {
    /// A target was empty.
    #[error("closed door target must not be empty")]
    EmptyTarget,
    /// An approach was empty.
    #[error("closed door approach must not be empty")]
    EmptyApproach,
    /// A cause of death was empty.
    #[error("closed door cause of death must not be empty")]
    EmptyCause,
    /// A retry condition was empty.
    #[error("closed door retry condition must not be empty")]
    EmptyRetryCondition,
    /// A reopen reason was empty.
    #[error("closed door retry reason must not be empty")]
    EmptyRetryReason,
}

/// Deduplicated, searchable index of known dead ends.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosedDoorsRegistry {
    entries: BTreeMap<String, ClosedDoorEntry>,
}

impl ClosedDoorsRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a closed door.
    ///
    /// Target and approach are matched case-insensitively and with surrounding
    /// whitespace ignored, so recording the same door again replaces the
    /// previous entry instead of duplicating it.
    pub fn record(&mut self, entry: ClosedDoorEntry) -> Result<(), ClosedDoorError> {
        if entry.target.trim().is_empty() {
            return Err(ClosedDoorError::EmptyTarget);
        }
        if entry.approach.trim().is_empty() {
            return Err(ClosedDoorError::EmptyApproach);
        }
        if entry.cause_of_death.trim().is_empty() {
            return Err(ClosedDoorError::EmptyCause);
        }
        if entry.retry_condition.trim().is_empty() {
            return Err(ClosedDoorError::EmptyRetryCondition);
        }
        self.entries
            .insert(door_key(&entry.target, &entry.approach), entry);
        Ok(())
    }

    /// Convenience wrapper around [`Self::record`].
    pub fn close(
        &mut self,
        target: impl Into<String>,
        approach: impl Into<String>,
        cause_of_death: impl Into<String>,
        retry_condition: impl Into<String>,
        recorded_at_epoch: u64,
    ) -> Result<(), ClosedDoorError> {
        self.record(ClosedDoorEntry {
            target: target.into(),
            approach: approach.into(),
            cause_of_death: cause_of_death.into(),
            retry_condition: retry_condition.into(),
            recorded_at_epoch,
        })
    }

    /// Whether this exact target + approach is already closed.
    #[must_use]
    pub fn should_skip(&self, target: &str, approach: &str) -> Option<&ClosedDoorEntry> {
        if target.trim().is_empty() || approach.trim().is_empty() {
            return None;
        }
        self.entries.get(&door_key(target, approach))
    }

    /// Case-insensitive substring and token search across every field.
    ///
    /// A query matches when it is a substring of a field, or when every token
    /// in the query appears as a token in the entry. Results follow the
    /// deterministic target/approach key order.
    #[must_use]
    pub fn search(&self, query: &str) -> Vec<&ClosedDoorEntry> {
        let query = normalize(query);
        if query.is_empty() {
            return Vec::new();
        }
        let query_tokens = token_set(&query);
        self.entries
            .values()
            .filter(|entry| door_matches(entry, &query, &query_tokens))
            .collect()
    }

    /// All entries in deterministic key order.
    pub fn entries(&self) -> impl Iterator<Item = &ClosedDoorEntry> {
        self.entries.values()
    }

    /// Number of distinct closed doors.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the registry is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Remove a closed door once its retry condition is met.
    ///
    /// A non-empty reason is required so reopening is always explained. The
    /// removed entry is returned, and an unknown door yields `Ok(None)`.
    pub fn reopen(
        &mut self,
        target: &str,
        approach: &str,
        reason: &str,
    ) -> Result<Option<ClosedDoorEntry>, ClosedDoorError> {
        if reason.trim().is_empty() {
            return Err(ClosedDoorError::EmptyRetryReason);
        }
        if target.trim().is_empty() {
            return Err(ClosedDoorError::EmptyTarget);
        }
        if approach.trim().is_empty() {
            return Err(ClosedDoorError::EmptyApproach);
        }
        Ok(self.entries.remove(&door_key(target, approach)))
    }
}

fn normalize(text: &str) -> String {
    text.trim().to_lowercase()
}

fn token_set(text: &str) -> BTreeSet<String> {
    text.split(|character: char| !(character.is_alphanumeric() || character == '_'))
        .filter(|token| !token.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn door_key(target: &str, approach: &str) -> String {
    format!("{}\u{1f}{}", normalize(target), normalize(approach))
}

fn door_matches(entry: &ClosedDoorEntry, query: &str, query_tokens: &BTreeSet<String>) -> bool {
    let fields = [
        entry.target.as_str(),
        entry.approach.as_str(),
        entry.cause_of_death.as_str(),
        entry.retry_condition.as_str(),
    ];
    let normalized: Vec<String> = fields.into_iter().map(normalize).collect();
    if normalized.iter().any(|field| field.contains(query)) {
        return true;
    }
    if query_tokens.is_empty() {
        return false;
    }
    let mut candidates = BTreeSet::new();
    for field in &normalized {
        candidates.extend(token_set(field));
    }
    query_tokens.iter().all(|token| candidates.contains(token))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(stage: VerificationStage, family: &str, passed: bool) -> StageCheck {
        StageCheck::new(
            stage,
            format!("verifier-{stage}"),
            family,
            passed,
            "sha256:evidence",
            "note",
        )
    }

    fn source() -> VerbatimSource {
        VerbatimSource::new("https://example.test/paper", "p. 1", "verbatim quote")
            .expect("valid source")
    }

    fn passing_checks(count: usize) -> Vec<StageCheck> {
        VerificationStage::ALL
            .into_iter()
            .take(count)
            .map(|stage| {
                let family = if stage == VerificationStage::CrossFamily {
                    "family-b"
                } else {
                    "family-a"
                };
                check(stage, family, true)
            })
            .collect()
    }

    fn claim(id: &str, tier: AuthorTier, checks: Vec<StageCheck>) -> ClaimEntry {
        ClaimEntry::new(id, "A claim", tier, "model-a")
            .with_sources(vec![source()])
            .with_checks(checks)
    }

    #[test]
    fn stage_order_is_fixed_and_weights_are_monotonic() {
        let stages = VerificationStage::ALL;
        for (index, stage) in stages.iter().enumerate() {
            assert_eq!(stage.rank(), index);
            assert_eq!(stage.next(), stages.get(index + 1).copied());
        }
        assert_eq!(
            stages.last().copied().and_then(VerificationStage::next),
            None
        );
        assert_eq!(VerificationStage::AdversarialSameFamily.weight(), 0.2);
        assert_eq!(VerificationStage::DeterministicKernel.weight(), 1.0);
        for pair in stages.windows(2) {
            assert!(pair[0].weight() < pair[1].weight());
        }
    }

    #[test]
    fn cross_family_requires_a_different_family_case_insensitively() {
        let mut cascade = VerificationCascade::new();
        cascade
            .record(check(
                VerificationStage::AdversarialSameFamily,
                "OpenAI",
                true,
            ))
            .expect("baseline");
        let error = cascade
            .record(check(VerificationStage::CrossFamily, " openai ", true))
            .expect_err("same family must fail closed");
        assert!(matches!(error, CascadeError::CrossFamilySameFamily { .. }));
        assert_eq!(cascade.len(), 1);
        cascade
            .record(check(VerificationStage::CrossFamily, "Anthropic", true))
            .expect("different family");
        assert_eq!(
            cascade.highest_verified_stage(),
            Some(VerificationStage::CrossFamily)
        );
    }

    #[test]
    fn cross_family_requires_a_baseline() {
        let mut cascade = VerificationCascade::new();
        let error = cascade
            .record(check(VerificationStage::CrossFamily, "family-b", true))
            .expect_err("no baseline");
        assert_eq!(error, CascadeError::CrossFamilyWithoutBaseline);
        assert!(cascade.is_empty());
    }

    #[test]
    fn failure_requires_confirmation_before_retry() {
        let mut cascade = VerificationCascade::new();
        cascade
            .record(check(
                VerificationStage::AdversarialSameFamily,
                "family-a",
                true,
            ))
            .expect("baseline");
        cascade
            .record(check(VerificationStage::CrossFamily, "family-b", false))
            .expect("record failure");
        let error = cascade
            .record(check(VerificationStage::CrossFamily, "family-b", true))
            .expect_err("retry before confirmation must fail");
        assert_eq!(
            error,
            CascadeError::BlockedByFailure {
                stage: VerificationStage::CrossFamily,
                failed: VerificationStage::CrossFamily,
            }
        );
        cascade
            .record(check(VerificationStage::Confirmation, "family-c", true))
            .expect("confirmation re-check");
        cascade
            .record(check(VerificationStage::CrossFamily, "family-b", true))
            .expect("retry after confirmation");
        assert_eq!(
            cascade.highest_verified_stage(),
            Some(VerificationStage::Confirmation)
        );
    }

    #[test]
    fn higher_stages_are_blocked_until_the_failed_stage_is_repaired() {
        let mut cascade = VerificationCascade::new();
        cascade
            .record(check(
                VerificationStage::AdversarialSameFamily,
                "family-a",
                true,
            ))
            .expect("baseline");
        cascade
            .record(check(VerificationStage::CrossFamily, "family-b", true))
            .expect("cross family");
        cascade
            .record(check(VerificationStage::CrossFamily, "family-b", false))
            .expect("failure");
        cascade
            .record(check(VerificationStage::Confirmation, "family-c", true))
            .expect("remediation");
        let error = cascade
            .record(check(
                VerificationStage::IndependentVerifier,
                "family-c",
                true,
            ))
            .expect_err("gap must remain");
        assert!(matches!(error, CascadeError::NotContiguous { .. }));
        cascade
            .record(check(VerificationStage::CrossFamily, "family-b", true))
            .expect("repair");
        cascade
            .record(check(
                VerificationStage::IndependentVerifier,
                "family-c",
                true,
            ))
            .expect("higher stage");
        assert_eq!(
            cascade.highest_verified_stage(),
            Some(VerificationStage::IndependentVerifier)
        );
    }

    #[test]
    fn highest_verified_stage_is_contiguous() {
        let mut cascade = VerificationCascade::new();
        cascade
            .record(check(
                VerificationStage::AdversarialSameFamily,
                "family-a",
                true,
            ))
            .expect("baseline");
        cascade
            .record(check(VerificationStage::CrossFamily, "family-b", false))
            .expect("failure");
        cascade
            .record(check(VerificationStage::Confirmation, "family-c", true))
            .expect("remediation");
        assert_eq!(
            cascade.highest_verified_stage(),
            Some(VerificationStage::AdversarialSameFamily)
        );
        assert!(!cascade.is_stage_verified(VerificationStage::CrossFamily));
        assert_eq!(cascade.verified_fitness(), 0.2);
    }

    #[test]
    fn promotion_requires_sources_and_a_verified_stage() {
        let mut ledger = ClaimsLedger::new();
        ledger
            .insert(ClaimEntry::new(
                "no-sources",
                "No sources",
                AuthorTier::PeerReviewed,
                "model-a",
            ))
            .expect("insert");
        let error = ledger
            .promote("no-sources", VerificationStage::AdversarialSameFamily)
            .expect_err("sources are mandatory");
        assert!(matches!(error, CascadeError::EmptySources { .. }));

        ledger
            .insert(claim(
                "partial",
                AuthorTier::PeerReviewed,
                passing_checks(2),
            ))
            .expect("insert");
        let error = ledger
            .promote("partial", VerificationStage::Confirmation)
            .expect_err("confirmation not reached");
        assert_eq!(
            error,
            CascadeError::StageNotVerified {
                claim_id: "partial".to_owned(),
                required: VerificationStage::Confirmation,
                highest: Some(VerificationStage::CrossFamily),
            }
        );
        ledger
            .promote("partial", VerificationStage::CrossFamily)
            .expect("cross family is verified");
        assert_eq!(ledger.verified_fitness("partial"), 0.4);
    }

    #[test]
    fn self_reported_and_unpromoted_claims_never_earn_fitness() {
        let mut ledger = ClaimsLedger::new();
        ledger
            .insert(claim("self", AuthorTier::SelfReported, passing_checks(5)))
            .expect("insert");
        ledger
            .promote("self", VerificationStage::DeterministicKernel)
            .expect("promotion is allowed; fitness is not");
        assert_eq!(ledger.verified_fitness("self"), 0.0);

        ledger
            .insert(claim(
                "unpromoted",
                AuthorTier::PeerReviewed,
                passing_checks(5),
            ))
            .expect("insert");
        assert_eq!(ledger.verified_fitness("unpromoted"), 0.0);

        ledger
            .insert(claim(
                "verified",
                AuthorTier::PeerReviewed,
                passing_checks(5),
            ))
            .expect("insert");
        ledger
            .promote("verified", VerificationStage::DeterministicKernel)
            .expect("verified claim");
        assert_eq!(ledger.verified_fitness("verified"), 1.0);
    }

    #[test]
    fn unverified_scope_zeroes_fitness() {
        let mut ledger = ClaimsLedger::new();
        let mut entry = claim("scoped", AuthorTier::PeerReviewed, passing_checks(5));
        entry.unverified_scope.push("held-out set".to_owned());
        entry.promoted = true;
        ledger.insert(entry).expect("insert");
        assert_eq!(ledger.verified_fitness("scoped"), 0.0);
    }

    #[test]
    fn failed_stage_blocks_promotion_even_below_the_failure() {
        let mut checks = passing_checks(2);
        checks.push(check(VerificationStage::Confirmation, "family-c", false));
        let mut ledger = ClaimsLedger::new();
        ledger
            .insert(claim("failed", AuthorTier::PeerReviewed, checks))
            .expect("insert");
        let error = ledger
            .promote("failed", VerificationStage::AdversarialSameFamily)
            .expect_err("any unresolved failure blocks promotion");
        assert_eq!(
            error,
            CascadeError::UnresolvedFailure {
                claim_id: "failed".to_owned(),
                failed: VerificationStage::Confirmation,
            }
        );
        assert!(!ledger.claim("failed").expect("claim").promoted);
    }

    #[test]
    fn summary_counts_verified_and_unverified_claims() {
        let mut ledger = ClaimsLedger::new();
        ledger
            .insert(claim(
                "verified",
                AuthorTier::PeerReviewed,
                passing_checks(5),
            ))
            .expect("insert");
        ledger
            .promote("verified", VerificationStage::DeterministicKernel)
            .expect("promote");
        ledger
            .insert(claim(
                "pending",
                AuthorTier::PeerReviewed,
                passing_checks(1),
            ))
            .expect("insert");
        ledger
            .insert(claim("self", AuthorTier::SelfReported, passing_checks(5)))
            .expect("insert");
        ledger
            .promote("self", VerificationStage::DeterministicKernel)
            .expect("promote");
        let summary = ledger.summary();
        assert_eq!(summary.total, 3);
        assert_eq!(summary.verified, 1);
        assert_eq!(summary.unverified, 2);
        assert_eq!(summary.promoted, 2);
        assert_eq!(summary.self_reported, 1);
        assert_eq!(summary.fully_verified, 1);
        assert!((summary.mean_fitness - 0.333).abs() < 1e-12);
        assert_eq!(summary.max_fitness, 1.0);
        assert!(summary.to_json().starts_with('{'));
    }

    #[test]
    fn verbatim_sources_require_a_digest_and_provenance() {
        assert_eq!(quote_digest("x").len(), 64);
        assert_eq!(quote_digest("x"), quote_digest("x"));
        let error = VerbatimSource::with_digest("uri", "locator", "   ", "quote")
            .expect_err("empty digest");
        assert_eq!(
            error,
            CascadeError::EmptySourceField {
                uri: "uri".to_owned(),
                field: "quote_sha256",
            }
        );
        assert!(source().is_valid());
    }

    #[test]
    fn closed_doors_are_deduplicated_searchable_and_reopenable() {
        let mut registry = ClosedDoorsRegistry::new();
        registry
            .close("SQLite", "WAL mode", "deadlock", "upgrade sqlite", 10)
            .expect("record");
        registry
            .close(
                " sqlite ",
                "wal MODE",
                "deadlock again",
                "upgrade sqlite",
                11,
            )
            .expect("record duplicate");
        assert_eq!(registry.len(), 1);
        let found = registry.should_skip("SQLITE", "WAL mode").expect("closed");
        assert_eq!(found.cause_of_death, "deadlock again");
        assert_eq!(registry.search("deadlock").len(), 1);
        assert_eq!(registry.search("upgrade").len(), 1);
        assert_eq!(registry.search("sqlite").len(), 1);
        assert_eq!(registry.search("missing").len(), 0);

        let removed = registry
            .reopen("sqlite", "wal mode", "sqlite upgraded")
            .expect("valid reopen")
            .expect("entry exists");
        assert_eq!(removed.recorded_at_epoch, 11);
        assert!(registry.should_skip("sqlite", "wal mode").is_none());
        assert!(
            registry
                .reopen("sqlite", "wal mode", "again")
                .expect("valid reopen")
                .is_none()
        );
    }

    #[test]
    fn closed_doors_reject_empty_fields() {
        let mut registry = ClosedDoorsRegistry::new();
        assert_eq!(
            registry
                .close("", "approach", "cause", "condition", 0)
                .expect_err("empty target"),
            ClosedDoorError::EmptyTarget
        );
        assert_eq!(
            registry
                .reopen("target", "approach", "  ")
                .expect_err("empty reason"),
            ClosedDoorError::EmptyRetryReason
        );
    }

    #[test]
    fn serialisable_values_round_trip() {
        let mut ledger = ClaimsLedger::new();
        ledger
            .insert(claim(
                "round-trip",
                AuthorTier::PeerReviewed,
                passing_checks(5),
            ))
            .expect("insert");
        ledger
            .promote("round-trip", VerificationStage::DeterministicKernel)
            .expect("promote");
        let json = serde_json::to_string(&ledger).expect("ledger serialises");
        let restored: ClaimsLedger = serde_json::from_str(&json).expect("ledger deserialises");
        assert_eq!(restored, ledger);
        assert_eq!(restored.verified_fitness("round-trip"), 1.0);

        let mut registry = ClosedDoorsRegistry::new();
        registry
            .close("target", "approach", "cause", "condition", 7)
            .expect("record");
        let json = serde_json::to_string(&registry).expect("registry serialises");
        let restored: ClosedDoorsRegistry =
            serde_json::from_str(&json).expect("registry deserialises");
        assert_eq!(restored, registry);
    }
}
