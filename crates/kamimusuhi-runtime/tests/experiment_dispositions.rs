//! Core organ admission invariants.
//!
//! Full experiment directories, reports, and pinned SHA-256 dispositions live
//! in the standalone experiment repository (`Takamimusuhi`). The core runtime
//! enforces that every known organ descriptor stays in `Shadow` mode and cannot
//! influence live cognition until explicitly audited and promoted.
use std::collections::BTreeSet;

use kamimusuhi_core::organs::PromotionMode;
use kamimusuhi_runtime::organs::validated_experiment_manifest;

#[test]
fn validated_experiment_manifest_entries_are_unique_and_shadow_only() {
    let manifest = validated_experiment_manifest();
    assert!(!manifest.is_empty());
    let mut keys = BTreeSet::new();
    for descriptor in &manifest {
        descriptor
            .validate()
            .expect("every manifest descriptor must satisfy core organ invariants");
        assert!(
            keys.insert(descriptor.key.as_str().to_owned()),
            "duplicate organ key: {}",
            descriptor.key
        );
        assert_eq!(
            descriptor.promotion,
            PromotionMode::Shadow,
            "unapproved organ must remain shadow: {}",
            descriptor.key
        );
        assert!(!descriptor.influences_cognition());
    }
}
