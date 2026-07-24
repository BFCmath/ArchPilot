use std::collections::{BTreeMap, HashMap};
use std::env;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use archpilot_core::Language;
use flate2::read::GzDecoder;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, Notify, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::adapters::{LanguageAdapter, Readiness};

const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 64 * 1024;
const MAX_LSP_ARCHIVE_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LspTool {
    pub id: &'static str,
    pub language: Language,
    pub executable: &'static str,
    pub version: &'static str,
    pub version_probe: VersionProbe,
    pub license: &'static str,
    pub required_runtime: Option<&'static str>,
    pub runtime_version: Option<&'static str>,
    pub source_url: &'static str,
    pub sha256: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionProbe {
    DashVersion,
    VersionSubcommand,
}

impl VersionProbe {
    fn arguments(self) -> &'static [&'static str] {
        match self {
            Self::DashVersion => &["--version"],
            Self::VersionSubcommand => &["version"],
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct OwnedInstallReceipt {
    tool_id: String,
    version: String,
    source_sha256: String,
    executable_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspAvailability {
    Missing,
    Available {
        executable: PathBuf,
        sandbox: PathBuf,
    },
    BlockedWithoutSandbox {
        executable: PathBuf,
    },
    BlockedWithUnverifiedSandbox {
        executable: PathBuf,
        sandbox: PathBuf,
    },
    UnverifiedVersion {
        executable: PathBuf,
        expected: &'static str,
    },
    UnverifiedRuntime {
        executable: PathBuf,
        runtime: &'static str,
        expected: &'static str,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxAvailability {
    Missing,
    Verified(PathBuf),
    ProbeFailed(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchPolicy {
    SandboxedOnly,
    AllowUnsandboxed,
}

#[derive(Debug, Clone)]
pub struct ManagedLaunch {
    pub program: PathBuf,
    pub arguments: Vec<String>,
    pub workspace: PathBuf,
    pub writable_cache: PathBuf,
    pub sandboxed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LspDiagnostic {
    pub uri: String,
    pub range: Value,
    pub severity: Option<u32>,
    pub code: Option<Value>,
    pub source: Option<String>,
    pub message: String,
    pub tags: Vec<u32>,
}

#[derive(Debug, Error)]
pub enum LspError {
    #[error("language server is missing: {0}")]
    Missing(String),
    #[error("language server installation requires explicit consent")]
    ConsentRequired,
    #[error("owned installation is not implemented for language server `{0}`")]
    UnsupportedInstaller(String),
    #[error("language server `{tool}` does not report the pinned version {expected}")]
    UnverifiedVersion {
        tool: String,
        expected: &'static str,
    },
    #[error("language server `{tool}` requires pinned runtime {runtime} {expected}")]
    UnverifiedRuntime {
        tool: String,
        runtime: &'static str,
        expected: &'static str,
    },
    #[error(
        "language server launch is blocked because a verified bubblewrap boundary is unavailable"
    )]
    SandboxRequired,
    #[error("language server process failed: {0}")]
    Process(String),
    #[error("language server request `{method}` timed out after {seconds}s")]
    Timeout { method: String, seconds: u64 },
    #[error("language server request `{0}` was cancelled")]
    Cancelled(String),
    #[error("language server returned an error for `{method}`: {error}")]
    Response { method: String, error: Value },
    #[error("malformed JSON-RPC: {0}")]
    Protocol(String),
    #[error("language server I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("language server JSON failed: {0}")]
    Json(#[from] serde_json::Error),
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, LspError>>>>>;
type RpcWriter = Pin<Box<dyn AsyncWrite + Send>>;

#[derive(Default)]
struct ReadinessState {
    ready: AtomicBool,
    notify: Notify,
    progress_titles: Mutex<HashMap<String, String>>,
}

pub struct LspClient {
    child: Option<Arc<Mutex<Child>>>,
    stdin: Arc<Mutex<RpcWriter>>,
    next_id: AtomicU64,
    closed: Arc<AtomicBool>,
    pending: Pending,
    diagnostics: Arc<Mutex<BTreeMap<String, Vec<LspDiagnostic>>>>,
    diagnostic_generation: Arc<AtomicU64>,
    pull_diagnostic_provider: bool,
    readiness: Arc<ReadinessState>,
    stderr: Arc<Mutex<String>>,
    request_timeout: Duration,
    shutdown_timeout: Duration,
    reader_task: JoinHandle<()>,
    stderr_task: JoinHandle<()>,
}

impl LspTool {
    #[must_use]
    pub fn availability(&self) -> LspAvailability {
        let Some(executable) = find_executable(self.executable) else {
            return LspAvailability::Missing;
        };
        let sandbox = match sandbox_availability() {
            SandboxAvailability::Verified(sandbox) => sandbox,
            SandboxAvailability::ProbeFailed(sandbox) => {
                return LspAvailability::BlockedWithUnverifiedSandbox {
                    executable,
                    sandbox,
                };
            }
            SandboxAvailability::Missing => {
                return LspAvailability::BlockedWithoutSandbox { executable };
            }
        };
        if !is_owned_pinned_executable(self, &executable)
            && !reports_pinned_version(self, &executable, Some(&sandbox))
        {
            return LspAvailability::UnverifiedVersion {
                executable,
                expected: self.version,
            };
        }
        if let (Some(runtime), Some(expected)) = (self.required_runtime, self.runtime_version)
            && !reports_pinned_runtime(runtime, expected, Some(&sandbox))
        {
            return LspAvailability::UnverifiedRuntime {
                executable,
                runtime,
                expected,
            };
        }
        LspAvailability::Available {
            executable,
            sandbox,
        }
    }
}

#[must_use]
pub fn sandbox_availability() -> SandboxAvailability {
    let Some(sandbox) = find_executable("bwrap") else {
        return SandboxAvailability::Missing;
    };
    if sandbox_boundary_verified(&sandbox) {
        SandboxAvailability::Verified(sandbox)
    } else {
        SandboxAvailability::ProbeFailed(sandbox)
    }
}

pub async fn install_lsp_tool(
    tool: &LspTool,
    install_root: &Path,
    consent: bool,
) -> Result<PathBuf, LspError> {
    if !consent {
        return Err(LspError::ConsentRequired);
    }
    if tool.id != "rust-analyzer" {
        return Err(LspError::UnsupportedInstaller(tool.id.to_owned()));
    }
    let response = reqwest::get(tool.source_url)
        .await
        .map_err(|error| LspError::Process(format!("download failed: {error}")))?;
    if !response.status().is_success() {
        return Err(LspError::Process(format!(
            "download returned HTTP {}",
            response.status()
        )));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_LSP_ARCHIVE_BYTES as u64)
    {
        return Err(LspError::Process(
            "download exceeds the 128 MiB installer limit".to_owned(),
        ));
    }
    let mut archive = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk =
            chunk.map_err(|error| LspError::Process(format!("download body failed: {error}")))?;
        append_archive_chunk(&mut archive, &chunk)?;
    }
    install_lsp_archive(tool, install_root, &archive)
}

fn append_archive_chunk(archive: &mut Vec<u8>, chunk: &[u8]) -> Result<(), LspError> {
    append_archive_chunk_with_limit(archive, chunk, MAX_LSP_ARCHIVE_BYTES)
}

fn append_archive_chunk_with_limit(
    archive: &mut Vec<u8>,
    chunk: &[u8],
    limit: usize,
) -> Result<(), LspError> {
    if archive
        .len()
        .checked_add(chunk.len())
        .is_none_or(|size| size > limit)
    {
        return Err(LspError::Process(
            "download exceeds the 128 MiB installer limit".to_owned(),
        ));
    }
    archive.extend_from_slice(chunk);
    Ok(())
}

fn install_lsp_archive(
    tool: &LspTool,
    install_root: &Path,
    archive: &[u8],
) -> Result<PathBuf, LspError> {
    let digest = format!("{:x}", Sha256::digest(archive));
    if digest != tool.sha256 {
        return Err(LspError::Process(format!(
            "checksum mismatch for {} {}",
            tool.id, tool.version
        )));
    }
    const MAX_EXECUTABLE_BYTES: u64 = 256 * 1024 * 1024;
    let decoder = GzDecoder::new(archive);
    let mut executable = Vec::new();
    decoder
        .take(MAX_EXECUTABLE_BYTES + 1)
        .read_to_end(&mut executable)
        .map_err(|error| LspError::Process(format!("decompression failed: {error}")))?;
    if executable.len() as u64 > MAX_EXECUTABLE_BYTES {
        return Err(LspError::Process(
            "decompressed executable exceeds the 256 MiB installer limit".to_owned(),
        ));
    }
    if executable.is_empty() {
        return Err(LspError::Process(
            "downloaded executable is empty".to_owned(),
        ));
    }

    let tool_root = install_root.join(tool.id);
    std::fs::create_dir_all(&tool_root)?;
    let final_directory = tool_root.join(tool.version);
    if final_directory.exists() {
        return Err(LspError::Process(format!(
            "refusing to overwrite existing installation {}",
            final_directory.display()
        )));
    }
    let staging = tempfile::Builder::new()
        .prefix(".install-")
        .tempdir_in(&tool_root)?;
    let staged_executable = staging.path().join(tool.executable);
    let mut file = std::fs::File::create(&staged_executable)?;
    file.write_all(&executable)?;
    file.sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staged_executable, std::fs::Permissions::from_mode(0o755))?;
    }
    let receipt = OwnedInstallReceipt {
        tool_id: tool.id.to_owned(),
        version: tool.version.to_owned(),
        source_sha256: digest,
        executable_sha256: format!("{:x}", Sha256::digest(&executable)),
    };
    let receipt_path = staging.path().join(".archpilot-install.json");
    std::fs::write(&receipt_path, serde_json::to_vec_pretty(&receipt)?)?;
    std::fs::File::open(&receipt_path)?.sync_all()?;
    let staging_path = staging.keep();
    std::fs::rename(&staging_path, &final_directory)?;
    std::fs::File::open(&tool_root)?.sync_all()?;
    Ok(final_directory.join(tool.executable))
}

impl ManagedLaunch {
    pub fn for_adapter(
        adapter: &dyn LanguageAdapter,
        workspace: &Path,
        repository: &Path,
        cache: &Path,
        policy: LaunchPolicy,
    ) -> Result<Self, LspError> {
        let executable = find_executable(adapter.executable())
            .ok_or_else(|| LspError::Missing(adapter.executable().to_owned()))?;
        let verified_sandbox =
            find_executable("bwrap").filter(|path| sandbox_boundary_verified(path));
        if policy == LaunchPolicy::SandboxedOnly && verified_sandbox.is_none() {
            return Err(LspError::SandboxRequired);
        }
        if let Some(tool) = lsp_tools()
            .iter()
            .find(|tool| tool.executable == adapter.executable())
            && !is_owned_pinned_executable(tool, &executable)
            && !reports_pinned_version(tool, &executable, verified_sandbox.as_deref())
        {
            return Err(LspError::UnverifiedVersion {
                tool: tool.id.to_owned(),
                expected: tool.version,
            });
        }
        if let Some(tool) = lsp_tools()
            .iter()
            .find(|tool| tool.executable == adapter.executable())
            && let (Some(runtime), Some(expected)) = (tool.required_runtime, tool.runtime_version)
            && !reports_pinned_runtime(runtime, expected, verified_sandbox.as_deref())
        {
            return Err(LspError::UnverifiedRuntime {
                tool: tool.id.to_owned(),
                runtime,
                expected,
            });
        }
        let workspace = workspace.canonicalize()?;
        let repository = repository.canonicalize()?;
        if !workspace.starts_with(&repository) {
            return Err(LspError::Process(
                "language-server workspace escapes the repository".to_owned(),
            ));
        }
        std::fs::create_dir_all(cache)?;
        let writable_cache = cache.canonicalize()?;
        if let Some(bwrap) = verified_sandbox {
            let mut arguments = vec![
                "--die-with-parent".to_owned(),
                "--new-session".to_owned(),
                "--unshare-all".to_owned(),
                "--tmpfs".to_owned(),
                "/tmp".to_owned(),
                "--proc".to_owned(),
                "/proc".to_owned(),
                "--dev".to_owned(),
                "/dev".to_owned(),
            ];
            for system_path in ["/usr", "/bin", "/lib", "/lib64"] {
                if Path::new(system_path).exists() {
                    arguments.extend([
                        "--ro-bind".to_owned(),
                        system_path.to_owned(),
                        system_path.to_owned(),
                    ]);
                }
            }
            let executable = executable.canonicalize()?;
            let mut runtime_paths = sandbox_roots_for_executable(&executable);
            if let Some(runtime) = lsp_tools()
                .iter()
                .find(|tool| tool.executable == adapter.executable())
                .and_then(|tool| tool.required_runtime)
                .and_then(find_executable)
                .and_then(|runtime| runtime.canonicalize().ok())
                .and_then(|runtime| runtime.parent().map(Path::to_path_buf))
            {
                runtime_paths.push(runtime);
            }
            if adapter.language() == Language::Go {
                if let Some(go_parent) = find_executable("go")
                    .and_then(|go| go.canonicalize().ok())
                    .and_then(|go| go.parent().map(Path::to_path_buf))
                {
                    runtime_paths.push(go_parent);
                }
                if let Some(goroot) = go_runtime_root() {
                    runtime_paths.push(goroot);
                }
            }
            if adapter.language() == Language::Rust {
                runtime_paths.extend(rust_toolchain_roots(&workspace));
            }
            if adapter.language() == Language::Rust
                && let Some(cargo_parent) = find_executable("cargo")
                    .and_then(|cargo| cargo.canonicalize().ok())
                    .and_then(|cargo| cargo.parent().map(Path::to_path_buf))
            {
                runtime_paths.push(cargo_parent);
            }
            runtime_paths.sort();
            runtime_paths.dedup();
            for path in runtime_paths {
                arguments.extend([
                    "--ro-bind".to_owned(),
                    path.to_string_lossy().into_owned(),
                    path.to_string_lossy().into_owned(),
                ]);
            }
            arguments.extend([
                "--ro-bind".to_owned(),
                repository.to_string_lossy().into_owned(),
                repository.to_string_lossy().into_owned(),
                "--bind".to_owned(),
                writable_cache.to_string_lossy().into_owned(),
                writable_cache.to_string_lossy().into_owned(),
                "--chdir".to_owned(),
                workspace.to_string_lossy().into_owned(),
                executable.to_string_lossy().into_owned(),
            ]);
            arguments.extend(server_arguments(adapter, &workspace, &writable_cache));
            return Ok(Self {
                program: bwrap,
                arguments,
                workspace,
                writable_cache,
                sandboxed: true,
            });
        }
        if policy != LaunchPolicy::AllowUnsandboxed {
            return Err(LspError::SandboxRequired);
        }
        Ok(Self {
            program: executable,
            arguments: server_arguments(adapter, &workspace, &writable_cache),
            workspace,
            writable_cache,
            sandboxed: false,
        })
    }
}

fn sandbox_boundary_verified(sandbox: &Path) -> bool {
    let Some(true_program) = find_executable("true").and_then(|path| path.canonicalize().ok())
    else {
        return false;
    };
    let mut command = std::process::Command::new(sandbox);
    command
        .args([
            "--die-with-parent",
            "--new-session",
            "--unshare-all",
            "--clearenv",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for system_path in ["/usr", "/bin", "/lib", "/lib64"] {
        if Path::new(system_path).exists() {
            command.args(["--ro-bind", system_path, system_path]);
        }
    }
    command
        .args(["--proc", "/proc", "--dev", "/dev", "--"])
        .arg(true_program)
        .status()
        .is_ok_and(|status| status.success())
}

impl LspClient {
    pub async fn launch(
        launch: ManagedLaunch,
        adapter: &dyn LanguageAdapter,
    ) -> Result<Self, LspError> {
        let runtime_path = sanitized_runtime_path(adapter, &launch.workspace);
        let client_process_id = if launch.sandboxed {
            Value::Null
        } else {
            json!(std::process::id())
        };
        let mut command = Command::new(&launch.program);
        command
            .args(&launch.arguments)
            .current_dir(&launch.workspace)
            .env_clear()
            .env("PATH", runtime_path)
            .env("HOME", &launch.writable_cache)
            .env("TMPDIR", "/tmp")
            .env("LANG", "C.UTF-8")
            .env("LC_ALL", "C.UTF-8")
            .env("ARCHPILOT_LSP_CACHE", &launch.writable_cache)
            .env(
                "CARGO_TARGET_DIR",
                launch.writable_cache.join("cargo-target"),
            )
            .env("GOCACHE", launch.writable_cache.join("go-build"))
            .env("DOTNET_CLI_HOME", launch.writable_cache.join("dotnet-home"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .map_err(|error| LspError::Process(redact(&error.to_string(), &launch.workspace)))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| LspError::Process("stdin was not captured".to_owned()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| LspError::Process("stdout was not captured".to_owned()))?;
        let stderr_pipe = child
            .stderr
            .take()
            .ok_or_else(|| LspError::Process("stderr was not captured".to_owned()))?;
        let pending = Pending::default();
        let closed = Arc::new(AtomicBool::new(false));
        let diagnostics = Arc::new(Mutex::new(BTreeMap::new()));
        let diagnostic_generation = Arc::new(AtomicU64::new(0));
        let readiness = Arc::new(ReadinessState::default());
        let shared_stdin: Arc<Mutex<RpcWriter>> = Arc::new(Mutex::new(Box::pin(stdin)));
        let reader_task = tokio::spawn(reader_loop(
            stdout,
            Arc::clone(&shared_stdin),
            Arc::clone(&pending),
            Arc::clone(&diagnostics),
            Arc::clone(&diagnostic_generation),
            Arc::clone(&readiness),
            Arc::clone(&closed),
        ));
        let stderr = Arc::new(Mutex::new(String::new()));
        let stderr_task = tokio::spawn(capture_stderr(
            stderr_pipe,
            Arc::clone(&stderr),
            launch.workspace.clone(),
        ));
        let mut client = Self {
            child: Some(Arc::new(Mutex::new(child))),
            stdin: shared_stdin,
            next_id: AtomicU64::new(1),
            closed,
            pending,
            diagnostics,
            diagnostic_generation,
            pull_diagnostic_provider: false,
            readiness,
            stderr,
            request_timeout: adapter.request_timeout(),
            shutdown_timeout: adapter.shutdown_timeout(),
            reader_task,
            stderr_task,
        };
        let root_uri = path_uri(&launch.workspace)?;
        let initialize = json!({
            "processId": client_process_id,
            "rootUri": root_uri,
            "rootPath": launch.workspace,
            "workspaceFolders": [{"uri": root_uri, "name": launch.workspace.file_name().unwrap_or_default().to_string_lossy()}],
            "capabilities": {
                "textDocument": {
                    "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
                    "definition": {}, "references": {}, "implementation": {},
                    "callHierarchy": {}, "typeHierarchy": {},
                    "publishDiagnostics": {"relatedInformation": true, "tagSupport": {"valueSet": [1, 2]}},
                    "diagnostic": {"dynamicRegistration": false, "relatedDocumentSupport": false}
                },
                "workspace": {"configuration": true},
                "window": {"workDoneProgress": true},
                "general": {"positionEncodings": ["utf-16"]},
                "experimental": {"serverStatusNotification": true}
            },
            "initializationOptions": adapter.initialization_options(&launch.workspace)
        });
        let initialize_result = timeout(
            adapter.startup_timeout(),
            client.request_with_timeout("initialize", initialize, adapter.startup_timeout(), None),
        )
        .await
        .map_err(|_| LspError::Timeout {
            method: "initialize".to_owned(),
            seconds: adapter.startup_timeout().as_secs(),
        })??;
        client.pull_diagnostic_provider = initialize_result
            .pointer("/capabilities/diagnosticProvider")
            .is_some_and(|provider| provider.as_bool().unwrap_or_else(|| provider.is_object()));
        client.notify("initialized", json!({})).await?;
        if let Some(settings) = adapter.workspace_settings() {
            client
                .notify(
                    "workspace/didChangeConfiguration",
                    json!({"settings": settings}),
                )
                .await?;
        }
        if matches!(
            adapter.readiness(),
            Readiness::ServerSignal | Readiness::ServerSignalAndProbe
        ) {
            client.wait_for_ready(adapter.startup_timeout()).await?;
        }
        Ok(client)
    }

    async fn wait_for_ready(&self, wait: Duration) -> Result<(), LspError> {
        wait_for_readiness(&self.readiness, wait).await
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, LspError> {
        self.request_with_timeout(method, params, self.request_timeout, None)
            .await
    }

    pub async fn request_cancellable(
        &self,
        method: &str,
        params: Value,
        cancellation: &CancellationToken,
    ) -> Result<Value, LspError> {
        self.request_with_timeout(method, params, self.request_timeout, Some(cancellation))
            .await
    }

    async fn request_with_timeout(
        &self,
        method: &str,
        params: Value,
        duration: Duration,
        cancellation: Option<&CancellationToken>,
    ) -> Result<Value, LspError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if self.closed.load(Ordering::Acquire) {
            return Err(LspError::Process(
                "language server transport is closed".to_owned(),
            ));
        }
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().await.insert(id, sender);
        if let Err(error) = write_message(
            &mut *self.stdin.lock().await,
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        )
        .await
        {
            self.pending.lock().await.remove(&id);
            return Err(error);
        }
        let receive = async {
            receiver.await.map_err(|_| {
                LspError::Process("language server response channel closed".to_owned())
            })?
        };
        let result = if let Some(token) = cancellation {
            tokio::select! {
                value = timeout(duration, receive) => value,
                () = token.cancelled() => {
                    self.pending.lock().await.remove(&id);
                    self.notify("$/cancelRequest", json!({"id": id})).await?;
                    return Err(LspError::Cancelled(method.to_owned()));
                }
            }
        } else {
            timeout(duration, receive).await
        };
        match result {
            Ok(result) => result,
            Err(_) => {
                self.pending.lock().await.remove(&id);
                self.notify("$/cancelRequest", json!({"id": id})).await?;
                Err(LspError::Timeout {
                    method: method.to_owned(),
                    seconds: duration.as_secs(),
                })
            }
        }
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<(), LspError> {
        write_message(
            &mut *self.stdin.lock().await,
            &json!({"jsonrpc": "2.0", "method": method, "params": params}),
        )
        .await
    }

    pub async fn did_open(
        &self,
        path: &Path,
        language_id: &str,
        text: &str,
    ) -> Result<(), LspError> {
        self.notify(
            "textDocument/didOpen",
            json!({"textDocument": {
                "uri": path_uri(path)?, "languageId": language_id, "version": 1, "text": text
            }}),
        )
        .await
    }

    pub async fn did_close(&self, path: &Path) -> Result<(), LspError> {
        self.notify(
            "textDocument/didClose",
            json!({"textDocument": {"uri": path_uri(path)?}}),
        )
        .await
    }

    pub async fn document_symbols(&self, path: &Path) -> Result<Vec<Value>, LspError> {
        value_list(
            self.request(
                "textDocument/documentSymbol",
                json!({"textDocument": {"uri": path_uri(path)?}}),
            )
            .await?,
        )
    }

    pub async fn definition(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Value>, LspError> {
        value_list(
            self.request(
                "textDocument/definition",
                position_params(path, line, character)?,
            )
            .await?,
        )
    }

    pub async fn references(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Value>, LspError> {
        let mut params = position_params(path, line, character)?;
        params["context"] = json!({"includeDeclaration": true});
        value_list(self.request("textDocument/references", params).await?)
    }

    pub async fn implementations(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Value>, LspError> {
        value_list(
            self.request(
                "textDocument/implementation",
                position_params(path, line, character)?,
            )
            .await?,
        )
    }

    pub async fn prepare_call_hierarchy(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Value>, LspError> {
        value_list(
            self.request(
                "textDocument/prepareCallHierarchy",
                position_params(path, line, character)?,
            )
            .await?,
        )
    }

    pub async fn incoming_calls(&self, item: Value) -> Result<Vec<Value>, LspError> {
        value_list(
            self.request("callHierarchy/incomingCalls", json!({"item": item}))
                .await?,
        )
    }

    pub async fn outgoing_calls(&self, item: Value) -> Result<Vec<Value>, LspError> {
        value_list(
            self.request("callHierarchy/outgoingCalls", json!({"item": item}))
                .await?,
        )
    }

    pub async fn prepare_type_hierarchy(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Value>, LspError> {
        value_list(
            self.request(
                "textDocument/prepareTypeHierarchy",
                position_params(path, line, character)?,
            )
            .await?,
        )
    }

    pub async fn type_hierarchy_supertypes(&self, item: Value) -> Result<Vec<Value>, LspError> {
        value_list(
            self.request("typeHierarchy/supertypes", json!({"item": item}))
                .await?,
        )
    }

    pub async fn type_hierarchy_subtypes(&self, item: Value) -> Result<Vec<Value>, LspError> {
        value_list(
            self.request("typeHierarchy/subtypes", json!({"item": item}))
                .await?,
        )
    }

    pub async fn diagnostics(&self) -> BTreeMap<String, Vec<LspDiagnostic>> {
        self.diagnostics.lock().await.clone()
    }

    #[must_use]
    pub fn supports_pull_diagnostics(&self) -> bool {
        self.pull_diagnostic_provider
    }

    pub async fn pull_diagnostics(&self, path: &Path) -> Result<Vec<LspDiagnostic>, LspError> {
        let uri = path_uri(path)?;
        let response = self
            .request(
                "textDocument/diagnostic",
                json!({"textDocument": {"uri": uri}}),
            )
            .await?;
        if response.get("kind").and_then(Value::as_str) == Some("unchanged") {
            return Ok(self
                .diagnostics
                .lock()
                .await
                .get(&uri)
                .cloned()
                .unwrap_or_default());
        }
        let entries = parse_diagnostic_items(
            &uri,
            response
                .get("items")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default(),
        );
        self.diagnostics.lock().await.insert(uri, entries.clone());
        self.diagnostic_generation.fetch_add(1, Ordering::Release);
        Ok(entries)
    }

    pub async fn wait_for_diagnostics_quiescence(&self, idle: Duration, maximum: Duration) {
        let deadline = tokio::time::Instant::now() + maximum;
        let mut generation = self.diagnostic_generation.load(Ordering::Acquire);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return;
            }
            tokio::time::sleep(idle.min(remaining)).await;
            let current = self.diagnostic_generation.load(Ordering::Acquire);
            if current == generation {
                return;
            }
            generation = current;
        }
    }

    pub async fn stderr(&self) -> String {
        self.stderr.lock().await.clone()
    }

    pub async fn shutdown(&self) -> Result<(), LspError> {
        let _ = self
            .request_with_timeout("shutdown", Value::Null, self.shutdown_timeout, None)
            .await;
        let _ = self.notify("exit", Value::Null).await;
        let Some(child) = &self.child else {
            return Ok(());
        };
        let mut child = child.lock().await;
        match timeout(self.shutdown_timeout, child.wait()).await {
            Ok(result) => {
                result?;
            }
            Err(_) => {
                child.kill().await?;
            }
        }
        Ok(())
    }
}

fn sanitized_runtime_path(adapter: &dyn LanguageAdapter, workspace: &Path) -> std::ffi::OsString {
    let mut paths = if adapter.language() == Language::Rust {
        rust_toolchain_roots(workspace)
            .into_iter()
            .map(|root| root.join("bin"))
            .filter(|path| path.is_dir())
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    paths.extend(
        ["/usr/bin", "/bin"]
            .into_iter()
            .map(PathBuf::from)
            .filter(|path| path.is_dir()),
    );
    if let Some(runtime_parent) = lsp_tools()
        .iter()
        .find(|tool| tool.executable == adapter.executable())
        .and_then(|tool| tool.required_runtime)
        .and_then(find_executable)
        .and_then(|runtime| runtime.canonicalize().ok())
        .and_then(|runtime| runtime.parent().map(Path::to_path_buf))
    {
        paths.push(runtime_parent);
    }
    if adapter.language() == Language::Go
        && let Some(go_bin) = go_runtime_root().map(|root| root.join("bin"))
        && go_bin.is_dir()
    {
        paths.push(go_bin);
    }
    let mut unique = Vec::new();
    for path in paths {
        if !unique.contains(&path) {
            unique.push(path);
        }
    }
    env::join_paths(unique).unwrap_or_else(|_| std::ffi::OsString::from("/usr/bin:/bin"))
}

fn go_runtime_root() -> Option<PathBuf> {
    let executable = find_executable("go")?.canonicalize().ok()?;
    let root = executable.parent()?.parent()?.to_path_buf();
    (root.join("bin").is_dir() && (root.join("src").is_dir() || root.join("pkg").is_dir()))
        .then_some(root)
}

fn rust_toolchain_roots(workspace: &Path) -> Vec<PathBuf> {
    let Some(home) = rustup_home() else {
        return Vec::new();
    };
    let toolchains = home.join("toolchains");
    let Ok(entries) = std::fs::read_dir(toolchains) else {
        return Vec::new();
    };
    let mut roots = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.path().canonicalize().ok())
        .filter(|path| path.join("bin/rustc").is_file())
        .collect::<Vec<_>>();
    roots.sort();
    if let Some(requested) = requested_rust_toolchain(workspace, &home)
        && let Some(index) = roots.iter().position(|root| {
            root.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name == requested || name.starts_with(&format!("{requested}-")))
        })
    {
        roots.swap(0, index);
    }
    roots
}

fn rustup_home() -> Option<PathBuf> {
    if let Some(home) = env::var_os("RUSTUP_HOME").map(PathBuf::from)
        && home.is_dir()
    {
        return home.canonicalize().ok();
    }
    let rustc = find_executable("rustc")?;
    let cargo_home = rustc.parent()?.parent()?;
    let user_home = cargo_home.parent()?;
    let inferred = user_home.join(".rustup");
    inferred
        .is_dir()
        .then(|| inferred.canonicalize().ok())
        .flatten()
}

fn requested_rust_toolchain(workspace: &Path, rustup_home: &Path) -> Option<String> {
    if let Some(toolchain) = env::var_os("RUSTUP_TOOLCHAIN")
        .and_then(|value| value.into_string().ok())
        .filter(|value| !value.trim().is_empty())
    {
        return Some(toolchain);
    }
    if let Some(toolchain) = rust_toolchain_file(workspace) {
        return Some(toolchain);
    }
    std::fs::read_to_string(rustup_home.join("settings.toml"))
        .ok()
        .and_then(|contents| toml::from_str::<toml::Value>(&contents).ok())
        .and_then(|value| {
            value
                .get("default_toolchain")
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
        })
}

fn rust_toolchain_file(workspace: &Path) -> Option<String> {
    let mut current = Some(workspace);
    while let Some(directory) = current {
        let toml_path = directory.join("rust-toolchain.toml");
        if let Ok(contents) = std::fs::read_to_string(toml_path)
            && let Ok(value) = toml::from_str::<toml::Value>(&contents)
            && let Some(channel) = value
                .get("toolchain")
                .and_then(|toolchain| toolchain.get("channel"))
                .and_then(toml::Value::as_str)
        {
            return Some(channel.to_owned());
        }
        let plain_path = directory.join("rust-toolchain");
        if let Ok(contents) = std::fs::read_to_string(plain_path)
            && let Some(toolchain) = contents.split_whitespace().next()
        {
            return Some(toolchain.to_owned());
        }
        current = directory.parent();
    }
    None
}

fn server_arguments(
    adapter: &dyn LanguageAdapter,
    workspace: &Path,
    writable_cache: &Path,
) -> Vec<String> {
    let mut arguments = adapter.arguments(workspace);
    if adapter.language() == Language::Java {
        arguments.extend([
            "-data".to_owned(),
            writable_cache.join("jdtls-workspace").display().to_string(),
        ]);
    }
    arguments
}

impl Drop for LspClient {
    fn drop(&mut self) {
        self.reader_task.abort();
        self.stderr_task.abort();
    }
}

async fn reader_loop<R>(
    stdout: R,
    stdin: Arc<Mutex<RpcWriter>>,
    pending: Pending,
    diagnostics: Arc<Mutex<BTreeMap<String, Vec<LspDiagnostic>>>>,
    diagnostic_generation: Arc<AtomicU64>,
    readiness: Arc<ReadinessState>,
    closed: Arc<AtomicBool>,
) where
    R: AsyncRead + Unpin + Send + 'static,
{
    let mut reader = BufReader::new(stdout);
    loop {
        let message = match read_message(&mut reader).await {
            Ok(Some(message)) => message,
            Ok(None) => {
                closed.store(true, Ordering::Release);
                fail_pending(&pending, "language server exited").await;
                return;
            }
            Err(error) => {
                closed.store(true, Ordering::Release);
                fail_pending(&pending, &error.to_string()).await;
                return;
            }
        };
        if let Some(method) = message.get("method").and_then(Value::as_str) {
            if let Some(id) = message.get("id").cloned() {
                let result = match method {
                    "workspace/configuration" => {
                        let count = message
                            .pointer("/params/items")
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len);
                        Value::Array((0..count).map(|_| json!({})).collect())
                    }
                    "workspace/applyEdit" => json!({
                        "applied": false,
                        "failureReason": "ArchPilot analysis is read-only"
                    }),
                    _ => Value::Null,
                };
                let _ = write_message(
                    &mut *stdin.lock().await,
                    &json!({"jsonrpc": "2.0", "id": id, "result": result}),
                )
                .await;
            } else if method == "textDocument/publishDiagnostics" {
                collect_diagnostics(&diagnostics, &diagnostic_generation, &message).await;
            } else {
                collect_readiness(&readiness, method, &message).await;
            }
            continue;
        }
        let Some(id) = message.get("id").and_then(Value::as_u64) else {
            continue;
        };
        if let Some(sender) = pending.lock().await.remove(&id) {
            let result = message.get("error").map_or_else(
                || Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                |error| {
                    Err(LspError::Response {
                        method: format!("request {id}"),
                        error: error.clone(),
                    })
                },
            );
            let _ = sender.send(result);
        }
    }
}

async fn collect_readiness(state: &ReadinessState, method: &str, message: &Value) {
    let params = message.get("params").unwrap_or(&Value::Null);
    let mut ready = false;
    match method {
        "language/status" => {
            let kind = params
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let detail = params
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default();
            ready = kind == "ServiceReady" || (kind == "ProjectStatus" && detail == "OK");
        }
        "experimental/serverStatus" => {
            ready = params
                .get("quiescent")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        }
        "indexingStarted" => {
            state.ready.store(false, Ordering::Release);
        }
        "indexingEnded" => ready = true,
        "window/logMessage" => {
            ready = params
                .get("message")
                .and_then(Value::as_str)
                .is_some_and(|message| message.contains("Finished loading solution"));
        }
        "$/progress" => {
            let token = params
                .get("token")
                .map(Value::to_string)
                .unwrap_or_default();
            let value = params.get("value").unwrap_or(&Value::Null);
            match value.get("kind").and_then(Value::as_str) {
                Some("begin") => {
                    if let Some(title) = value.get("title").and_then(Value::as_str) {
                        state
                            .progress_titles
                            .lock()
                            .await
                            .insert(token, title.to_owned());
                    }
                }
                Some("end") => {
                    let title = state
                        .progress_titles
                        .lock()
                        .await
                        .remove(&token)
                        .unwrap_or_default();
                    let detail = value
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    ready = title == "Setting up workspace"
                        || title.to_ascii_lowercase().contains("indexing")
                        || detail.contains("project file(s) loaded");
                }
                _ => {}
            }
        }
        _ => {}
    }
    if ready {
        state.ready.store(true, Ordering::Release);
        state.notify.notify_waiters();
    }
}

async fn wait_for_readiness(state: &ReadinessState, wait: Duration) -> Result<(), LspError> {
    if state.ready.load(Ordering::Acquire) {
        return Ok(());
    }
    let notified = state.notify.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    if state.ready.load(Ordering::Acquire) {
        return Ok(());
    }
    timeout(wait, notified)
        .await
        .map_err(|_| LspError::Timeout {
            method: "workspace readiness".to_owned(),
            seconds: wait.as_secs(),
        })?;
    Ok(())
}

async fn collect_diagnostics(
    diagnostics: &Arc<Mutex<BTreeMap<String, Vec<LspDiagnostic>>>>,
    generation: &AtomicU64,
    message: &Value,
) {
    let uri = message
        .pointer("/params/uri")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if uri.is_empty() {
        return;
    }
    let entries = parse_diagnostic_items(
        &uri,
        message
            .pointer("/params/diagnostics")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default(),
    );
    diagnostics.lock().await.insert(uri, entries);
    generation.fetch_add(1, Ordering::Release);
}

fn parse_diagnostic_items(uri: &str, items: &[Value]) -> Vec<LspDiagnostic> {
    items
        .iter()
        .map(|item| LspDiagnostic {
            uri: uri.to_owned(),
            range: item.get("range").cloned().unwrap_or(Value::Null),
            severity: item
                .get("severity")
                .and_then(Value::as_u64)
                .map(|v| v as u32),
            code: item.get("code").cloned(),
            source: item
                .get("source")
                .and_then(Value::as_str)
                .map(str::to_owned),
            message: item
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            tags: item
                .get("tags")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_u64)
                .map(|v| v as u32)
                .collect(),
        })
        .collect()
}

async fn fail_pending(pending: &Pending, message: &str) {
    for (_, sender) in pending.lock().await.drain() {
        let _ = sender.send(Err(LspError::Process(message.to_owned())));
    }
}

async fn capture_stderr(
    stderr: tokio::process::ChildStderr,
    destination: Arc<Mutex<String>>,
    workspace: PathBuf,
) {
    let mut reader = BufReader::new(stderr);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                let clean = redact(&line, &workspace);
                let mut output = destination.lock().await;
                output.push_str(&clean);
                if output.len() > MAX_STDERR_BYTES {
                    let mut split = output.len() - MAX_STDERR_BYTES;
                    while split < output.len() && !output.is_char_boundary(split) {
                        split += 1;
                    }
                    output.drain(..split);
                }
            }
        }
    }
}

async fn read_message<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Option<Value>, LspError> {
    let mut content_length = None;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).await? == 0 {
            return Ok(None);
        }
        if header == "\r\n" || header == "\n" {
            break;
        }
        let Some((name, value)) = header.split_once(':') else {
            return Err(LspError::Protocol("invalid header".to_owned()));
        };
        if name.eq_ignore_ascii_case("content-length") {
            content_length = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| LspError::Protocol("invalid Content-Length".to_owned()))?,
            );
        }
    }
    let length =
        content_length.ok_or_else(|| LspError::Protocol("missing Content-Length".to_owned()))?;
    if length > MAX_MESSAGE_BYTES {
        return Err(LspError::Protocol(format!(
            "message exceeds {MAX_MESSAGE_BYTES} bytes"
        )));
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).await?;
    Ok(Some(serde_json::from_slice(&body)?))
}

async fn write_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &Value,
) -> Result<(), LspError> {
    let body = serde_json::to_vec(message)?;
    writer
        .write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
        .await?;
    writer.write_all(&body).await?;
    writer.flush().await?;
    Ok(())
}

fn position_params(path: &Path, line: u32, character: u32) -> Result<Value, LspError> {
    let source = std::fs::read_to_string(path)?;
    let source_line = source.lines().nth(line as usize).unwrap_or_default();
    let byte_column = (character as usize).min(source_line.len());
    let byte_column = (0..=byte_column)
        .rev()
        .find(|column| source_line.is_char_boundary(*column))
        .unwrap_or_default();
    let utf16_character = source_line[..byte_column].encode_utf16().count();
    Ok(json!({
        "textDocument": {"uri": path_uri(path)?},
        "position": {"line": line, "character": utf16_character}
    }))
}

fn value_list(value: Value) -> Result<Vec<Value>, LspError> {
    match value {
        Value::Array(values) => Ok(values),
        Value::Object(_) => Ok(vec![value]),
        Value::Null => Ok(Vec::new()),
        other => Err(LspError::Protocol(format!(
            "expected array, object, or null; received {other}"
        ))),
    }
}

fn path_uri(path: &Path) -> Result<String, LspError> {
    let path = path.canonicalize()?;
    Url::from_file_path(&path)
        .map(String::from)
        .map_err(|()| LspError::Protocol(format!("cannot convert path to URI: {}", path.display())))
}

fn redact(message: &str, workspace: &Path) -> String {
    let mut redacted = message.replace(&workspace.to_string_lossy().to_string(), "<repository>");
    if let Some(home) = dirs::home_dir() {
        redacted = redacted.replace(&home.to_string_lossy().to_string(), "<home>");
    }
    for (name, value) in env::vars() {
        let name = name.to_ascii_uppercase();
        if value.len() >= 8
            && ["KEY", "TOKEN", "SECRET", "PASSWORD"]
                .iter()
                .any(|marker| name.contains(marker))
        {
            redacted = redacted.replace(&value, "<redacted>");
        }
    }
    redacted
}

/// Pinned compatibility manifest. Installation remains a separate, explicit,
/// consent-gated operation; analysis only launches executables from this list.
#[must_use]
pub fn lsp_tools() -> &'static [LspTool] {
    &[
        LspTool {
            id: "pyright",
            language: Language::Python,
            executable: "pyright-langserver",
            version: "1.1.408",
            version_probe: VersionProbe::DashVersion,
            license: "MIT",
            required_runtime: Some("node"),
            runtime_version: Some("22.17.1"),
            source_url: "https://registry.npmjs.org/pyright/-/pyright-1.1.408.tgz",
            sha256: "16f73d4281d00ddbd549d5dbe574d0f2cf0aec34f276f91bd6ae63fe1001473e",
        },
        LspTool {
            id: "typescript-language-server",
            language: Language::TypeScript,
            executable: "typescript-language-server",
            version: "4.3.4",
            version_probe: VersionProbe::DashVersion,
            license: "MIT",
            required_runtime: Some("node"),
            runtime_version: Some("22.17.1"),
            source_url: "https://registry.npmjs.org/typescript-language-server/-/typescript-language-server-4.3.4.tgz",
            sha256: "9a8aef1dd532f9b4b38087b002b949d9e761ab31fe1dc2f0bfe43ac223150385",
        },
        LspTool {
            id: "gopls",
            language: Language::Go,
            executable: "gopls",
            version: "0.20.0",
            version_probe: VersionProbe::VersionSubcommand,
            license: "BSD-3-Clause",
            required_runtime: None,
            runtime_version: None,
            source_url: "https://proxy.golang.org/golang.org/x/tools/gopls/@v/v0.20.0.zip",
            sha256: "ebaeab7ce9e90b2f50bd15688843f6f6392897532cdc4826b34a5454d0153357",
        },
        LspTool {
            id: "jdtls",
            language: Language::Java,
            executable: "jdtls",
            version: "1.57.0",
            version_probe: VersionProbe::DashVersion,
            license: "EPL-2.0",
            required_runtime: Some("java"),
            runtime_version: Some("21.0.8"),
            source_url: "https://download.eclipse.org/jdtls/milestones/1.57.0/jdt-language-server-1.57.0-202602261110.tar.gz",
            sha256: "f7ffa93fe1bbbea95dac13dd97cdcd25c582d6e56db67258da0dcceb2302601e",
        },
        LspTool {
            id: "intelephense",
            language: Language::Php,
            executable: "intelephense",
            version: "1.16.3",
            version_probe: VersionProbe::DashVersion,
            license: "proprietary-free-tier",
            required_runtime: Some("node"),
            runtime_version: Some("22.17.1"),
            source_url: "https://registry.npmjs.org/intelephense/-/intelephense-1.16.3.tgz",
            sha256: "4698b3043b17f3c3af50c3f4d140127d395e2d461a2bd27a13484b16938c5717",
        },
        LspTool {
            id: "rust-analyzer",
            language: Language::Rust,
            executable: "rust-analyzer",
            version: "2026-07-20",
            version_probe: VersionProbe::DashVersion,
            license: "MIT OR Apache-2.0",
            required_runtime: None,
            runtime_version: None,
            source_url: "https://github.com/rust-lang/rust-analyzer/releases/download/2026-07-20/rust-analyzer-x86_64-unknown-linux-gnu.gz",
            sha256: "d12f8e6df9b6d84373e80cddb67d183587a52323878e87f4fb6df91814c23d80",
        },
        LspTool {
            id: "csharp-ls",
            language: Language::CSharp,
            executable: "csharp-ls",
            version: "0.21.0",
            version_probe: VersionProbe::DashVersion,
            license: "MIT",
            required_runtime: Some("dotnet"),
            runtime_version: Some("10.0.0"),
            source_url: "https://api.nuget.org/v3-flatcontainer/csharp-ls/0.21.0/csharp-ls.0.21.0.nupkg",
            sha256: "5c5cd327b51668540498599d63fcd8e338ca65a28af5a52ae196edde1fb5f5b8",
        },
    ]
}

fn find_executable(name: &str) -> Option<PathBuf> {
    if name.contains(std::path::MAIN_SEPARATOR) {
        return is_executable(Path::new(name)).then(|| PathBuf::from(name));
    }
    let owned = || {
        let data = dirs::data_dir()?;
        lsp_tools()
            .iter()
            .filter(|tool| tool.executable == name)
            .map(|tool| {
                data.join("archpilot/lsp")
                    .join(tool.id)
                    .join(tool.version)
                    .join(tool.executable)
            })
            .find(|candidate| is_executable(candidate))
    };
    owned().or_else(|| {
        env::var_os("PATH").and_then(|paths| {
            env::split_paths(&paths)
                .map(|directory| directory.join(name))
                .find(|candidate| is_executable(candidate))
        })
    })
}

fn is_owned_pinned_executable(tool: &LspTool, executable: &Path) -> bool {
    let Some(data) = dirs::data_dir() else {
        return false;
    };
    let expected = data
        .join("archpilot/lsp")
        .join(tool.id)
        .join(tool.version)
        .join(tool.executable);
    executable.canonicalize().ok() == expected.canonicalize().ok()
        && owned_install_receipt_valid(tool, executable)
}

fn owned_install_receipt_valid(tool: &LspTool, executable: &Path) -> bool {
    let Some(directory) = executable.parent() else {
        return false;
    };
    let Ok(receipt) = std::fs::read(directory.join(".archpilot-install.json")) else {
        return false;
    };
    let Ok(receipt) = serde_json::from_slice::<OwnedInstallReceipt>(&receipt) else {
        return false;
    };
    if receipt.tool_id != tool.id
        || receipt.version != tool.version
        || receipt.source_sha256 != tool.sha256
    {
        return false;
    }
    std::fs::read(executable)
        .ok()
        .map(|bytes| format!("{:x}", Sha256::digest(bytes)) == receipt.executable_sha256)
        .unwrap_or(false)
}

fn reports_pinned_version(tool: &LspTool, executable: &Path, sandbox: Option<&Path>) -> bool {
    version_output(executable, tool.version_probe.arguments(), sandbox)
        .ok()
        .filter(|output| output.status.success())
        .map(|output| {
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&output.stderr));
            text.contains(tool.version)
        })
        .unwrap_or(false)
}

fn reports_pinned_runtime(runtime: &str, expected: &str, sandbox: Option<&Path>) -> bool {
    find_executable(runtime)
        .and_then(|executable| version_output(&executable, &["--version"], sandbox).ok())
        .filter(|output| output.status.success())
        .map(|output| {
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&output.stderr));
            text.contains(expected)
        })
        .unwrap_or(false)
}

fn version_output(
    executable: &Path,
    arguments: &[&str],
    sandbox: Option<&Path>,
) -> std::io::Result<std::process::Output> {
    let Some(sandbox) = sandbox else {
        return std::process::Command::new(executable)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .args(arguments)
            .output();
    };
    let executable = executable.canonicalize()?;
    let mut command = std::process::Command::new(sandbox);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .args([
            "--die-with-parent",
            "--new-session",
            "--unshare-all",
            "--tmpfs",
            "/tmp",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
        ]);
    for system_path in ["/usr", "/bin", "/lib", "/lib64"] {
        if Path::new(system_path).exists() {
            command.args(["--ro-bind", system_path, system_path]);
        }
    }
    if !["/usr", "/bin", "/lib", "/lib64"]
        .iter()
        .any(|root| executable.starts_with(root))
    {
        for path in sandbox_roots_for_executable(&executable) {
            command.arg("--ro-bind").arg(&path).arg(&path);
        }
    }
    command.arg("--").arg(executable).args(arguments).output()
}

fn sandbox_roots_for_executable(executable: &Path) -> Vec<PathBuf> {
    // npm-installed language-server entry points import packages by walking up to
    // their node_modules directory. Binding only `.../package/lib` makes the
    // executable visible but breaks those imports inside the sandbox.
    if let Some(node_modules) = executable
        .ancestors()
        .find(|path| path.file_name().is_some_and(|name| name == "node_modules"))
    {
        return vec![node_modules.to_path_buf()];
    }
    executable
        .parent()
        .map(|parent| vec![parent.to_path_buf()])
        .unwrap_or_default()
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{DuplexStream, duplex, split};

    fn test_client(stream: DuplexStream, request_timeout: Duration) -> LspClient {
        let (reader, writer) = split(stream);
        let pending = Pending::default();
        let diagnostics = Arc::new(Mutex::new(BTreeMap::new()));
        let diagnostic_generation = Arc::new(AtomicU64::new(0));
        let readiness = Arc::new(ReadinessState::default());
        let closed = Arc::new(AtomicBool::new(false));
        let stdin: Arc<Mutex<RpcWriter>> = Arc::new(Mutex::new(Box::pin(writer)));
        let reader_task = tokio::spawn(reader_loop(
            reader,
            Arc::clone(&stdin),
            Arc::clone(&pending),
            Arc::clone(&diagnostics),
            Arc::clone(&diagnostic_generation),
            Arc::clone(&readiness),
            Arc::clone(&closed),
        ));
        LspClient {
            child: None,
            stdin,
            next_id: AtomicU64::new(1),
            closed,
            pending,
            diagnostics,
            diagnostic_generation,
            pull_diagnostic_provider: false,
            readiness,
            stderr: Arc::new(Mutex::new(String::new())),
            request_timeout,
            shutdown_timeout: Duration::from_secs(5),
            reader_task,
            stderr_task: tokio::spawn(async {}),
        }
    }

    #[test]
    fn rust_toolchain_selection_is_resolved_from_files_without_process_probes() {
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(
            workspace.path().join("rust-toolchain.toml"),
            "[toolchain]\nchannel = \"fixture-stable\"\n",
        )
        .unwrap();
        assert_eq!(
            rust_toolchain_file(workspace.path()).as_deref(),
            Some("fixture-stable")
        );
    }

    #[test]
    fn manifest_covers_semantic_languages() {
        assert_eq!(lsp_tools().len(), 7);
        assert!(lsp_tools().iter().all(|tool| {
            !tool.version.is_empty()
                && !tool.license.is_empty()
                && tool.source_url.starts_with("https://")
                && tool.sha256.len() == 64
                && tool.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
                && tool.required_runtime.is_some() == tool.runtime_version.is_some()
        }));
        assert_eq!(
            lsp_tools()
                .iter()
                .find(|tool| tool.id == "gopls")
                .unwrap()
                .version_probe,
            VersionProbe::VersionSubcommand
        );
    }

    #[test]
    fn stderr_redaction_hides_repository_and_home_paths() {
        let repository = Path::new("/tmp/private-repository");
        let home = dirs::home_dir().unwrap();
        let message = format!(
            "failed at {}/src/lib.rs using {}/.cargo",
            repository.display(),
            home.display()
        );
        let redacted = redact(&message, repository);
        assert!(!redacted.contains(&repository.to_string_lossy().to_string()));
        assert!(!redacted.contains(&home.to_string_lossy().to_string()));
        assert!(redacted.contains("<repository>/src/lib.rs"));
        assert!(redacted.contains("<home>/.cargo"));
    }

    #[test]
    fn request_positions_convert_utf8_byte_columns_to_utf16_units() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("unicode.rs");
        std::fs::write(&source, "😀écall()\n").unwrap();
        let params = position_params(&source, 0, 6).unwrap();
        assert_eq!(params["position"]["character"], 3);
    }

    #[tokio::test]
    async fn owned_installer_requires_consent_and_rejects_unsupported_tools_before_download() {
        let directory = tempfile::tempdir().unwrap();
        let rust = lsp_tools()
            .iter()
            .find(|tool| tool.id == "rust-analyzer")
            .unwrap();
        assert!(matches!(
            install_lsp_tool(rust, directory.path(), false).await,
            Err(LspError::ConsentRequired)
        ));
        let python = lsp_tools()
            .iter()
            .find(|tool| tool.id == "pyright")
            .unwrap();
        assert!(matches!(
            install_lsp_tool(python, directory.path(), true).await,
            Err(LspError::UnsupportedInstaller(id)) if id == "pyright"
        ));
        assert!(
            std::fs::read_dir(directory.path())
                .unwrap()
                .next()
                .is_none()
        );
    }

    #[test]
    fn installer_stream_limit_rejects_chunked_overflow_before_appending() {
        let mut archive = vec![1, 2, 3, 4];
        assert!(append_archive_chunk_with_limit(&mut archive, &[5, 6], 6).is_ok());
        let before = archive.clone();
        assert!(matches!(
            append_archive_chunk_with_limit(&mut archive, &[7], 6),
            Err(LspError::Process(message)) if message.contains("128 MiB")
        ));
        assert_eq!(archive, before);
    }

    #[test]
    fn owned_installer_verifies_checksum_permissions_and_atomic_destination() {
        const ARCHIVE: &[u8] = &[
            0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x53, 0x56, 0xd4, 0x4f,
            0xca, 0xcc, 0xd3, 0x2f, 0xce, 0xe0, 0x4a, 0xad, 0xc8, 0x2c, 0x51, 0x30, 0xe0, 0x02,
            0x00, 0xe2, 0x86, 0x45, 0xc3, 0x11, 0x00, 0x00, 0x00,
        ];
        let tool = LspTool {
            id: "rust-analyzer",
            language: Language::Rust,
            executable: "rust-analyzer",
            version: "fixture",
            version_probe: VersionProbe::DashVersion,
            license: "MIT OR Apache-2.0",
            required_runtime: None,
            runtime_version: None,
            source_url: "https://example.invalid/rust-analyzer.gz",
            sha256: "3eda1190b2003952730749d3256800d011e5ba36af622b1e6e39b6a226b0b97e",
        };
        let directory = tempfile::tempdir().unwrap();
        let mut corrupted = ARCHIVE.to_vec();
        corrupted[10] ^= 1;
        assert!(matches!(
            install_lsp_archive(&tool, directory.path(), &corrupted),
            Err(LspError::Process(message)) if message.contains("checksum mismatch")
        ));
        assert!(!directory.path().join(tool.id).exists());

        let installed = install_lsp_archive(&tool, directory.path(), ARCHIVE).unwrap();
        assert_eq!(std::fs::read(&installed).unwrap(), b"#!/bin/sh\nexit 0\n");
        assert!(owned_install_receipt_valid(&tool, &installed));
        let receipt: OwnedInstallReceipt = serde_json::from_slice(
            &std::fs::read(installed.parent().unwrap().join(".archpilot-install.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(receipt.source_sha256, tool.sha256);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_ne!(
                std::fs::metadata(&installed).unwrap().permissions().mode() & 0o111,
                0
            );
        }
        assert!(matches!(
            install_lsp_archive(&tool, directory.path(), ARCHIVE),
            Err(LspError::Process(message)) if message.contains("refusing to overwrite")
        ));
        std::fs::write(&installed, b"tampered").unwrap();
        assert!(!owned_install_receipt_valid(&tool, &installed));
        assert!(
            std::fs::read_dir(directory.path().join(tool.id))
                .unwrap()
                .all(|entry| !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".install-"))
        );
    }

    #[tokio::test]
    async fn fragmented_frames_are_reassembled() {
        let (mut writer, reader) = duplex(128);
        let mut reader = BufReader::new(reader);
        let task = tokio::spawn(async move {
            let body = b"{\"jsonrpc\":\"2.0\",\"id\":1}";
            let frame = format!("Content-Length: {}\r\n\r\n", body.len());
            writer.write_all(b"Content-Len").await.unwrap();
            writer.write_all(&frame.as_bytes()[11..]).await.unwrap();
            writer.write_all(body).await.unwrap();
        });
        let value = read_message(&mut reader).await.unwrap().unwrap();
        task.await.unwrap();
        assert_eq!(value["id"], 1);
    }

    #[tokio::test]
    async fn language_and_progress_notifications_release_readiness_waiters() {
        for notification in [
            json!({
                "jsonrpc": "2.0",
                "method": "language/status",
                "params": {"type": "ProjectStatus", "message": "OK"}
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "$/progress",
                "params": {
                    "token": "workspace",
                    "value": {"kind": "end", "message": "project file(s) loaded"}
                }
            }),
        ] {
            let (client_stream, mut server) = duplex(1024);
            let client = test_client(client_stream, Duration::from_secs(1));
            write_message(&mut server, &notification).await.unwrap();
            client.wait_for_ready(Duration::from_secs(1)).await.unwrap();
        }
    }

    #[tokio::test]
    async fn malformed_and_oversized_frames_are_rejected() {
        let (mut writer, reader) = duplex(128);
        let mut reader = BufReader::new(reader);
        writer.write_all(b"Bad\r\n\r\n").await.unwrap();
        assert!(matches!(
            read_message(&mut reader).await,
            Err(LspError::Protocol(_))
        ));

        let (mut writer, reader) = duplex(128);
        let mut reader = BufReader::new(reader);
        writer
            .write_all(format!("Content-Length: {}\r\n\r\n", MAX_MESSAGE_BYTES + 1).as_bytes())
            .await
            .unwrap();
        assert!(matches!(
            read_message(&mut reader).await,
            Err(LspError::Protocol(_))
        ));
    }

    #[tokio::test]
    async fn framing_uses_utf8_byte_length() {
        let (mut client, server) = duplex(256);
        let mut server = BufReader::new(server);
        let write = tokio::spawn(async move {
            write_message(&mut client, &json!({"value": "Томск"}))
                .await
                .unwrap();
        });
        let value = read_message(&mut server).await.unwrap().unwrap();
        write.await.unwrap();
        assert_eq!(value["value"], "Томск");
    }

    #[tokio::test]
    async fn concurrent_responses_are_routed_by_id_out_of_order() {
        let (client_stream, server_stream) = duplex(4096);
        let client = Arc::new(test_client(client_stream, Duration::from_secs(1)));
        let server = tokio::spawn(async move {
            let (reader, mut writer) = split(server_stream);
            let mut reader = BufReader::new(reader);
            let first = read_message(&mut reader).await.unwrap().unwrap();
            let second = read_message(&mut reader).await.unwrap().unwrap();
            write_message(
                &mut writer,
                &json!({"jsonrpc": "2.0", "id": second["id"], "result": second["method"]}),
            )
            .await
            .unwrap();
            write_message(
                &mut writer,
                &json!({"jsonrpc": "2.0", "id": first["id"], "result": first["method"]}),
            )
            .await
            .unwrap();
        });
        let left_client = Arc::clone(&client);
        let left =
            tokio::spawn(async move { left_client.request("left", json!({})).await.unwrap() });
        let right_client = Arc::clone(&client);
        let right =
            tokio::spawn(async move { right_client.request("right", json!({})).await.unwrap() });
        assert_eq!(left.await.unwrap(), "left");
        assert_eq!(right.await.unwrap(), "right");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn server_requested_workspace_edits_are_explicitly_rejected() {
        let (client_stream, server_stream) = duplex(4096);
        let _client = test_client(client_stream, Duration::from_secs(1));
        let (reader, mut writer) = split(server_stream);
        let mut reader = BufReader::new(reader);
        write_message(
            &mut writer,
            &json!({
                "jsonrpc": "2.0",
                "id": 91,
                "method": "workspace/applyEdit",
                "params": {"edit": {"changes": {}}}
            }),
        )
        .await
        .unwrap();
        let response = read_message(&mut reader).await.unwrap().unwrap();
        assert_eq!(response["id"], 91);
        assert_eq!(response["result"]["applied"], false);
        assert_eq!(
            response["result"]["failureReason"],
            "ArchPilot analysis is read-only"
        );
    }

    #[tokio::test]
    async fn timeout_sends_lsp_cancellation_notification() {
        let (client_stream, server_stream) = duplex(4096);
        let client = test_client(client_stream, Duration::from_millis(30));
        let server = tokio::spawn(async move {
            let (reader, _writer) = split(server_stream);
            let mut reader = BufReader::new(reader);
            let request = read_message(&mut reader).await.unwrap().unwrap();
            let cancellation = read_message(&mut reader).await.unwrap().unwrap();
            (request, cancellation)
        });
        assert!(matches!(
            client.request("slow", json!({})).await,
            Err(LspError::Timeout { .. })
        ));
        let (request, cancellation) = server.await.unwrap();
        assert_eq!(cancellation["method"], "$/cancelRequest");
        assert_eq!(cancellation["params"]["id"], request["id"]);
    }

    #[tokio::test]
    async fn cancellation_token_sends_notification_and_returns_cancelled() {
        let (client_stream, server_stream) = duplex(4096);
        let client = Arc::new(test_client(client_stream, Duration::from_secs(1)));
        let token = CancellationToken::new();
        let server = tokio::spawn(async move {
            let (reader, _writer) = split(server_stream);
            let mut reader = BufReader::new(reader);
            let request = read_message(&mut reader).await.unwrap().unwrap();
            let cancellation = read_message(&mut reader).await.unwrap().unwrap();
            (request, cancellation)
        });
        let request_client = Arc::clone(&client);
        let request_token = token.clone();
        let request = tokio::spawn(async move {
            request_client
                .request_cancellable("cancel-me", json!({}), &request_token)
                .await
        });
        tokio::task::yield_now().await;
        token.cancel();
        assert!(matches!(
            request.await.unwrap(),
            Err(LspError::Cancelled(method)) if method == "cancel-me"
        ));
        let (sent, cancellation) = server.await.unwrap();
        assert_eq!(cancellation["params"]["id"], sent["id"]);
    }

    #[tokio::test]
    async fn diagnostics_and_server_exit_are_observable() {
        let (client_stream, server_stream) = duplex(4096);
        let client = test_client(client_stream, Duration::from_secs(1));
        let server = tokio::spawn(async move {
            let (_reader, mut writer) = split(server_stream);
            write_message(
                &mut writer,
                &json!({
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {
                        "uri": "file:///repo/a.rs",
                        "diagnostics": [{
                            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}},
                            "severity": 2,
                            "code": "unused",
                            "source": "fake",
                            "message": "unused item",
                            "tags": [1]
                        }]
                    }
                }),
            )
            .await
            .unwrap();
        });
        server.await.unwrap();
        tokio::task::yield_now().await;
        let diagnostics = client.diagnostics().await;
        assert_eq!(
            diagnostics["file:///repo/a.rs"][0].code,
            Some(json!("unused"))
        );
        assert!(matches!(
            client.request("after-exit", json!({})).await,
            Err(LspError::Process(_)) | Err(LspError::Io(_))
        ));
    }

    #[tokio::test]
    async fn malformed_response_fails_pending_request() {
        let (client_stream, server_stream) = duplex(4096);
        let client = test_client(client_stream, Duration::from_secs(1));
        let server = tokio::spawn(async move {
            let (reader, mut writer) = split(server_stream);
            let mut reader = BufReader::new(reader);
            let _ = read_message(&mut reader).await.unwrap().unwrap();
            writer
                .write_all(b"Content-Length: 1\r\n\r\n{")
                .await
                .unwrap();
        });
        assert!(matches!(
            client.request("malformed", json!({})).await,
            Err(LspError::Process(_))
        ));
        server.await.unwrap();
    }

    #[test]
    fn safe_policy_rejects_unverified_or_unsandboxed_server() {
        if !find_executable("bwrap").is_some_and(|path| sandbox_boundary_verified(&path))
            && find_executable("rust-analyzer").is_some()
        {
            let temp = tempfile::tempdir().unwrap();
            let result = ManagedLaunch::for_adapter(
                crate::adapters::adapter(Language::Rust),
                temp.path(),
                temp.path(),
                &temp.path().join("cache"),
                LaunchPolicy::SandboxedOnly,
            );
            assert!(matches!(
                result,
                Err(LspError::SandboxRequired | LspError::UnverifiedVersion { .. })
            ));
        }
    }

    #[cfg(unix)]
    #[test]
    fn sandbox_probe_requires_namespace_and_read_only_bind_flags() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let sandbox = temp.path().join("bwrap");
        std::fs::write(
            &sandbox,
            r#"#!/bin/sh
unshare=0
readonly_bind=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --unshare-all) unshare=1 ;;
    --ro-bind) readonly_bind=1; shift; shift ;;
    --)
      shift
      [ "$unshare" -eq 1 ] && [ "$readonly_bind" -eq 1 ] || exit 91
      exec "$@"
      ;;
  esac
  shift
done
exit 92
"#,
        )
        .unwrap();
        std::fs::set_permissions(&sandbox, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(sandbox_boundary_verified(&sandbox));

        let rejecting = temp.path().join("rejecting-bwrap");
        std::fs::write(&rejecting, "#!/bin/sh\nexit 93\n").unwrap();
        std::fs::set_permissions(&rejecting, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!sandbox_boundary_verified(&rejecting));
    }

    #[cfg(unix)]
    #[test]
    fn version_probe_uses_the_selected_sandbox_boundary() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("fixture-server");
        std::fs::write(
            &executable,
            "#!/bin/sh\n[ \"$ARCHPILOT_TEST_SANDBOX\" = 1 ] || exit 97\n[ \"$1\" = version ] || exit 96\nprintf 'fixture 1.2.3\\n'\n",
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let sandbox = temp.path().join("fixture-bwrap");
        std::fs::write(
            &sandbox,
            r#"#!/bin/sh
while [ "$#" -gt 0 ]; do
  case "$1" in
    --ro-bind) shift; shift ;;
    --)
      shift
      export ARCHPILOT_TEST_SANDBOX=1
      exec "$@"
      ;;
  esac
  shift
done
exit 98
"#,
        )
        .unwrap();
        std::fs::set_permissions(&sandbox, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert!(
            !version_output(
                &executable,
                VersionProbe::VersionSubcommand.arguments(),
                None
            )
            .unwrap()
            .status
            .success()
        );
        let output = version_output(
            &executable,
            VersionProbe::VersionSubcommand.arguments(),
            Some(&sandbox),
        )
        .unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("1.2.3"));
    }

    #[tokio::test]
    #[ignore = "requires the pinned real rust-analyzer and a verified bubblewrap boundary"]
    async fn real_rust_analyzer_completes_sandboxed_semantic_handshake_when_installed() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("Cargo.toml"),
            "[package]\nname = \"semantic_fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        std::fs::create_dir(temp.path().join("src")).unwrap();
        let source = temp.path().join("src/lib.rs");
        std::fs::write(&source, "pub fn uniquely_named_archpilot_fixture() {}\n").unwrap();
        let launch = ManagedLaunch::for_adapter(
            crate::adapters::adapter(Language::Rust),
            temp.path(),
            temp.path(),
            &temp.path().join(".cache"),
            LaunchPolicy::SandboxedOnly,
        )
        .unwrap();
        let client = LspClient::launch(launch, crate::adapters::adapter(Language::Rust))
            .await
            .unwrap();
        let text = std::fs::read_to_string(&source).unwrap();
        client.did_open(&source, "rust", &text).await.unwrap();
        let symbols = client.document_symbols(&source).await.unwrap();
        assert!(
            symbols.iter().any(|symbol| {
                symbol["name"]
                    .as_str()
                    .is_some_and(|name| name.contains("uniquely_named_archpilot_fixture"))
            }),
            "rust-analyzer returned no fixture symbol: {symbols:?}; stderr={}",
            client.stderr().await
        );
        client.did_close(&source).await.unwrap();
        client.shutdown().await.unwrap();
    }
}
