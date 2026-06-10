# ArchPilot

ArchPilot is a demo-ready Software Architecture Intelligence Agent. It analyzes a local repository, builds an architecture knowledge layer, reports design risks, generates Mermaid diagrams, and answers architecture-level questions in a coding-agent-style CLI.

See [ARCHPILOT_DELTA.md](ARCHPILOT_DELTA.md) for what ArchPilot adds on top of CodeBoarding and opencode.

## Setup

```bash
cd /pfss/mlde/workspaces/mlde_wsp_IAS_SAMMerge/Human2Robot/ArchAgent
python -m pip install -e .
```

No LLM API key is required for deterministic mode. Real LLM workflow uses OpenRouter.

## Usage

```bash
archpilot analyze ./CodeBoarding
archpilot demo ./opencode
archpilot chat ./opencode
archpilot show diagram ./opencode
```

One-shot chat:

```bash
archpilot chat ./opencode --question "what are the top design risks?"
archpilot chat ./opencode --question "what is the blast radius of changing packages/opencode/src/session/session.ts?"
archpilot chat ./opencode --question "generate an ADR for that refactor"
```

Optional OpenRouter-backed answer, grounded by ArchPilot artifacts first:

```bash
archpilot chat ./opencode \
  --llm \
  --model openrouter/owl-alpha \
  --api-key-file api-key.txt \
  --question "what are the top design risks?"
```

Full LLM workflow:

```bash
archpilot analyze ./opencode --llm --model openrouter/owl-alpha --api-key-file api-key.txt
archpilot demo ./opencode --llm --model openrouter/owl-alpha --api-key-file api-key.txt
archpilot chat ./opencode --llm --model openrouter/owl-alpha --api-key-file api-key.txt
```

Interactive chat is multi-round:

```bash
archpilot chat ./opencode
```

When run in a real terminal, `chat` opens a full-screen TUI with a transcript pane, status/header bar, bottom prompt, scrolling, and slash commands. Use `--plain` for line-based mode in pipes or simple terminals.

Useful slash commands:

```text
/help                 show commands
/scan                 re-run repository analysis
/summary              explain architecture
/components           list main components
/risks                list top design risks
/smells               show files for current smell/risk
/blast <target>       change impact for file/component
/refactor             recommend refactor for current risk
/adr [topic]          generate ADR
/graph                write graph.md and graph.html paths
/open graph           open graph.html in browser
/files <component>    list files for component
/exit                 quit
```

## Generated Artifacts

ArchPilot writes stable artifacts into the analyzed repository:

```text
.archpilot/
  analysis.json
  architecture_graph.json
  health_report.json
  llm_insights.json
  llm_trace.jsonl
  summary.md
  diagram.mmd
  graph.md
  graph.html
  adrs/
```

## Demo Script

```bash
archpilot demo ./opencode
archpilot chat ./opencode
```

Suggested prompts:

```text
explain the architecture
what are the main components?
what are the top design risks?
what is the blast radius of changing packages/opencode?
recommend a refactor for the riskiest component
generate an ADR for that refactor
show diagram
/graph
/blast packages/app
/smells
/refactor
/adr extract app boundary
```

## How Existing Projects Are Reused

CodeBoarding inspired the analyzer pipeline: repository scan, component extraction, dependency graph, health categories, Mermaid architecture output, and artifact-first architecture knowledge.

opencode inspired the command structure and UX: terse command verbs, polished terminal output, interactive chat loop, and coding-agent-style architecture questions.

The deterministic analyzer intentionally avoids depending on CodeBoarding LSP/tokei or opencode Bun runtime so demos work reliably without API keys or external language-server setup. When `--llm` is enabled, OpenRouter `openrouter/owl-alpha` adds grounded architecture reasoning on top of the generated artifacts.
# ArchPilot
