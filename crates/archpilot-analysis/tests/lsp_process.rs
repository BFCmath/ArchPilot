use std::path::{Path, PathBuf};
use std::time::Duration;

use archpilot_analysis::{LanguageAdapter, LspClient, LspError, ManagedLaunch, Readiness};
use archpilot_core::{Language, SymbolKind};
use serde_json::Value;
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
struct FakeAdapter {
    mode: &'static str,
    timeout: Duration,
}

impl LanguageAdapter for FakeAdapter {
    fn language(&self) -> Language {
        Language::Rust
    }

    fn language_id(&self, _path: &Path) -> &'static str {
        "rust"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["rs"]
    }

    fn executable(&self) -> &'static str {
        "archpilot-fake-lsp"
    }

    fn arguments(&self, _workspace: &Path) -> Vec<String> {
        vec![self.mode.to_owned()]
    }

    fn symbol_kind(&self, _lsp_kind: u32) -> SymbolKind {
        SymbolKind::Function
    }

    fn readiness(&self) -> Readiness {
        Readiness::Initialize
    }

    fn startup_timeout(&self) -> Duration {
        self.timeout
    }

    fn request_timeout(&self) -> Duration {
        self.timeout
    }
}

fn launch(temp: &tempfile::TempDir, adapter: &FakeAdapter) -> ManagedLaunch {
    ManagedLaunch {
        program: PathBuf::from(env!("CARGO_BIN_EXE_archpilot-fake-lsp")),
        arguments: adapter.arguments(temp.path()),
        workspace: temp.path().to_path_buf(),
        writable_cache: temp.path().join("cache"),
        sandboxed: false,
    }
}

#[tokio::test]
async fn managed_child_handles_fragmented_frames_and_diagnostics() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("cache")).unwrap();
    let source = temp.path().join("source.rs");
    std::fs::write(&source, "fn fixture() {}\n").unwrap();
    let adapter = FakeAdapter {
        mode: "fragmented",
        timeout: Duration::from_secs(1),
    };
    let client = LspClient::launch(launch(&temp, &adapter), &adapter)
        .await
        .unwrap();
    client
        .did_open(&source, "rust", "fn fixture() {}\n")
        .await
        .unwrap();
    let symbols = client.document_symbols(&source).await.unwrap();
    assert_eq!(symbols[0]["name"], "fixture");
    tokio::task::yield_now().await;
    assert_eq!(
        client.diagnostics().await["file:///fixture/source.rs"][0].code,
        Some(Value::String("unused".to_owned()))
    );
    client.shutdown().await.unwrap();
}

#[tokio::test]
async fn managed_child_negotiates_and_collects_pull_diagnostics() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("cache")).unwrap();
    let source = temp.path().join("source.rs");
    std::fs::write(&source, "fn fixture() {}\n").unwrap();
    let adapter = FakeAdapter {
        mode: "pull-diagnostics",
        timeout: Duration::from_secs(1),
    };
    let client = LspClient::launch(launch(&temp, &adapter), &adapter)
        .await
        .unwrap();
    assert!(client.supports_pull_diagnostics());
    client
        .did_open(&source, "rust", "fn fixture() {}\n")
        .await
        .unwrap();
    let diagnostics = client.pull_diagnostics(&source).await.unwrap();
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(
        diagnostics[0].code,
        Some(Value::String("unused-pull".to_owned()))
    );
    let stored = client.diagnostics().await;
    assert_eq!(
        stored.values().next().unwrap()[0].message,
        "unused pull fixture"
    );
    client.shutdown().await.unwrap();
}

#[tokio::test]
async fn managed_child_receives_only_the_allowlisted_environment() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("cache")).unwrap();
    let adapter = FakeAdapter {
        mode: "normal",
        timeout: Duration::from_secs(1),
    };
    let client = LspClient::launch(launch(&temp, &adapter), &adapter)
        .await
        .unwrap();
    let environment = client
        .request("archpilot/testEnvironment", serde_json::json!({}))
        .await
        .unwrap();
    let environment = environment.as_object().unwrap();
    for name in environment.keys() {
        assert!(
            !["KEY", "TOKEN", "SECRET", "PASSWORD"]
                .iter()
                .any(|marker| name.to_ascii_uppercase().contains(marker)),
            "credential-like variable leaked to LSP: {name}"
        );
    }
    let expected_home = temp.path().join("cache").to_string_lossy().into_owned();
    assert_eq!(
        environment.get("HOME").and_then(serde_json::Value::as_str),
        Some(expected_home.as_str())
    );
    assert!(environment.contains_key("PATH"));
    assert!(environment.contains_key("TMPDIR"));
    client.shutdown().await.unwrap();
}

#[tokio::test]
async fn sandboxed_child_receives_null_lsp_process_id_for_pid_namespace_safety() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("cache")).unwrap();
    let adapter = FakeAdapter {
        mode: "expect-null-process-id",
        timeout: Duration::from_secs(1),
    };
    let mut managed = launch(&temp, &adapter);
    managed.sandboxed = true;
    let client = LspClient::launch(managed, &adapter).await.unwrap();
    client.shutdown().await.unwrap();
}

#[tokio::test]
async fn managed_child_timeout_is_reported() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("cache")).unwrap();
    let source = temp.path().join("source.rs");
    std::fs::write(&source, "fn fixture() {}\n").unwrap();
    let adapter = FakeAdapter {
        mode: "delay-on-symbol",
        timeout: Duration::from_millis(30),
    };
    let client = LspClient::launch(launch(&temp, &adapter), &adapter)
        .await
        .unwrap();
    assert!(matches!(
        client.document_symbols(&source).await,
        Err(LspError::Timeout { .. })
    ));
    let _ = client.shutdown().await;
}

#[tokio::test]
async fn managed_child_request_cancellation_returns_without_waiting_for_server_delay() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("cache")).unwrap();
    let adapter = FakeAdapter {
        mode: "delay-on-symbol",
        timeout: Duration::from_secs(1),
    };
    let client = LspClient::launch(launch(&temp, &adapter), &adapter)
        .await
        .unwrap();
    let cancellation = CancellationToken::new();
    let request = client.request_cancellable(
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": "file:///fixture/source.rs"}}),
        &cancellation,
    );
    tokio::pin!(request);
    tokio::select! {
        result = &mut request => panic!("request completed before cancellation: {result:?}"),
        () = tokio::time::sleep(Duration::from_millis(20)) => cancellation.cancel(),
    }
    assert!(matches!(
        request.await,
        Err(LspError::Cancelled(method)) if method == "textDocument/documentSymbol"
    ));
    client.shutdown().await.unwrap();
}

#[tokio::test]
async fn managed_child_malformed_response_and_exit_are_reported() {
    for mode in ["malformed-on-symbol", "exit-on-symbol"] {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("cache")).unwrap();
        let source = temp.path().join("source.rs");
        std::fs::write(&source, "fn fixture() {}\n").unwrap();
        let adapter = FakeAdapter {
            mode,
            timeout: Duration::from_secs(1),
        };
        let client = LspClient::launch(launch(&temp, &adapter), &adapter)
            .await
            .unwrap();
        assert!(matches!(
            client.document_symbols(&source).await,
            Err(LspError::Process(_))
        ));
    }
}

#[tokio::test]
async fn managed_child_startup_failure_is_reported() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("cache")).unwrap();
    let adapter = FakeAdapter {
        mode: "startup-exit",
        timeout: Duration::from_secs(1),
    };
    assert!(
        LspClient::launch(launch(&temp, &adapter), &adapter)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn managed_child_startup_timeout_is_reported() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("cache")).unwrap();
    let adapter = FakeAdapter {
        mode: "delay-on-initialize",
        timeout: Duration::from_millis(30),
    };
    assert!(matches!(
        LspClient::launch(launch(&temp, &adapter), &adapter).await,
        Err(LspError::Timeout { method, .. }) if method == "initialize"
    ));
}

#[tokio::test]
async fn managed_child_returns_duplicate_symbols_definitions_references_and_hierarchies() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("cache")).unwrap();
    let source = temp.path().join("source.rs");
    std::fs::write(
        &source,
        "struct left;\nfn run() {}\n\nstruct right;\nfn run() {}\n",
    )
    .unwrap();
    let adapter = FakeAdapter {
        mode: "semantic",
        timeout: Duration::from_secs(1),
    };
    let client = LspClient::launch(launch(&temp, &adapter), &adapter)
        .await
        .unwrap();
    let symbols = client.document_symbols(&source).await.unwrap();
    assert_eq!(symbols.len(), 2);
    assert_eq!(symbols[0]["children"][0]["name"], "run");
    assert_eq!(symbols[1]["children"][0]["name"], "run");
    assert_eq!(client.definition(&source, 1, 5).await.unwrap().len(), 1);
    assert_eq!(client.references(&source, 1, 5).await.unwrap().len(), 2);
    assert_eq!(
        client.implementations(&source, 1, 5).await.unwrap().len(),
        1
    );
    let types = client.prepare_type_hierarchy(&source, 1, 5).await.unwrap();
    assert_eq!(
        client
            .type_hierarchy_supertypes(types[0].clone())
            .await
            .unwrap()[0]["name"],
        "Parent"
    );
    assert_eq!(
        client
            .type_hierarchy_subtypes(types[0].clone())
            .await
            .unwrap()[0]["name"],
        "Grandchild"
    );
    let calls = client.prepare_call_hierarchy(&source, 1, 5).await.unwrap();
    assert_eq!(
        client.incoming_calls(calls[0].clone()).await.unwrap()[0]["from"]["name"],
        "incoming"
    );
    assert_eq!(
        client.outgoing_calls(calls[0].clone()).await.unwrap()[0]["to"]["name"],
        "outgoing"
    );
    client.shutdown().await.unwrap();
}
