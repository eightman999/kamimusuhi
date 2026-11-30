//! Wave 3b performance guard for Library retrieval.
//!
//! Seeds 1,200 chunks across 100 artifacts and checks that the SQL prefilter +
//! artifact JOIN returns exactly the same ranked hits as a reference full scan,
//! then measures repeated retrieval latency.

mod common;

use std::time::{Duration, Instant};

use common::{BOOT_A, TempDb, bootstrap, open};
use kamimusuhi_core::ids::LibraryArtifactId;
use kamimusuhi_core::library::{
    LibraryHit, LibraryMediaType, LibraryQuery, LibraryRepository, NewLibraryArtifact, score_chunk,
};

const ARTIFACT_COUNT: usize = 100;
const CHUNKS_PER_ARTIFACT: usize = 12;
const BASE_ARTIFACT_ID: u128 = 0x1000;

fn artifact_id(index: usize) -> LibraryArtifactId {
    LibraryArtifactId::from_u128(BASE_ARTIFACT_ID + index as u128)
}

fn chunk_line(artifact: usize, chunk: usize) -> String {
    match (artifact, chunk) {
        (7, 5) => "needle alpha beta".to_owned(),
        (12, 3) => "needle alpha".to_owned(),
        (25, 8) => "beta needle".to_owned(),
        (33, 1) => "alpha".to_owned(),
        (44, 2) => "beta".to_owned(),
        (60, 7) => "NEEDLE uppercase ascii".to_owned(),
        (70, 4) => "ÄPFEL ÜBER".to_owned(),
        (80, 6) => "Kelvin K marker".to_owned(),
        _ => format!("artifact {artifact:03} chunk {chunk:02} filler text"),
    }
}

fn artifact_content(index: usize) -> String {
    let mut content = String::new();
    for chunk in 0..CHUNKS_PER_ARTIFACT {
        content.push_str(&chunk_line(index, chunk));
        content.push_str("\n\n");
    }
    content
}

/// The pre-optimisation semantics: load every chunk in candidate order, score
/// in Rust, then rank with a stable sort.
fn reference_retrieve(store: &dyn LibraryRepository, query: &LibraryQuery) -> Vec<LibraryHit> {
    let terms = query.terms();
    if terms.is_empty() {
        return Vec::new();
    }
    let mut artifacts = match query.artifact_id {
        Some(id) => store.get_artifact(id).unwrap().into_iter().collect(),
        None => store.artifacts().unwrap(),
    };
    artifacts.sort_by_key(|artifact| artifact.artifact_id.to_string());

    let mut hits = Vec::new();
    for artifact in artifacts {
        for chunk in store.chunks(artifact.artifact_id).unwrap() {
            let matched_terms = score_chunk(&chunk.text, &terms);
            if matched_terms == 0 {
                continue;
            }
            hits.push(LibraryHit {
                chunk,
                artifact: artifact.clone(),
                matched_terms,
            });
        }
    }
    hits.sort_by(|a, b| b.matched_terms.cmp(&a.matched_terms));
    if let Some(limit) = query.limit {
        hits.truncate(limit);
    }
    hits
}

#[test]
fn retrieval_is_exact_and_fast_at_library_scale() {
    let db = TempDb::new();
    let store = open(&db.path, 1);
    bootstrap(&store, BOOT_A);

    for index in 0..ARTIFACT_COUNT {
        let artifact = store
            .import(NewLibraryArtifact {
                artifact_id: artifact_id(index),
                source_uri: Some(format!("file:///artifact-{index:03}.txt")),
                title: Some(format!("Artifact {index:03}")),
                media_type: LibraryMediaType::PlainText,
                content: artifact_content(index),
            })
            .unwrap();
        assert_eq!(artifact.chunk_count as usize, CHUNKS_PER_ARTIFACT);
    }

    let total_chunks = ARTIFACT_COUNT * CHUNKS_PER_ARTIFACT;
    assert!(total_chunks >= 1_000);
    assert_eq!(store.artifacts().unwrap().len(), ARTIFACT_COUNT);

    let queries = [
        LibraryQuery::new("needle"),
        LibraryQuery::new("NEEDLE"),
        LibraryQuery::new("needle alpha beta"),
        LibraryQuery::new("alpha").in_artifact(artifact_id(33)),
        LibraryQuery::new("needle").in_artifact(artifact_id(12)),
        LibraryQuery::new("needle").in_artifact(artifact_id(99)),
        LibraryQuery::new("needle alpha beta").limited(2),
        LibraryQuery::new("missing-term"),
        LibraryQuery::new("äpfel"),
        LibraryQuery::new("ÄPFEL"),
        LibraryQuery::new("kelvin"),
        LibraryQuery::new(""),
        LibraryQuery::new("   "),
    ];
    for query in &queries {
        assert_eq!(
            store.retrieve(query).unwrap(),
            reference_retrieve(&store, query),
            "retrieval differs from the reference full scan for {query:?}"
        );
    }

    let ranked = store
        .retrieve(&LibraryQuery::new("needle alpha beta"))
        .unwrap();
    assert_eq!(ranked.len(), 6);
    assert_eq!(
        ranked
            .iter()
            .map(|hit| hit.matched_terms)
            .collect::<Vec<_>>(),
        vec![3, 2, 2, 1, 1, 1]
    );
    assert_eq!(
        ranked
            .iter()
            .map(|hit| hit.chunk.ordinal)
            .collect::<Vec<_>>(),
        vec![5, 3, 8, 1, 2, 7]
    );
    assert_eq!(
        ranked
            .iter()
            .map(LibraryHit::artifact_id)
            .collect::<Vec<_>>(),
        vec![
            artifact_id(7),
            artifact_id(12),
            artifact_id(25),
            artifact_id(33),
            artifact_id(44),
            artifact_id(60),
        ]
    );
    assert_eq!(ranked[0].chunk.text, "needle alpha beta");

    let unicode = store.retrieve(&LibraryQuery::new("äpfel")).unwrap();
    assert_eq!(unicode.len(), 1);
    assert_eq!(unicode[0].artifact_id(), artifact_id(70));
    assert_eq!(unicode[0].chunk.text, "ÄPFEL ÜBER");
    assert_eq!(
        unicode[0].artifact,
        store.get_artifact(artifact_id(70)).unwrap().unwrap()
    );

    // U+212A lowercases to ASCII "k" under Rust's Unicode rules but not under
    // SQLite's built-in lower(); the prefilter normalises it explicitly.
    let kelvin = store.retrieve(&LibraryQuery::new("kelvin")).unwrap();
    assert_eq!(kelvin.len(), 1);
    assert_eq!(kelvin[0].artifact_id(), artifact_id(80));
    assert_eq!(kelvin[0].chunk.ordinal, 6);

    let narrow = LibraryQuery::new("needle");
    let started = Instant::now();
    for _ in 0..50 {
        let hits = store.retrieve(&narrow).unwrap();
        assert_eq!(hits.len(), 4);
    }
    let elapsed = started.elapsed();
    println!(
        "wave3_library_perf: 50 retrievals over {total_chunks} chunks in {elapsed:?} ({:.2} ms/call)",
        elapsed.as_secs_f64() * 1000.0 / 50.0
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "50 retrievals took {elapsed:?}, expected well under 500ms"
    );
}
