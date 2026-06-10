from __future__ import annotations

import json
from pathlib import Path

from archpilot.analyzer import analyze_repository
from archpilot.adr import generate_adr
from archpilot.agent_chat import agent_answer
from archpilot.chat import ArchitectureChat
from archpilot.cli import main
from archpilot.diagram import mermaid_diagram
from archpilot.llm import extract_api_key
from archpilot.llm import LLMConfig, LLMResponse
from archpilot.llm_workflow import generate_architecture_insights, generate_llm_adr, record_llm_trace
from archpilot.render import write_artifacts, write_graph_visualizations


def test_python_ast_extraction(tmp_path: Path) -> None:
    (tmp_path / "src").mkdir()
    (tmp_path / "src" / "service.py").write_text(
        "import src.repo\n\nclass Service:\n    def run(self):\n        return 1\n", encoding="utf-8"
    )
    (tmp_path / "src" / "repo.py").write_text("def load():\n    return 1\n", encoding="utf-8")

    analysis = analyze_repository(tmp_path)

    symbols = [symbol.name for file in analysis.files for symbol in file.symbols]
    assert "Service" in symbols
    assert "run" in symbols
    assert analysis.languages["python"] == 2


def test_ts_import_extraction_and_graph(tmp_path: Path) -> None:
    (tmp_path / "packages" / "api").mkdir(parents=True)
    (tmp_path / "packages" / "core").mkdir(parents=True)
    (tmp_path / "packages" / "api" / "index.ts").write_text(
        "import { Core } from '../core/index'\nexport class Api {}\n", encoding="utf-8"
    )
    (tmp_path / "packages" / "core" / "index.ts").write_text("export class Core {}\n", encoding="utf-8")

    analysis = analyze_repository(tmp_path)

    edges = {(edge.source, edge.target) for edge in analysis.graph.edges}
    assert ("packages/api", "packages/core") in edges
    assert "typescript" in analysis.languages


def test_artifacts_and_chat(tmp_path: Path) -> None:
    (tmp_path / "app").mkdir()
    (tmp_path / "app" / "main.py").write_text("def main():\n    return 1\n", encoding="utf-8")
    analysis = analyze_repository(tmp_path)
    paths = write_artifacts(tmp_path, analysis)

    assert paths["analysis"].exists()
    assert paths["diagram"].exists()
    assert json.loads(paths["analysis"].read_text(encoding="utf-8"))["repository"] == tmp_path.name
    assert "graph LR" in mermaid_diagram(analysis)
    assert "architecture health" in ArchitectureChat(analysis).answer("explain the architecture").lower()


def test_graph_visualization_artifacts(tmp_path: Path) -> None:
    (tmp_path / "app").mkdir()
    (tmp_path / "app" / "main.py").write_text("def main():\n    return 1\n", encoding="utf-8")
    analysis = analyze_repository(tmp_path)

    paths = write_graph_visualizations(analysis)

    assert paths["markdown"].exists()
    assert paths["html"].exists()
    assert "```mermaid" in paths["markdown"].read_text(encoding="utf-8")
    assert "mermaid.initialize" in paths["html"].read_text(encoding="utf-8")


def test_one_shot_slash_graph(tmp_path: Path, capsys) -> None:
    (tmp_path / "app").mkdir()
    (tmp_path / "app" / "main.py").write_text("def main():\n    return 1\n", encoding="utf-8")
    write_artifacts(tmp_path, analyze_repository(tmp_path))

    code = main(["chat", str(tmp_path), "--question", "/graph"])
    out = capsys.readouterr().out

    assert code == 0
    assert "graph.html" in out
    assert (tmp_path / ".archpilot" / "graph.html").exists()


def test_follow_up_smell_files_uses_last_risk(tmp_path: Path) -> None:
    (tmp_path / "app").mkdir()
    (tmp_path / "app" / "big.py").write_text("\n".join(["def f():", *["    x = 1" for _ in range(900)]]), encoding="utf-8")
    analysis = analyze_repository(tmp_path)
    chat = ArchitectureChat(analysis)

    first = chat.answer("what current problem with the code?")
    second = chat.answer("show me the file indicate those smell")

    assert "Top design risks" in first
    assert "Files indicating current smell" in second
    assert "app/big.py" in second


def test_adr_generation(tmp_path: Path) -> None:
    (tmp_path / "core.py").write_text("def main():\n    return 1\n", encoding="utf-8")
    analysis = analyze_repository(tmp_path)
    write_artifacts(tmp_path, analysis)

    path = generate_adr(analysis, topic="extract core service")

    assert path.name.startswith("ADR-001-")
    assert "## Decision" in path.read_text(encoding="utf-8")


def test_extract_openrouter_key_from_text(tmp_path: Path) -> None:
    key = "sk-or-v1-" + "a" * 64
    path = tmp_path / "api-key.txt"
    path.write_text(f"use this: {key}\n", encoding="utf-8")

    assert extract_api_key(path) == key


def test_llm_insights_merge_and_prompt_grounding(tmp_path: Path, monkeypatch) -> None:
    (tmp_path / "app").mkdir()
    (tmp_path / "app" / "main.py").write_text("def main():\n    return 1\n", encoding="utf-8")
    analysis = analyze_repository(tmp_path)
    prompts = []

    def fake_complete_chat(messages, config, max_tokens=900, temperature=0.2):
        prompts.append(messages[-1]["content"])
        return LLMResponse(
            content='{"architecture_summary":"LLM summary for app/main.py","component_insights":[],"design_recommendations":["Split app boundary"]}',
            model="openrouter/owl-alpha",
            usage={"total_tokens": 12},
            raw={},
        )

    monkeypatch.setattr("archpilot.llm_workflow.complete_chat", fake_complete_chat)

    insights = generate_architecture_insights(analysis, LLMConfig(api_key="sk-or-v1-" + "a" * 64))

    assert insights["architecture_summary"] == "LLM summary for app/main.py"
    assert analysis.summary == "LLM summary for app/main.py"
    assert (tmp_path / ".archpilot" / "llm_insights.json").exists()
    assert "app/main.py" in prompts[0]
    assert "def main()" not in prompts[0]


def test_llm_adr_and_trace_redaction(tmp_path: Path, monkeypatch) -> None:
    (tmp_path / "app").mkdir()
    (tmp_path / "app" / "main.py").write_text("def main():\n    return 1\n", encoding="utf-8")
    analysis = analyze_repository(tmp_path)
    finding = analysis.findings[0] if analysis.findings else None

    def fake_complete_chat(messages, config, max_tokens=900, temperature=0.2):
        return LLMResponse(
            content="# ADR: Test\n\n## Status\nProposed\n\n## Context\nGrounded in `app/main.py`.\n\n## Decision\nExtract boundary.\n\n## Consequences\nPositive:\n- Smaller blast radius.\n\n## Migration Plan\n1. Test.\n\n## Testing Strategy\n- Unit tests.",
            model="openrouter/owl-alpha",
            usage={"total_tokens": 33},
            raw={},
        )

    monkeypatch.setattr("archpilot.llm_workflow.complete_chat", fake_complete_chat)

    path = generate_llm_adr(analysis, "extract app boundary", finding, LLMConfig(api_key="sk-or-v1-" + "a" * 64))
    record_llm_trace(
        analysis,
        "test",
        "openrouter/owl-alpha",
        "prompt",
        error="bad key sk-or-v1-" + "b" * 64,
    )
    trace = (tmp_path / ".archpilot" / "llm_trace.jsonl").read_text(encoding="utf-8")

    assert path.name.startswith("ADR-001-")
    assert "## Decision" in path.read_text(encoding="utf-8")
    assert "sk-or-v1-" not in trace
    assert "[REDACTED_API_KEY]" in trace


def test_agent_chat_reads_file_before_answer(tmp_path: Path, monkeypatch) -> None:
    (tmp_path / "packages" / "core" / "src" / "session" / "runner").mkdir(parents=True)
    runner = tmp_path / "packages" / "core" / "src" / "session" / "runner" / "index.ts"
    runner.write_text("export function runSession() {\n  return 'ok'\n}\n", encoding="utf-8")
    analysis = analyze_repository(tmp_path)
    calls = []

    def fake_complete_chat(messages, config, max_tokens=900, temperature=0.2):
        calls.append(messages[-1]["content"])
        if len(calls) == 1:
            return LLMResponse(
                content='{"tool":"read_file","args":{"path":"packages/core/src/session/runner/index.ts","start":1,"max_lines":20}}',
                model=config.model,
                usage={},
                raw={},
            )
        return LLMResponse(
            content='{"final":"Session runner defines `runSession` in `packages/core/src/session/runner/index.ts:1`."}',
            model=config.model,
            usage={},
            raw={},
        )

    monkeypatch.setattr("archpilot.agent_chat.complete_chat", fake_complete_chat)

    answer = agent_answer(analysis, "what is the session runner?", LLMConfig(api_key="sk-or-v1-" + "a" * 64))

    assert "runSession" in calls[1]
    assert "packages/core/src/session/runner/index.ts:1" in answer


def test_chat_auto_uses_key_file_for_natural_prompt(tmp_path: Path, monkeypatch, capsys) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    (repo / "app.py").write_text("def main():\n    return 1\n", encoding="utf-8")
    (tmp_path / "api-key.txt").write_text("sk-or-v1-" + "a" * 64, encoding="utf-8")
    write_artifacts(repo, analyze_repository(repo))

    def fake_agent_answer(analysis, question, config):
        return f"LLM answered: {question} via {config.model}"

    monkeypatch.setattr("archpilot.cli.agent_answer", fake_agent_answer)

    code = main(["chat", str(repo), "--question", "say hi"])
    out = capsys.readouterr().out

    assert code == 0
    assert "LLM answered: say hi" in out
