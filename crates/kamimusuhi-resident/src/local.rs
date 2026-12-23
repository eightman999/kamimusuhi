//! Local onboarding and offline diagnosis. No provider requests, remote
//! discovery, service changes, or automatic acceptance of a changed identity.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use kamimusuhi_core::routing::LocalityClass;
use kamimusuhi_resident::{config::Config, identity, util::atomic_write};
use kamimusuhi_runtime::dialogue_setup::persona_backend_id_for;
use kamimusuhi_runtime::identity_gate::{Binding, Gate, GateState, Manifest};
use kamimusuhi_runtime::{
    PersonaBackendKind, PersonaProviderConfig, PersonaSetting, Runtime, RuntimeConfig, RuntimePaths,
};
use serde::Serialize;
use serde_json::json;

pub const SETUP_USAGE: &str = "\
kamimusuhi setup --root <new-directory> --model <local-model-id>
                 [--port 7860] [--provider-port 11434] [--json]
Create a new individual and loopback-only resident. Existing paths are refused.
The provider must serve OpenAI-compatible HTTP on 127.0.0.1:<provider-port>/v1.
No model is downloaded, started or contacted. Build kamimusuhi-runtime alongside
kamimusuhi first. Use doctor, serve, then talk with the generated --config.";

fn valid_binary(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    meta.is_file()
}

fn provider_override() -> bool {
    std::env::var(kamimusuhi_runtime::llm_jev::LLM_PROVIDER_ENV)
        .is_ok_and(|s| !s.trim().is_empty() && !s.eq_ignore_ascii_case("mock"))
}

fn port(raw: &str) -> Result<u16, String> {
    raw.parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
        .ok_or_else(|| "port must be an integer in 1..=65535".to_owned())
}

pub fn setup(mut args: impl Iterator<Item = String>) -> Result<ExitCode, String> {
    let mut root = None;
    let mut model = None;
    let mut listen = 7860;
    let mut upstream = 11434;
    let mut json = false;
    let mut seen = std::collections::HashSet::new();
    while let Some(arg) = args.next() {
        if !seen.insert(arg.clone()) {
            return Err("duplicate setup option".to_owned());
        }
        let mut value = || {
            args.next()
                .filter(|s| !s.trim().is_empty() && !s.starts_with("--"))
                .ok_or_else(|| format!("{arg} needs a value"))
        };
        match arg.as_str() {
            "--root" => root = Some(PathBuf::from(value()?)),
            "--model" => model = Some(value()?),
            "--port" => listen = port(&value()?)?,
            "--provider-port" => upstream = port(&value()?)?,
            "--json" => json = true,
            "--help" | "-h" => {
                println!("{SETUP_USAGE}");
                return Ok(ExitCode::SUCCESS);
            }
            _ => return Err(SETUP_USAGE.to_owned()),
        }
    }
    let root = root.ok_or(SETUP_USAGE)?;
    let model = model.ok_or(SETUP_USAGE)?;
    if model.len() > 256 || model.chars().any(char::is_control) || model.trim() != model {
        return Err("invalid --model (use the local provider's model id)".to_owned());
    }
    if listen == upstream {
        return Err("--port and --provider-port must be different".to_owned());
    }
    if provider_override() {
        return Err("unset KAMIMUSUHI_LLM_PROVIDER for local setup and serve".to_owned());
    }
    let binary = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name(format!(
            "kamimusuhi-runtime{}",
            std::env::consts::EXE_SUFFIX
        ));
    if !valid_binary(&binary) {
        return Err("build kamimusuhi-runtime alongside kamimusuhi before setup".to_owned());
    }

    // Reserve a fresh directory atomically, including against dangling symlinks
    // and concurrent initializers. Publish the config only after enrollment.
    let mut dir = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    if let Some(parent) = root.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| format!("create parent directory: {e}"))?;
    }
    dir.create(&root)
        .map_err(|e| format!("setup requires a new directory: {e}"))?;
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let individual = root.join("runtime/individual");
    let config_path = root.join("config/resident.json");
    let node_url = format!("http://127.0.0.1:{listen}");
    let raw = json!({
        "node": {"id":"local", "role":"continuity", "listen":format!("127.0.0.1:{listen}")},
        "paths": {"root":root},
        "tiers": [{
            "name":"local", "base_url":format!("http://127.0.0.1:{upstream}/v1"),
            "model":model, "billing":"local", "node_local":true
        }],
        "dialogue": {"dir":individual, "runtime_binary":binary, "privacy":"local-only"},
        "feed": {"manual_only":true, "disable_muse_backup":true}
    });
    let config: Config = serde_json::from_value(raw.clone()).map_err(|e| e.to_string())?;
    config.validate()?;
    let context = identity::single_node_context(&config)?;
    let base_url = format!("{node_url}/v1");
    let persona = PersonaSetting {
        backend: PersonaBackendKind::OpenaiCompatible,
        provider: Some(PersonaProviderConfig {
            backend_id: persona_backend_id_for(&base_url, "kamimusuhi"),
            locality: LocalityClass::LocalHost,
            base_url,
            model: "kamimusuhi".to_owned(),
            auth_env: None,
            timeout_ms: 120_000,
            tls_root_ca_path: None,
            system_instruction: None,
            reasoning: Default::default(),
            extra_body: None,
        }),
        seed: Default::default(),
    };
    let runtime = Runtime::init_local_resident(&individual, persona, context)
        .map_err(|e| format!("local initialization failed, directory preserved: {e}"))?;
    let id = runtime.individual_id();
    runtime.stopping();
    let mut bytes = serde_json::to_vec_pretty(&raw).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    atomic_write(&config_path, &bytes).map_err(|e| format!("write resident.json: {e}"))?;
    if json {
        println!(
            "{}",
            json!({"config":config_path, "url":node_url, "individual_id":id})
        );
    } else {
        println!(
            "Created individual {id}\nConfig: {}\nLocal URL: {node_url}",
            config_path.display()
        );
        println!("Next: run doctor, then serve with this --config. No provider was contacted.");
    }
    Ok(ExitCode::SUCCESS)
}

#[derive(Serialize)]
struct Check {
    name: &'static str,
    state: &'static str,
    detail: &'static str,
}

#[derive(Default, Serialize)]
struct Report {
    checks: Vec<Check>,
}

impl Report {
    fn record(&mut self, name: &'static str, state: &'static str, detail: &'static str) {
        self.checks.push(Check {
            name,
            state,
            detail,
        });
    }

    fn require(&mut self, name: &'static str, ok: bool, hint: &'static str) {
        if ok {
            self.record(name, "pass", "");
        } else {
            self.record(name, "fail", hint);
        }
    }

    fn inspect(&mut self, path: &Path) {
        let Ok(config) = Config::load(path) else {
            self.record(
                "config",
                "fail",
                "Check the path and run check-config --config <path>.",
            );
            return;
        };
        self.record("config", "pass", "");
        let missing_auth = config
            .tiers
            .iter()
            .filter_map(|tier| tier.auth_env.as_deref())
            .any(|name| !kamimusuhi_runtime::dialogue_setup::environment_value_available(name));
        self.require(
            "tier_credentials",
            !missing_auth,
            "Check tier auth_env names in the service environment.",
        );
        let Some(dialogue) = &config.dialogue else {
            self.record(
                "dialogue",
                "skip",
                "Proxy only. No individual is configured.",
            );
            return;
        };
        self.require(
            "runtime_binary",
            valid_binary(&dialogue.runtime_binary),
            "Check dialogue.runtime_binary and the executable bit.",
        );
        self.require(
            "provider_override",
            !provider_override(),
            "KAMIMUSUHI_LLM_PROVIDER overrides runtime.json. Check the service environment.",
        );
        let dir = &dialogue.dir;
        let Ok(runtime) = RuntimeConfig::load(&RuntimePaths::new(dir).config()) else {
            self.record(
                "runtime_config",
                "fail",
                "Check dialogue.dir and runtime.json. Preserve the original directory.",
            );
            return;
        };
        self.record("runtime_config", "pass", "");
        self.require("persona",
            runtime.persona.backend == PersonaBackendKind::OpenaiCompatible
            && dialogue.privacy.replace('-', "_").parse().is_ok_and(|privacy| runtime.persona.check_privacy(privacy).is_ok())
            && runtime.build_persona().is_ok() && runtime.persona_seed().is_ok(),
            "Check the persona endpoint, locality, privacy and seed. A fake persona cannot serve talk.");
        if let Some(auth) = runtime
            .persona
            .provider
            .as_ref()
            .and_then(|p| p.auth_env.as_deref())
        {
            self.require(
                "persona_credentials",
                kamimusuhi_runtime::dialogue_setup::environment_value_available(auth),
                "Check persona auth_env in the service environment.",
            );
        }
        let Ok((individual, _)) = Runtime::inspect_continuity(dir) else {
            self.record("continuity", "fail", "Check the database, schema version, genome and canonical head. Do not reinitialize.");
            return;
        };
        self.record("continuity", "pass", "");
        if !config.peers.is_empty() {
            self.record(
                "identity",
                "skip",
                "Peer declarations require the live resident context.",
            );
            return;
        }
        let binding = Binding {
            individual_id: individual.individual_id,
            root_commit_id: individual.root_commit_id,
        };
        let state = identity::single_node_context(&config)
            .ok()
            .and_then(|ctx| Manifest::capture_with_declarations(&runtime, binding, ctx).ok())
            .and_then(|manifest| Gate::status(dir, &manifest).ok())
            .map(|status| status.state);
        match state {
            Some(GateState::Continue) => self.record("identity", "pass", ""),
            Some(GateState::AcceptRequired) => self.record("identity", "fail",
                "Configuration changed. Review identity-status with the resident declarations before continuing."),
            _ => self.record("identity", "fail",
                "Check the declaration, identity manifest and database binding. Do not replace the manifest."),
        }
    }
}

pub fn doctor(path: &Path, json: bool) -> ExitCode {
    let mut report = Report::default();
    report.inspect(path);
    let ok = report.checks.iter().all(|check| check.state != "fail");
    if json {
        println!(
            "{}",
            json!({"ok":ok, "scope":"offline", "checks":report.checks})
        );
    } else {
        println!("Offline checks (no network or generation)");
        for check in report.checks {
            println!("{:4}  {:20} {}", check.state, check.name, check.detail);
        }
    }
    ExitCode::from(u8::from(!ok))
}
