//! Deterministic fakes and fixtures for Kamimusuhi tests.
//!
//! Nothing here is a stand-in for model quality. The fakes reproduce runtime
//! contracts deterministically so continuity bugs can be separated from model
//! behaviour. Fixture strings are test data, not Kamimusuhi's persona.

pub mod fake_persona;
pub mod fake_reflector;
pub mod fake_resource;
pub mod fixed_clock;
pub mod fixed_ids;
pub mod http_fixture;

pub use fake_persona::FakePersonaCore;
pub use fake_reflector::FakeReflector;
pub use fake_resource::{FakeResource, UnavailableResource};
pub use fixed_clock::FixedClock;
pub use fixed_ids::FixedIdGenerator;
pub use http_fixture::{FixtureResponse, FixtureServer};

/// Build one standalone peer for tests that exercise real process boundaries.
/// A Cargo example keeps the fixture out of the installed commands. Ask Cargo
/// for its absolute location so an old binary or a custom target dir is safe.
/// Resolve it before starting any measured section or imposing worker limits.
pub fn native_peer() -> &'static str {
    static EXE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    EXE.get_or_init(||{
        let output=std::process::Command::new(env!("CARGO"))
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args(["build","--quiet","--offline","--locked","--example","native-peer","--message-format=json"])
            .output().expect("build isolated native test peer");
        assert!(output.status.success(),"build the native test peer with cargo build --example native-peer -p kamimusuhi-testkit ({})",output.status);
        output.stdout.split(|b|*b==b'\n')
            .filter_map(|line|serde_json::from_slice::<serde_json::Value>(line).ok())
            .find_map(|v|(v["reason"]=="compiler-artifact"&&v["target"]["name"]=="native-peer")
                .then(||v["executable"].as_str().map(str::to_owned)).flatten())
            .expect("native test peer executable")
    })
}
