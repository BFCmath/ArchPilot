# DOCS.md — ArchPilot Architecture Intelligence System

> **Project Submission Documentation**  
> *Native, Read-Only Architecture Intelligence for Local Software Repositories*

---

## Table of Contents
1. [Section 1: Problem Statement & Executive Overview](#section-1-problem-statement--executive-overview)
2. [Section 2: Software Requirements Specification (SRS) & Use Case Diagram](#section-2-software-requirements-specification-srs--use-case-diagram)
3. [Section 3: Software Architecture, Design Patterns, Class Diagram & Advanced Tech](#section-3-software-architecture-design-patterns-class-diagram--advanced-tech)
4. [Section 4: Impact Analysis & Blast-Radius Methodology](#section-4-impact-analysis--blast-radius-methodology)
5. [Section 5: Verification & Interactive Visual Graph](#section-5-verification--interactive-visual-graph)
6. [Section 6: User Interface (UI) Architecture & Visual Assets](#section-6-user-interface-ui-architecture--visual-assets)
7. [Section 7: Glossary of Technical Terms](#section-7-glossary-of-technical-terms)
8. [Section 8: Supplementary Specification](#section-8-supplementary-specification)

---

## Section 1: Problem Statement & Executive Overview

### 1.1 Executive Summary
As software systems scale, codebases quickly evolve into dense, highly-coupled dependency graphs. Developers, software architects, and engineering reviewers face severe cognitive overload when attempting to comprehend component boundaries, trace transitive dependency chains, or evaluate the blast radius of proposed feature changes.

Existing developer tools generally fall into two extremes:
1. **Static analyzers** that produce rigid, unreadable raw metrics or wall-of-text evidence without contextual semantic reasoning.
2. **Generic LLM coding assistants** that hallucinate non-existent files, invent ungrounded architecture relations, and fail to respect strict repository boundaries.

**ArchPilot** addresses this fundamental gap by introducing a native, read-only architecture intelligence system. It combines deterministic static graph analysis (LSP semantic enrichment, tree-sitter AST parsing, and Leiden community clustering) with bounded, zero-hallucination LLM intent interpretation to deliver reproducible architecture knowledge directly beside local codebases.

---

### 1.2 Key Problem Dimensions

```mermaid
flowchart TD
    A["Complex Local Codebase"] --> B["1. Architectural Opacity & Overload"]
    A --> C["2. AI Hallucination & Ungrounded Claims"]
    A --> D["3. Hidden Blast Radius & Regressions"]
    A --> E["4. Security & Data Privacy Hazards"]
    
    B --> F["Slow Onboarding & Structural Blindspots"]
    C --> G["Unreliable Architecture Advice"]
    D --> H["Unexpected Transitive Breakages"]
    E --> I["Unwanted Code Uploads & File Mutations"]
```

#### 1. Architectural Opacity & Cognitive Overload
- Monolithic directory structures hide functional boundaries. Developers cannot easily identify which files form cohesive functional communities versus god-modules or circular dependencies.
- Traditional graph tools require heavy external servers, complex runtime dependencies (Python/Node toolchains), or export static, unreadable diagrams that cannot be interacted with locally.

#### 2. Unreliable LLM Reasoning & Hallucination Risks
- Generic AI models attempt to reason about repository architecture by inventing non-existent file paths, fabricating symbol identities, or describing hypothetical modules as confirmed facts.
- Standard LLMs lack awareness of true deterministic call paths, LSP type hierarchies, and static import graphs, making their architectural advice dangerous for critical refactoring.

#### 3. Blast Radius & Change Impact Uncertainty
- Modifying a core utility (such as `SessionProvider`, `auth.ts`, or database schemas) triggers side effects across 2-hop or 3-hop transitive dependencies that static grep searches fail to highlight.
- Existing tools dump hundreds of lines of raw evidence strings, diagnostic hashes, and low-level AST nodes, burying actionable insights under unreadable text noise.

#### 4. Security, Isolation, and Read-Only Constraints
- Many developer agents execute destructive file edits, execute arbitrary shell scripts, or mutate git history while attempting simple codebase analysis.
- Sending raw source code or private provider credentials to external cloud services creates unacceptable data privacy and security vulnerabilities for proprietary systems.

---

## Section 2: Software Requirements Specification (SRS) & Use Case Diagram

### 2.1 Use Case Diagram

The UML Use Case Diagram below illustrates the system actors and primary use case interactions within the ArchPilot Architecture Intelligence System:

```mermaid
graph LR
    subgraph SystemBoundary["ArchPilot Architecture Intelligence System"]
        UC1(["UC-1: Analyze Repository Architecture"])
        UC2(["UC-2: Explore Functional Components"])
        UC3(["UC-3: Evaluate Feature Change Impact"])
        UC4(["UC-4: Trace Blast Radius & Call Paths"])
        UC5(["UC-5: Inspect Architectural Risks & Evidence"])
        UC6(["UC-6: Explore Interactive Visual Graph"])
        UC7(["UC-7: Manage Sessions & Provider Models"])
        UC8(["UC-8: Verify System & Sandbox Diagnostics"])
    end

    Developer(("Developer / Engineer"))
    Architect(("Software Architect / Reviewer"))
    LLMProvider["LLM Provider (OpenRouter / DeepSeek)"]
    LSPServer["Sandboxed LSP (pyright / gopls / rust-analyzer)"]

    Developer --> UC1
    Developer --> UC2
    Developer --> UC3
    Developer --> UC4
    Developer --> UC6
    Developer --> UC7

    Architect --> UC2
    Architect --> UC3
    Architect --> UC5
    Architect --> UC6
    Architect --> UC8

    UC1 <--> LSPServer
    UC3 <--> LLMProvider
    UC2 <--> LLMProvider
```

---

### 2.2 System Actor Specifications

| Actor Name | Type | Description / Primary Role |
| :--- | :--- | :--- |
| **Developer / Engineer** | Primary Human Actor | Initiates interactive TUI sessions, runs change impact queries (`/impact`), explores visual component graphs, and inspects call paths. |
| **Software Architect / Reviewer** | Primary Human Actor | Conducts high-level codebase reviews, audits risk rankings (`/risks`), inspects component lineages, and verifies system health metrics. |
| **LLM Provider** | Secondary System Actor | External AI provider (OpenRouter, DeepSeek, OpenAI, Ollama) supplying semantic intent interpretation and conceptual abstraction text. |
| **Sandboxed LSP Server** | Secondary System Actor | Containerized language server (Pyright, gopls, rust-analyzer, jdtls) providing qualified symbol identities, call sites, and UTF-16 spans. |

---

### 2.3 Primary Use Case Specifications

#### UC-1: Analyze Repository Architecture
- **Actors**: Developer, Sandboxed LSP Server
- **Description**: Parses local source files, extracts tree-sitter ASTs & LSP semantic relations, runs Leiden community clustering, and writes atomic `.archpilot/` artifacts.
- **Commands**: `/refresh [full]`, `archpilot analyze <repo>`

#### UC-2: Explore Functional Components
- **Actors**: Developer, Architect, LLM Provider
- **Description**: Displays the discovered component communities, responsibilities, file sizes, dependencies, and representative source files.
- **Commands**: `/components`, `/abstraction`

#### UC-3: Evaluate Feature Change Impact
- **Actors**: Developer, Architect, LLM Provider
- **Description**: Interprets a proposed feature intent using LLM reasoning, filters valid candidate entity IDs, grounds seeds against snapshot graphs, and formats a clean human-centric report.
- **Commands**: `/impact <proposed change>`

#### UC-4: Trace Blast Radius & Call Paths
- **Actors**: Developer
- **Description**: Computes exact forward and reverse dependency paths, blast radius boundaries, and grounded semantic call paths between target entities.
- **Commands**: `/blast <entity>`, `/callpath <src> <dst>`

#### UC-5: Inspect Architectural Risks & Evidence
- **Actors**: Architect
- **Description**: Ranks codebase findings (god-modules, circular dependencies, coupling spikes, unused code) and inspects supporting code evidence spans.
- **Commands**: `/risks`, `/risk <number|id>`, `/evidence`

#### UC-6: Explore Interactive Visual Graph
- **Actors**: Developer, Architect
- **Description**: Opens the self-contained glassmorphic visual graph (`graph.html`) in a browser with interactive pan/zoom, search filters, and PNG export.
- **Commands**: `/graph`

#### UC-7: Manage Sessions & Provider Models
- **Actors**: Developer
- **Description**: Restores durable conversation history from XDG SQLite state, switches AI provider models, or toggles offline mode.
- **Commands**: `/sessions`, `/model <provider/model>`

#### UC-8: Verify System & Sandbox Diagnostics
- **Actors**: Architect
- **Description**: Audits provider API credentials, verifies Bubblewrap sandbox boundaries, checks pinned LSP binary versions, and reports degraded analyzer statuses.
- **Commands**: `archpilot doctor`

---

### 2.4 Functional & Non-Functional Requirements

| Req ID | Type | Requirement Description | Implementation Strategy |
| :--- | :--- | :--- | :--- |
| **FR-1** | Functional | **In-Process Codebase Analysis** | Parse source files using tree-sitter AST parsers and managed LSP adapters without mutating repository code. |
| **FR-2** | Functional | **Deterministic Graph Clustering** | Group symbols and files into cohesive functional components using seeded Leiden community detection (seed 42). |
| **FR-3** | Functional | **Zero-Hallucination Impact Analysis** | Ground user change intents against snapshot entity IDs, computing direct, probable, and indirect impact graph paths. |
| **FR-4** | Functional | **Clean Human-Centric Reporting** | Format risk and impact outputs cleanly for human engineers by capping list sizes, suppressing boilerplate, and highlighting key considerations. |
| **NFR-1** | Non-Functional | **Zero Source Mutation** | Enforce a strict read-only boundary; the only repository writes allowed are versioned artifacts in `.archpilot/`. |
| **NFR-2** | Non-Functional | **Sandboxed Execution** | Run language servers inside a restricted Bubblewrap container with read-only root mounts and clean environment allowlists. |

---

## Section 3: Software Architecture, Design Patterns, Class Diagram & Advanced Tech

### 3.1 High-Level Software Architecture & Layering

ArchPilot follows a **Strict Layered Architecture (N-Tier)** with zero circular dependencies across crates:

```mermaid
graph TD
    subgraph L5["Layer 5: CLI Entry & Admission (archpilot-cli)"]
        CLI["ArchPilot CLI (main.rs)"]
        Doctor["Doctor Subcommand"]
        AnalyzeCMD["Analyze Subcommand"]
    end

    subgraph L4["Layer 4: Presentation & TUI (archpilot-tui)"]
        TUI["Ratatui View-State Reducer"]
        Prompt["Multiline Prompt Engine"]
        Transcript["Virtual Transcript View"]
    end

    subgraph L3["Layer 3: Agentic Query & Session (archpilot-agent & archpilot-session)"]
        Agent["ArchitectureAgent Controller"]
        IntentInterpreter["Impact Intent Interpreter"]
        SessionStore[("SQLite Session Store")]
    end

    subgraph L2["Layer 2: Analysis & Provider (archpilot-analysis & archpilot-provider)"]
        KnowledgeGraph["KnowledgeGraph Engine"]
        Leiden["Leiden Community Clustering"]
        LSPManager["LSP Adapter Manager"]
        HTMLGen["Glassmorphic HTML Generator"]
        LLMProvider["HTTP Provider Adapter"]
    end

    subgraph L1["Layer 1: Core Domain (archpilot-core)"]
        Snapshot["RepositorySnapshot Contract"]
        ImpactModel["ImpactReport Domain Model"]
        HealthRules["Health Formula Engine"]
    end

    subgraph Ext["External Sandbox & Services"]
        BWrap["Bubblewrap Container"]
        LanguageServers["Language Servers (pyright / gopls / rust-analyzer)"]
        LLMAPIs["OpenRouter / DeepSeek APIs"]
    end

    CLI --> TUI
    CLI --> AnalyzeCMD
    CLI --> Doctor
    TUI --> Agent
    TUI --> SessionStore
    Agent --> KnowledgeGraph
    Agent --> IntentInterpreter
    IntentInterpreter --> LLMProvider
    KnowledgeGraph --> Leiden
    KnowledgeGraph --> LSPManager
    KnowledgeGraph --> HTMLGen
    LSPManager <--> BWrap
    BWrap <--> LanguageServers
    LLMProvider <--> LLMAPIs
    KnowledgeGraph --> Snapshot
    Agent --> ImpactModel
    Snapshot --> HealthRules
```

---

### 3.2 Architectural Styles & Design Patterns

1. **Layered (N-Tier) Architecture**: Each crate encapsulates a specific layer (Core domain $\rightarrow$ Analysis $\rightarrow$ Agent/Session $\rightarrow$ TUI $\rightarrow$ CLI). Lower layers are completely unaware of higher presentation layers.
2. **Reducer-Driven View State**: `archpilot-tui` implements a pure view-state reducer pattern. UI events dispatch immutable actions that transform `AppState` deterministically.
3. **Transactional Journaled Storage**: Artifact persistence under `.archpilot/` uses a two-phase staging and rollback journal pattern to prevent half-applied knowledge corruption.
4. **Sandboxed Plugin & Process Isolation**: LSP binary execution is isolated inside a restricted Bubblewrap container with read-only root mounts and clean environment allowlists.
5. **Bounded Agentic LLM Pattern**: The LLM acts as an intent interpreter downstream of static analysis; all candidate entity predictions are verified against the snapshot graph before generating output.

---

### 3.3 UML Class Diagram

```mermaid
classDiagram
    class RepositorySnapshot {
        +String id
        +String repository_id
        +Vec~FileRecord~ files
        +Vec~SymbolRecord~ symbols
        +Vec~RelationRecord~ relations
        +Vec~ComponentRecord~ components
        +Vec~EvidenceRecord~ evidence
        +HealthSummary health
    }

    class ComponentRecord {
        +String id
        +String name
        +String responsibility
        +Vec~String~ file_ids
        +Vec~String~ symbol_ids
        +Vec~String~ dependencies
    }

    class KnowledgeGraph {
        -RepositorySnapshot snapshot
        +paths(source, is_outgoing, max_depth) Vec~Vec~String~~
        +resolve_entity(query) Vec~String~
        +evidence_for_path(path) Vec~String~
        +label(entity_id) String
    }

    class ImpactReport {
        +String snapshot_id
        +String intent
        +String interpretation
        +Vec~ImpactItem~ items
        +Vec~String~ risks
        +Confidence confidence
    }

    class ImpactItem {
        +String entity_id
        +ImpactLevel level
        +String rationale
        +Vec~Vec~String~~ graph_paths
        +Vec~String~ evidence_ids
    }

    class ArchitectureAgent {
        -RepositorySnapshot snapshot
        -PathBuf root
        +execute(command, selection) AgentReply
        +impact_intent_request(input, model) ModelRequest
        +parse_impact_hints(body) ImpactHints
        +execute_impact_with_hints(intent, hints) AgentReply
    }

    class AppState {
        +RepositorySnapshot snapshot
        +TranscriptState transcript
        +ConversationSelection selection
        +bool busy
    }

    class SessionStore {
        -Connection db
        +save_selection(session_id, selection)
        +save_report(session_id, kind, report)
        +update_message(id, content, status)
    }

    class LspAdapter {
        +String language
        +launch_sandboxed_process() Process
        +query_symbols(document)
        +query_hierarchy(symbol)
        +collect_diagnostics()
    }

    RepositorySnapshot "1" *-- "many" ComponentRecord
    KnowledgeGraph "1" --> "1" RepositorySnapshot
    ArchitectureAgent "1" --> "1" RepositorySnapshot
    ArchitectureAgent ..> KnowledgeGraph : instantiates
    ArchitectureAgent ..> ImpactReport : constructs
    ImpactReport "1" *-- "many" ImpactItem
    AppState "1" --> "1" RepositorySnapshot
    AppState "1" --> "1" SessionStore
    RepositorySnapshot <.. LspAdapter : enriches
```

---

### 3.4 Class Specification & Responsibility Matrix

| Class / Struct | Crate Domain | Responsibility & Key Methods |
| :--- | :--- | :--- |
| **`RepositorySnapshot`** | `archpilot-core` | Immutable snapshot holding all discovered files, symbols, relations, community clusters, evidence spans, and health findings. |
| **`KnowledgeGraph`** | `archpilot-analysis` | Graph query engine executing forward/reverse BFS path finding, candidate entity resolution, and path label resolution. |
| **`ArchitectureAgent`** | `archpilot-agent` | Command controller executing queries (`/summary`, `/components`, `/impact`), validating LLM entity hints, and formatting human markdown. |
| **`ImpactReport`** | `archpilot-core` | Data contract containing verified `ImpactItem` direct/probable/indirect levels, deterministic evidence IDs, risks, and confidence scores. |
| **`AppState`** | `archpilot-tui` | Central view-state reducer managing transcript lines, UI focus, prompt buffers, and background stream admissions. |
| **`SessionStore`** | `archpilot-session` | XDG SQLite repository persisting session transcripts, selected components, and report history across application restarts. |
| **`LspAdapter`** | `archpilot-analysis` | Language server manager launching sandboxed Bubblewrap child processes and querying qualified LSP definitions/references. |

---

### 3.5 Advanced Technologies & Algorithmic Foundations

#### 1. Seeded Leiden Community Clustering (Seed 42)
- Discovers functional architecture boundaries by partitioning accumulated, weighted semantic symbol/method edges.
- Evaluates raw-symbol, enclosing-class, and file-aggregated graph levels with a 75% non-singleton early-stop threshold.
- Preserves component identities across incremental code refreshes using global member overlap matching.

#### 2. Containerized Bubblewrap (bwrap) LSP Sandbox
- Isolates managed language servers (`pyright`, `gopls`, `rust-analyzer`, `jdtls`, `intelephense`, `csharp-ls`) inside sandboxed Linux namespaces.
- Configures read-only root mounts (`/`), isolated PID/IPC namespaces, empty environment inheritance, and checksum-verified executable receipts.

#### 3. Bounded Zero-Hallucination LLM Intent Interpreter
- Normalizes HTTP provider API streams (OpenAI, OpenRouter, Anthropic, Gemini, DeepSeek, Ollama) via an asynchronous stream reducer.
- Enforces strict JSON contracts (`ImpactHints`) and filters candidate entity predictions against snapshot entities, ensuring zero invented file paths or bogus architecture claims.

#### 4. Two-Phase Journaled Knowledge Transaction Engine
- Shared advisory locking during snapshot writes.
- Materializes atomic staging directories, writes an fsynced rollback journal, and executes single-atomic renames into `.archpilot/` to prevent partial read states.

#### 5. Glassmorphic Vector HTML Architecture Visualizer (`graph.html`)
- In-browser SVG layout engine with topological cycle collapse & barycentric crossing reduction algorithms.
- Renders responsive glassmorphic cards (`backdrop-filter: blur(16px)`), Inter typography, dynamic relation filters, and PNG export.

---

### 3.6 Storage & Knowledge Transaction Architecture

```mermaid
flowchart LR
    A["Source Codebase"] -->|Read-Only Scan| B["Staging Directory"]
    B -->|Persist & Fsync| C["Rollback Journal"]
    C -->|Atomic Rename| D[".archpilot/ (Artifact Store)"]
    D --> E["analysis.json"]
    D --> F["graph.html"]
    D --> G["graph.mermaid"]
    D --> H["knowledge.db"]
```

---

## Section 4: Impact Analysis & Blast-Radius Methodology

### 4.1 Hybrid Semantic & Grounded Analysis Workflow

```mermaid
flowchart TD
    UserQuery["/impact <change intent>"] --> LLMIntent["LLM Intent Interpreter"]
    LLMIntent -->|Returns Hints JSON| CandidateFilter["Filter Valid Candidate Entity IDs"]
    CandidateFilter --> ConceptResolve["Resolve Fuzzy Concept Keywords"]
    ConceptResolve --> Seeds["Verified Candidate Seeds"]
    Seeds --> Traversal["Deterministic Graph Path Traversal"]
    Traversal --> Direct["Direct Impact (Anchors)"]
    Traversal --> Probable["Probable Impact (1-hop dependencies)"]
    Traversal --> Indirect["Indirect Impact (Transitive paths)"]
    Direct & Probable & Indirect --> CleanFormat["Human-Centric Markdown Formatter"]
    CleanFormat --> Result["Clean Report in TUI"]
```

### 4.2 Impact Rationale & Evidence Capping Rules

1. **Zero-Hallucination Anchor Filtering**: LLM candidate entity IDs are filtered against snapshot components, files, and symbols. Invalid or hallucinated IDs are dropped without failing the user query.
2. **Deterministic Graph Traversal**: `analyze_impact_from_seeds` evaluates 6 graph layers (call sites, imports, inheritance, implementations, qualified symbols, packages).
3. **Clean Human-Centric Formatting**:
   - Suppresses repetitive 50x boilerplate rationale strings (`"Rationale: A concrete one-hop static relationship..."`).
   - Caps direct impact items to **6**, probable items to **5**, and indirect items to **4**, summarizing additional entries (`... and N more direct items`).
   - Strips raw diagnostic hashes (`diagnostic-984b9768902edad7`) and evidence tokens from bullet lines.

---

## Section 5: Verification & Interactive Visual Graph

### 5.1 Glassmorphic Visual Architecture Graph (`graph.html`)

ArchPilot generates a self-contained, offline HTML/SVG architecture renderer under `.archpilot/graph.html`:

- **Inter Typography**: Standardized Google Fonts `Inter` for clean readability.
- **Glassmorphism**: Translucent panels (`backdrop-filter: blur(16px)`) for the header bar and side evidence inspector.
- **Node Cards**: Rounded SVG cards (`rx="10"`) with drop shadows, crisp border strokes, and smooth mouse hover highlights.
- **Interactive Controls**: Real-time search filter, relation type filter (`call`, `import`, `inherits`, `implements`), isolated component toggle, Mermaid exporter, and PNG export.

### 5.2 Verification Gates & Quality Assurance

The system is validated through strict development gates:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
```

**Test Suite Verification Results**:
- **84 Analysis Tests**: Validating Leiden clustering, snapshot integrity, and incremental refresh invalidation.
- **11 Agent Tests**: Validating bounded intent prompts, JSON hint parsing, and risk title redactions.
- **10 TUI Tests**: Validating grapheme handling, scroll stickiness, and transcript rendering.
- **10 LSP Tests**: Validating Bubblewrap sandbox boundaries, environment allowlists, and cancellation timeouts.

---

## Section 6: User Interface (UI) Architecture & Visual Assets

### 6.1 Native Terminal User Interface (Ratatui TUI)

ArchPilot delivers a native, read-only terminal user interface featuring a reducer-driven state engine:

![ArchPilot Main TUI Interface](assets/archpilot.png)

#### TUI Interaction & Layout Features
- **Header Bar**: Displays active repository, snapshot hash ID, current provider model (`openrouter/deepseek/deepseek-v4-flash`), and freshness score (`Fresh 98%`).
- **Virtualized Transcript Engine**: Supports smooth line scrolling (`PgUp`/`PgDn`, mouse wheel), sticky-tail streaming, and message copy via OSC52 and system clipboards.
- **Multiline Textarea Prompt**: Grapheme-safe multiline editor supporting bracketed paste, command completions (`Tab`), and history navigation.
- **Leader Key & Palette**: Leader family (`Ctrl+X`) and fuzzy command palette (`Ctrl+P`).

---

### 6.2 Architectural Summary & Risk Overview Surface

![ArchPilot Architecture Summary & Risks](assets/summary.png)

#### Summary & Risk Inspection Surface
- **Summary Overview**: Immediate display of file count, symbol count, static relations, Leiden cluster components, health score (0-100%), and active snapshot ID.
- **Ranked Risk Findings**: Severity-ranked findings detailing architectural flaws (god-modules, coupling spikes, circular dependency cycles, unused code).
- **Evidence Inspector**: Grounded code spans linking findings directly to source file line numbers.

---

### 6.3 Glassmorphic Visual Architecture Graph (`graph.html`)

![ArchPilot Visual Architecture Graph](assets/graph.png)

#### Visual Graph Features
- **Inter Typography & Glassmorphic HUD**: Header bar with gradient branding, real-time live search, relation filter dropdown (`Calls`, `Imports`, `Inheritance`, `Implementations`), isolated node toggle, and export buttons.
- **SVG Canvas Node Rendering**: Interactive component cards with rounded borders, drop shadows, and hover animations.
- **Side Inspection Panel**: Displays component responsibility, file listings, nested symbols, and evidence references upon node selection.

---

## Section 7: Glossary of Technical Terms

| Term / Abbreviation | Full Name | Technical Definition & System Context |
| :--- | :--- | :--- |
| **AST** | Abstract Syntax Tree | Tree representation of source code syntactic structure produced in-process by tree-sitter language parsers. |
| **BFS** | Breadth-First Search | Graph traversal algorithm used in `KnowledgeGraph` to compute direct, 1-hop, and 2-hop transitive impact paths. |
| **Blast Radius** | Blast Radius Bounds | The full transitive region of files, symbols, and components impacted by changes to a target repository entity. |
| **Bubblewrap (`bwrap`)** | Linux Unprivileged Sandbox | Unprivileged sandboxing utility using user/mount namespaces to restrict language server filesystem access. |
| **Component Lineage** | Component Lineage | Global member-overlap tracking record preserving component community identity across code refreshes. |
| **Degraded Analysis** | Degraded Analysis Fallback | System state operating with AST parsing when managed LSP servers are missing or uninstalled. |
| **Leiden Clustering** | Leiden Community Detection | Seeded community detection algorithm (seed 42) partitioning weighted semantic symbol graphs into cohesive architectural clusters. |
| **LSP** | Language Server Protocol | Standardization protocol providing qualified symbol identities, call sites, type hierarchies, and diagnostics. |
| **OSC52** | ANSI Escape Sequence OSC52 | Terminal escape protocol enabling remote and containerized text copying to host clipboards over PTY streams. |
| **Ratatui** | Ratatui Terminal UI Engine | Immediate-mode Rust terminal user interface library driving ArchPilot's view-state rendering. |
| **Repository Snapshot** | `RepositorySnapshot` Domain Contract | Immutable versioned contract capturing codebase state, graph layers, health findings, and evidence spans. |
| **Rollback Journal** | Advisory Staging Journal | Journal file written during atomic `.archpilot/` writes to ensure crash recovery on system interruptions. |
| **XDG Base Directory** | XDG Base Directory Specification | Standard defining user-specific application data and state locations (`~/.local/state/archpilot/archpilot.db`). |

---

## Section 8: Supplementary Specification

### 8.1 Security, Confidentiality & Privacy Attributes
- **Credential Redaction**: Provider API credentials (`OPENROUTER_API_KEY`, `OPENAI_API_KEY`) are read strictly from environment variables and are never displayed in TUI logs, written to SQLite databases, or exposed in `.archpilot/` artifacts.
- **Environment Isolation**: Language server child processes are spawned with an empty environment plus an explicit allowlist (runtime paths, cache-backed `HOME`, `/tmp`, locale), ensuring provider credentials are never leaked to sub-processes.
- **Sandbox Boundary Compliance**: Unsandboxed LSP execution is disabled by default. System language servers are verified via `archpilot doctor` using a fixed namespace, device mount, and read-only system-bind probe.

### 8.2 System Portability & Runtime Independence
- **Native Binary Execution**: Built as a self-contained Rust workspace requiring zero Node.js, Python, Bun, or external runtime dependencies to build or run.
- **Cross-Terminal Support**: Fully compatible with Linux x86_64, WSL2, standard PTY terminal emulators, tmux, and SSH sessions.
- **Terminal Restoration**: Implements grapheme-safe raw terminal handlers with guaranteed panic hook restoration to prevent terminal corruption.

### 8.3 Reliability, Fault Tolerance & Recovery
- **Crash-Recoverable Transactions**: Snapshot generation uses two-phase atomic staging and fsynced journals. Interrupted refresh operations are recovered automatically upon application restart without exposing corrupted reader states.
- **Cancellation Isolation**: Asynchronous HTTP stream requests and LSP queries carry monotonically increasing operation IDs; cancelling a request invalidates its ID so late network frames cannot alter a newer response.
