#![no_main]

use archpilot_analysis::{AnalysisOptions, Analyzer};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.is_empty() || data.len() > 64 * 1024 {
        return;
    }
    let extensions = ["py", "ts", "js", "go", "java", "php", "rs", "cs"];
    let extension = extensions[data[0] as usize % extensions.len()];
    let Ok(directory) = tempfile::tempdir() else {
        return;
    };
    if std::fs::write(directory.path().join(format!("input.{extension}")), data).is_err() {
        return;
    }
    let Ok(analyzer) = Analyzer::new(directory.path()) else {
        return;
    };
    let _ = analyzer.analyze(
        &AnalysisOptions {
            full: true,
            max_file_bytes: 64 * 1024,
            allow_unsandboxed_lsp: false,
        },
        |_| {},
    );
});
