from __future__ import annotations

import json
import re
from pathlib import Path
from typing import Any

from archpilot.llm import LLMConfig, complete_chat
from archpilot.model import RepositoryAnalysis, artifact_dir


MAX_TOOL_STEPS = 5
MAX_FILE_LINES = 220
MAX_SNIPPETS = 40


def agent_answer(analysis: RepositoryAnalysis, question: str, config: LLMConfig) -> str:
    """Answer natural chat prompts with a small local tool loop."""
    messages = [
        {"role": "system", "content": _system_prompt()},
        {"role": "user", "content": _user_prompt(analysis, question)},
    ]
    for _ in range(MAX_TOOL_STEPS):
        response = complete_chat(messages, config=config, max_tokens=1200, temperature=0.2)
        action = _extract_json(response.content)
        if not action:
            return response.content.strip()
        if "final" in action:
            return str(action["final"]).strip()
        tool = str(action.get("tool", "")).strip()
        args = action.get("args", {})
        if not isinstance(args, dict):
            args = {}
        result = _run_tool(analysis, tool, args)
        messages.append({"role": "assistant", "content": json.dumps(action)})
        messages.append({"role": "user", "content": f"Tool result for {tool}:\n{result}"})
    response = complete_chat(messages, config=config, max_tokens=1200, temperature=0.2)
    action = _extract_json(response.content)
    if action and "final" in action:
        return str(action["final"]).strip()
    return response.content.strip()


def _system_prompt() -> str:
    return """You are ArchPilot, an interactive software architecture agent.
Use tools to inspect repository files before making code-specific claims.
Slash commands are handled outside this model; natural chat comes here.

Reply with exactly one JSON object, no markdown fences:
{"tool":"search_files","args":{"query":"session runner"}}
{"tool":"read_file","args":{"path":"packages/core/src/session/runner/index.ts","start":1,"max_lines":160}}
{"tool":"grep","args":{"query":"SessionRunner","path":"packages/core"}}
{"tool":"read_artifact","args":{"name":"analysis.json"}}
{"final":"answer text"}

Available tools:
- search_files: find analyzed files/components/symbols by words.
- read_file: read a bounded line range from repository.
- grep: search text in repository with optional path prefix.
- read_artifact: read .archpilot artifact by file name.

Rules:
- Use file paths and line numbers when useful.
- If user asks casual greeting, answer normally with final JSON.
- If facts are insufficient, call tools first or say what is missing.
- Keep final concise and architecture-focused."""


def _user_prompt(analysis: RepositoryAnalysis, question: str) -> str:
    facts = {
        "repository": analysis.repository,
        "root": analysis.root,
        "health_score": analysis.health_score,
        "languages": analysis.languages,
        "components": [
            {
                "id": c.id,
                "name": c.name,
                "files": c.files[:8],
                "dependencies": c.dependencies[:8],
                "dependents": c.dependents[:8],
                "metrics": c.metrics,
            }
            for c in sorted(analysis.components, key=lambda item: item.metrics.get("lines", 0), reverse=True)[:20]
        ],
        "top_findings": [
            {
                "category": f.category,
                "severity": f.severity,
                "title": f.title,
                "component_id": f.component_id,
                "files": f.files[:6],
                "evidence": f.evidence,
            }
            for f in analysis.findings[:12]
        ],
    }
    return f"Question: {question}\n\nCurrent architecture facts:\n{json.dumps(facts, indent=2)}"


def _run_tool(analysis: RepositoryAnalysis, tool: str, args: dict[str, Any]) -> str:
    if tool == "search_files":
        return _search_files(analysis, str(args.get("query", "")))
    if tool == "read_file":
        return _read_file(
            analysis,
            str(args.get("path", "")),
            int(args.get("start", 1) or 1),
            int(args.get("max_lines", MAX_FILE_LINES) or MAX_FILE_LINES),
        )
    if tool == "grep":
        return _grep(analysis, str(args.get("query", "")), str(args.get("path", "")))
    if tool == "read_artifact":
        return _read_artifact(analysis, str(args.get("name", "")))
    return f"Unknown tool: {tool}"


def _search_files(analysis: RepositoryAnalysis, query: str) -> str:
    terms = _terms(query)
    rows = []
    for file in analysis.files:
        haystack = " ".join(
            [
                file.path,
                file.component_id,
                file.language,
                *file.imports[:20],
                *(symbol.name for symbol in file.symbols[:40]),
            ]
        ).lower()
        score = sum(1 for term in terms if term in haystack)
        if score:
            rows.append((score, file))
    rows.sort(key=lambda item: (-item[0], item[1].path))
    if not rows:
        return "No matching analyzed files."
    lines = []
    for _, file in rows[:30]:
        symbols = ", ".join(symbol.name for symbol in file.symbols[:8])
        lines.append(f"- {file.path} component={file.component_id} lines={file.lines} symbols={symbols}")
    return "\n".join(lines)


def _read_file(analysis: RepositoryAnalysis, path: str, start: int, max_lines: int) -> str:
    rel = path.strip().lstrip("/")
    if not rel:
        return "Missing path."
    root = Path(analysis.root).resolve()
    target = (root / rel).resolve()
    if root not in target.parents and target != root:
        return f"Refusing path outside repository: {path}"
    if not target.exists() or not target.is_file():
        return f"File not found: {path}"
    max_lines = max(1, min(max_lines, MAX_FILE_LINES))
    start = max(1, start)
    text = target.read_text(encoding="utf-8", errors="replace").splitlines()
    end = min(len(text), start + max_lines - 1)
    return "\n".join(f"{idx}: {text[idx - 1]}" for idx in range(start, end + 1))


def _grep(analysis: RepositoryAnalysis, query: str, path: str) -> str:
    needle = query.strip()
    if not needle:
        return "Missing query."
    root = Path(analysis.root).resolve()
    prefix = path.strip().strip("/")
    files = [file.path for file in analysis.files if not prefix or file.path.startswith(prefix)]
    matches = []
    pattern = re.compile(re.escape(needle), re.IGNORECASE)
    for rel in files:
        target = root / rel
        try:
            lines = target.read_text(encoding="utf-8", errors="replace").splitlines()
        except OSError:
            continue
        for idx, line in enumerate(lines, 1):
            if pattern.search(line):
                matches.append(f"{rel}:{idx}: {line[:220]}")
                if len(matches) >= MAX_SNIPPETS:
                    return "\n".join(matches)
    return "\n".join(matches) if matches else "No matches."


def _read_artifact(analysis: RepositoryAnalysis, name: str) -> str:
    allowed = {
        "analysis.json",
        "architecture_graph.json",
        "health_report.json",
        "summary.md",
        "diagram.mmd",
        "graph.md",
    }
    artifact = Path(name).name
    if artifact not in allowed:
        return f"Artifact not allowed: {name}"
    path = artifact_dir(Path(analysis.root)) / artifact
    if not path.exists():
        return f"Artifact not found: {artifact}"
    return path.read_text(encoding="utf-8", errors="replace")[:12000]


def _extract_json(content: str) -> dict[str, Any] | None:
    text = content.strip()
    if text.startswith("```"):
        text = text.strip("`")
        text = text.removeprefix("json").strip()
    start = text.find("{")
    end = text.rfind("}")
    if start < 0 or end < start:
        return None
    try:
        data = json.loads(text[start : end + 1])
    except json.JSONDecodeError:
        return None
    return data if isinstance(data, dict) else None


def _terms(query: str) -> list[str]:
    return [term for term in re.split(r"\W+", query.lower()) if len(term) > 2]
