#![no_main]

use archpilot_analysis::{KnowledgeGraph, analyze_blast_radius, analyze_impact};
use archpilot_core::RepositorySnapshot;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() > 1024 * 1024 {
        return;
    }
    let Ok(snapshot) = serde_json::from_slice::<RepositorySnapshot>(data) else {
        return;
    };
    let graph = KnowledgeGraph::new(&snapshot);
    let query = snapshot
        .components
        .first()
        .map_or("", |component| component.name.as_str());
    let _ = graph.resolve_entity(query);
    let _ = analyze_blast_radius(&snapshot, query);
    let _ = analyze_impact(&snapshot, query);
});
