# What ArchPilot Adds

ArchPilot is not a fork of CodeBoarding or opencode. It is a standalone MVP that reuses their strongest ideas and adds an end-to-end architecture-agent workflow.

## On Top Of CodeBoarding

CodeBoarding provides the main architectural inspiration:

- repository scan
- component extraction
- dependency graph
- architecture health categories
- Mermaid diagram output
- artifact-first architecture documentation

ArchPilot adds:

- deterministic no-setup analyzer that does not require `tokei`, LSP servers, Bun, or an LLM key
- stable `.archpilot/` knowledge store for demo workflows
- architecture health report focused on software design review language
- blast-radius analysis over component dependency graph
- refactor recommendation flow
- ADR generation flow
- real OpenRouter LLM workflow grounded in generated artifacts

CodeBoarding-style artifact mapping:

```text
CodeBoarding concept        ArchPilot MVP artifact
-----------------------     -------------------------------
analysis output             .archpilot/analysis.json
component graph             .archpilot/architecture_graph.json
health checks               .archpilot/health_report.json
Mermaid diagram             .archpilot/diagram.mmd
architecture summary        .archpilot/summary.md
visual graph                .archpilot/graph.md and .archpilot/graph.html
```

## On Top Of opencode

opencode provides the CLI and agent UX inspiration:

- command-first CLI shape
- interactive chat mode
- session-like architecture Q&A loop
- coding-agent style prompts
- clean terminal status output

ArchPilot adds:

- architecture-specific command verbs: `analyze`, `demo`, `chat`, `show diagram`
- repository-specific architecture model loaded before chat
- multi-round interactive CLI with slash commands
- full-screen terminal UI inspired by opencode's prompt/transcript/status layout
- deterministic router for design-level questions
- LLM answers grounded by facts, not raw hallucinated code chat
- ADR-writing command behavior inside chat
- browser-friendly graph visualization via `.archpilot/graph.html`

## Real LLM Workflow

Default mode stays deterministic:

```bash
python -m archpilot analyze ./opencode
python -m archpilot demo ./opencode
python -m archpilot chat ./opencode
```

Real LLM mode uses OpenRouter:

```bash
python -m archpilot analyze ./opencode \
  --llm \
  --model openrouter/owl-alpha \
  --api-key-file api-key.txt
```

LLM mode adds:

- `.archpilot/llm_insights.json`
- `.archpilot/llm_trace.jsonl`
- `analysis.json.llm`
- `.archpilot/graph.md`
- `.archpilot/graph.html`
- LLM-generated architecture summary
- LLM-generated refactor recommendations
- LLM-generated ADRs under `.archpilot/adrs/`

Interactive mode adds:

```text
/scan                 refresh repository analysis
/graph                write Mermaid, Markdown, and HTML graph outputs
/open graph           open graph.html in browser
/risks                inspect health findings
/smells               show files for current smell/risk
/blast <target>       inspect change impact
/refactor             produce refactor recommendation
/adr [topic]          save ADR
```

In a real terminal, `archpilot chat <repo>` opens the TUI by default. Use `--plain` for the old line-based REPL.

Trace behavior:

- records request type, model, prompt summary, response preview, and token usage
- redacts API keys
- keeps deterministic artifacts even if LLM fails, unless `--llm-strict` is passed

## Knowledge Layer

ArchPilot normalizes repository analysis into:

- `RepositoryAnalysis`
- `Component`
- `FileAnalysis`
- `Symbol`
- `ArchitectureGraph`
- `DesignFinding`

This keeps current storage as JSON while leaving room for later SQLite, DuckDB, vector DB, or graph DB replacement.

## Current MVP Limits

- Python symbols use `ast`; TypeScript/JavaScript use regex import/export extraction.
- LLM prompts use compact architecture facts, not full source files.
- Component grouping is path/package based.
- Health score is heuristic and meant for design-review triage, not formal quality certification.

## Tested Workflow

Live-tested commands:

```bash
python -m archpilot analyze ./opencode --llm --model openrouter/owl-alpha --api-key-file api-key.txt
python -m archpilot demo ./opencode --llm --model openrouter/owl-alpha --api-key-file api-key.txt
python -m archpilot chat ./opencode --llm --model openrouter/owl-alpha --api-key-file api-key.txt --question "recommend a refactor for the riskiest component"
python -m archpilot chat ./opencode --llm --model openrouter/owl-alpha --api-key-file api-key.txt --question "generate an ADR for that refactor"
```

Observed result:

- LLM produced architecture-specific explanation for `opencode`.
- LLM identified `packages/app` as refactor target.
- LLM generated ADR files in `.archpilot/adrs/`.
- Trace file contained no API key prefix.
