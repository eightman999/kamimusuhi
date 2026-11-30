//! Wave 2 invariants on the intercom intake, exercised through the public
//! API with generated inputs (no threads, no network, no runtime process).
//!
//! * A peer cannot mutate or close a conversation opened by another peer.
//! * `queue_send` rejects malformed `conversation` / `in_reply_to` ids
//!   before anything reaches the durable outbox.
//! * Accepted envelopes survive a restart: none is silently dropped, and a
//!   resend of an accepted id is deduplicated rather than re-queued.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use kamimusuhi_resident::config::Config;
use kamimusuhi_resident::intercom::{Envelope, Kind};
use kamimusuhi_resident::spool::Spool;
use kamimusuhi_resident::state::Shared;
use proptest::prelude::*;
use serde_json::{Value, json};

const MAX_ID_CHARS: usize = 128;

fn resident(root: &Path) -> Arc<Shared> {
    let rt = root.join("rt");
    std::fs::create_dir_all(&rt).unwrap();
    std::fs::write(rt.join("kamimusuhi.sqlite"), b"").unwrap();
    // Never executed: these tests do not spawn the inbound worker.
    let bin = root.join("fake-runtime");
    std::fs::write(&bin, "#!/bin/sh\nexit 1\n").unwrap();
    let config: Config = serde_json::from_value(json!({
        "node": {"id": "pi", "role": "continuity", "listen": "127.0.0.1:0"},
        "paths": {"root": root},
        "dialogue": {"runtime_binary": bin, "dir": rt, "timeout_secs": 5},
        "peers": [
            {"id": "mac", "role": "cognition", "url": "http://127.0.0.1:1"},
            {"id": "mac2", "role": "cognition", "url": "http://127.0.0.1:1"},
        ],
        "intercom": {"sisters": {"mac": {"label": "長女"}, "mac2": {"label": "次女"}}},
    }))
    .unwrap();
    config.validate().unwrap();
    let spool = Spool::new(root.join("spool"), "pi").unwrap();
    Arc::new(Shared::new(config, spool, 1, None))
}

fn state_file(root: &Path) -> PathBuf {
    root.join("current_state").join("intercom.json")
}

/// The persisted intercom state, or an empty state when nothing was written
/// (a rejected call never persists).
fn read_state(root: &Path) -> Value {
    std::fs::read(state_file(root))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| json!({}))
}

fn envelope(from: &str, id: &str, conversation: Option<&str>, kind: Kind) -> Envelope {
    serde_json::from_value(json!({
        "id": id, "from": from, "to": "pi", "hop": 0,
        "conversation": conversation,
        "kind": serde_json::to_value(kind).unwrap(),
        "body": "伝言", "sent_at": 1,
    }))
    .unwrap()
}

/// Ids the intake accepts: 1..=128 chars from `[A-Za-z0-9_.@-]`.
fn valid_id() -> impl Strategy<Value = String> {
    proptest::string::string_regex(&format!("[A-Za-z0-9_.@-]{{1,{MAX_ID_CHARS}}}")).unwrap()
}

/// Ids the intake must refuse: empty, too long, or with a disallowed byte.
fn invalid_id() -> impl Strategy<Value = String> {
    prop_oneof![
        Just(String::new()),
        proptest::string::string_regex(&format!(
            "[a-z0-9]{{{},{}}}",
            MAX_ID_CHARS + 1,
            MAX_ID_CHARS + 40
        ))
        .unwrap(),
        (
            proptest::string::string_regex("[a-z0-9]{0,8}").unwrap(),
            prop_oneof![
                Just(' '),
                Just('/'),
                Just(':'),
                Just('#'),
                Just('!'),
                Just('é'),
                Just('\n')
            ],
            proptest::string::string_regex("[a-z0-9]{0,8}").unwrap(),
        )
            .prop_map(|(a, c, b)| format!("{a}{c}{b}")),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Peer B names a conversation peer A opened. Every attempt is refused
    /// permanently, leaves the conversation untouched, and A's own traffic
    /// still goes through afterwards.
    #[test]
    fn peer_b_cannot_mutate_or_close_peer_a_conversation(
        conv in valid_id(),
        attacks in proptest::collection::vec(any::<bool>(), 1..5),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let shared = resident(dir.path());
        let opened = shared.intercom.accept(
            &shared,
            envelope("mac", "a-open", Some(&conv), Kind::Message),
        );
        prop_assert_eq!(opened.0, 200);
        prop_assert_eq!(&opened.1["accepted"], &json!(true));

        for (n, close) in attacks.iter().enumerate() {
            let kind = if *close { Kind::Close } else { Kind::Message };
            let id = format!("b-attack-{n}");
            let (status, body) =
                shared.intercom.accept(&shared, envelope("mac2", &id, Some(&conv), kind));
            prop_assert_eq!(status, 200);
            prop_assert_eq!(&body["accepted"], &json!(false), "{}", body);
        }

        let state = read_state(dir.path());
        let inbound: Vec<&str> = state["inbound"]
            .as_array()
            .map(|q| q.iter().filter_map(|e| e["id"].as_str()).collect())
            .unwrap_or_default();
        prop_assert_eq!(inbound, vec!["a-open"], "attacker envelopes must not queue");
        let entry = state["conversations"]
            .as_array()
            .and_then(|c| c.iter().find(|c| c["id"] == json!(conv)))
            .cloned()
            .expect("conversation kept");
        prop_assert_eq!(&entry["peer"], &json!("mac"));
        prop_assert_eq!(&entry["closed"], &json!(false));
        prop_assert_eq!(&entry["last_in"], &json!("a-open"));

        let (status, body) = shared
            .intercom
            .accept(&shared, envelope("mac", "a-follow-up", Some(&conv), Kind::Message));
        prop_assert_eq!(status, 200);
        prop_assert_eq!(&body["accepted"], &json!(true), "{}", body);
    }

    /// An invalid optional id is refused before anything is enqueued; a valid
    /// one is queued under exactly that conversation.
    #[test]
    fn queue_send_validates_conversation_and_in_reply_to(
        bad in invalid_id(),
        good in valid_id(),
        bad_on_conversation in any::<bool>(),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let shared = resident(dir.path());
        let (conversation, in_reply_to) = if bad_on_conversation {
            (Some(bad.clone()), None)
        } else {
            (None, Some(bad.clone()))
        };
        let refused = shared.intercom.queue_send(
            &shared, "mio", "mac", "hi", conversation, in_reply_to, Kind::Message,
        );
        prop_assert!(refused.is_err(), "accepted invalid id {bad:?}");
        let state = read_state(dir.path());
        prop_assert!(
            state["outbox"].as_array().is_none_or(Vec::is_empty),
            "refused send reached the outbox"
        );

        let queued = shared
            .intercom
            .queue_send(&shared, "mio", "mac", "hi", Some(good.clone()), None, Kind::Message)
            .expect("valid conversation id queues");
        prop_assert_eq!(&queued["conversation"], &json!(good));
    }

    /// Crash conservation at the intake: the state image on disk after N
    /// accepted envelopes lists exactly those envelopes in arrival order,
    /// and a restarted resident still holds all of them (none silently
    /// dropped), while resends are deduplicated instead of re-queued.
    #[test]
    fn accepted_envelopes_survive_restart_without_loss(
        count in 1usize..8,
        seed in any::<u32>(),
    ) {
        let live = tempfile::tempdir().unwrap();
        let shared = resident(live.path());
        let ids: Vec<String> = (0..count).map(|n| format!("m-{seed}-{n}")).collect();
        for id in &ids {
            let (status, body) =
                shared.intercom.accept(&shared, envelope("mac", id, None, Kind::Message));
            prop_assert_eq!(status, 200);
            prop_assert_eq!(&body["accepted"], &json!(true));
        }
        let image = read_state(live.path());

        let restarted_root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(restarted_root.path().join("current_state")).unwrap();
        std::fs::write(
            state_file(restarted_root.path()),
            serde_json::to_vec(&image).unwrap(),
        )
        .unwrap();
        let restarted = resident(restarted_root.path());

        let inbound: Vec<&str> = image["inbound"]
            .as_array()
            .map(|q| q.iter().filter_map(|e| e["id"].as_str()).collect())
            .unwrap_or_default();
        prop_assert_eq!(inbound, ids.iter().map(String::as_str).collect::<Vec<_>>());
        prop_assert!(image.get("in_flight").is_none(), "no turn was started");

        for id in &ids {
            let (_, body) =
                restarted.intercom.accept(&restarted, envelope("mac", id, None, Kind::Message));
            prop_assert_eq!(&body["dedup"], &json!(true), "{}", body);
        }
    }
}

#[test]
fn over_long_ids_are_the_exact_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let shared = resident(dir.path());
    let at_limit = "a".repeat(MAX_ID_CHARS);
    let over = "a".repeat(MAX_ID_CHARS + 1);
    assert!(
        shared
            .intercom
            .queue_send(
                &shared,
                "mio",
                "mac",
                "hi",
                Some(at_limit),
                None,
                Kind::Message
            )
            .is_ok()
    );
    assert!(
        shared
            .intercom
            .queue_send(&shared, "mio", "mac", "hi", Some(over), None, Kind::Message)
            .is_err()
    );
}
