from __future__ import annotations

import json
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

from archpilot.adr import next_adr_path
from archpilot.chat import ArchitectureChat
from archpilot.llm import LLMConfig, LLMResponse, complete_chat
from archpilot.model import DesignFinding, RepositoryAnalysis, artifact_dir


def generate_architecture_insights(analysis: RepositoryAnalysis, config: LLMConfig) -> dict[str, Any]:
    prompt = _facts_prompt(
        analysis,
        "Generate architecture insights for this repository. Return JSON with keys: "
        "architecture_summary, component_insights, design_recommendations.",
    )
    response = complete_chat(
        messages=[
            {"role": "system", "content": _json_system_prompt()},
            {"role": "user", "content": prompt},
        ],
        config=config,
        max_tokens=1600,
        temperature=0.1,
    )
    try:
        insights = _parse_json_object(response.content)
    except (json.JSONDecodeError, TypeError):
        insights = {
            "architecture_summary": response.content,
            "component_insights": [],
            "design_recommendations": [],
        }
    result = {
        "model": response.model,
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "architecture_summary": str(insights.get("architecture_summary", "")).strip(),
        "component_insights": insights.get("component_insights", []),
        "design_recommendations": insights.get("design_recommendations", []),
    }
    analysis.llm = result
    if result["architecture_summary"]:
        analysis.summary = result["architecture_summary"]
    _write_llm_insights(analysis, result)
    record_llm_trace(analysis, "architecture_insights", response.model, _prompt_summary(prompt), response)
    return result


def generate_llm_refactor(
    analysis: RepositoryAnalysis, finding: DesignFinding | None, config: LLMConfig
) -> tuple[str, LLMResponse]:
    finding_text = json.dumps(_finding_fact(finding), indent=2)
    deterministic = ArchitectureChat(analysis).refactor()
    prompt = _facts_prompt(
        analysis,
        "Recommend a refactor for the selected design risk. "
        "Include problem, evidence, violated principle, suggested refactor, migration steps, testing strategy, benefits, tradeoffs.\n"
        f"Selected finding:\n{finding_text}\n\nDeterministic draft:\n{deterministic}",
    )
    response = complete_chat(
        messages=[
            {"role": "system", "content": _architect_system_prompt()},
            {"role": "user", "content": prompt},
        ],
        config=config,
        max_tokens=1400,
        temperature=0.2,
    )
    record_llm_trace(analysis, "refactor", response.model, _prompt_summary(prompt), response)
    return response.content, response


def generate_llm_adr(
    analysis: RepositoryAnalysis, topic: str | None, finding: DesignFinding | None, config: LLMConfig
) -> Path:
    title = _adr_title(topic, finding)
    path = next_adr_path(analysis, title)
    prompt = _facts_prompt(
        analysis,
        "Generate a full Architecture Decision Record in Markdown. "
        "Use sections: Status, Context, Decision, Consequences, Migration Plan, Testing Strategy. "
        "Cite supplied files/components only.\n"
        f"ADR title: {title}\nSelected finding:\n{json.dumps(_finding_fact(finding), indent=2)}",
    )
    response = complete_chat(
        messages=[
            {"role": "system", "content": _architect_system_prompt()},
            {"role": "user", "content": prompt},
        ],
        config=config,
        max_tokens=1600,
        temperature=0.2,
    )
    body = response.content.strip()
    if not body.startswith("#"):
        body = f"# {title}\n\n{body}"
    path.write_text(body + "\n", encoding="utf-8")
    record_llm_trace(analysis, "adr", response.model, _prompt_summary(prompt), response, output_path=str(path))
    return path


def record_llm_trace(
    analysis: RepositoryAnalysis,
    request_type: str,
    model: str,
    prompt_summary: str,
    response: LLMResponse | None = None,
    error: str | None = None,
    output_path: str | None = None,
) -> None:
    out = artifact_dir(Path(analysis.root))
    out.mkdir(parents=True, exist_ok=True)
    row = {
        "timestamp": datetime.now(timezone.utc).isoformat(),
        "request_type": request_type,
        "model": model,
        "prompt_summary": prompt_summary,
        "response_preview": response.content[:500] if response else "",
        "usage": response.usage if response else {},
        "error": _redact(error or ""),
        "output_path": output_path,
    }
    with (out / "llm_trace.jsonl").open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(row, ensure_ascii=True) + "\n")


def record_llm_error(
    analysis: RepositoryAnalysis, request_type: str, model: str, prompt_summary: str, error: Exception
) -> None:
    record_llm_trace(analysis, request_type, model, prompt_summary, error=str(error))


def _write_llm_insights(analysis: RepositoryAnalysis, insights: dict[str, Any]) -> None:
    out = artifact_dir(Path(analysis.root))
    out.mkdir(parents=True, exist_ok=True)
    (out / "llm_insights.json").write_text(json.dumps(insights, indent=2), encoding="utf-8")


def _facts_prompt(analysis: RepositoryAnalysis, task: str) -> str:
    facts = _compact_facts(analysis)
    return (
        f"Task:\n{task}\n\n"
        "Rules:\n"
        "- Use only supplied facts.\n"
        "- Cite exact component ids and file paths from facts.\n"
        "- Say insufficient evidence when facts do not support claim.\n"
        "- Do not invent files, classes, owners, or behavior.\n\n"
        f"Architecture facts:\n{json.dumps(facts, indent=2)}"
    )


def _compact_facts(analysis: RepositoryAnalysis) -> dict[str, Any]:
    return {
        "repository": analysis.repository,
        "health_score": analysis.health_score,
        "languages": analysis.languages,
        "top_components": [
            {
                "id": c.id,
                "name": c.name,
                "responsibility": c.responsibility,
                "files": c.files[:6],
                "dependencies": c.dependencies[:10],
                "dependents": c.dependents[:10],
                "metrics": c.metrics,
            }
            for c in sorted(analysis.components, key=lambda item: item.metrics.get("lines", 0), reverse=True)[:15]
        ],
        "top_edges": [
            {"source": e.source, "target": e.target, "weight": e.weight} for e in analysis.graph.edges[:80]
        ],
        "top_findings": [_finding_fact(f) for f in analysis.findings[:12]],
    }


def _finding_fact(finding: DesignFinding | None) -> dict[str, Any]:
    if finding is None:
        return {}
    return {
        "severity": finding.severity,
        "category": finding.category,
        "title": finding.title,
        "component_id": finding.component_id,
        "files": finding.files[:8],
        "explanation": finding.explanation,
        "recommendation": finding.recommendation,
        "evidence": finding.evidence,
    }


def _json_system_prompt() -> str:
    return (
        "You are ArchPilot, an AI software architect. Return only valid JSON. "
        "Do not include markdown fences. Ground every claim in supplied facts."
    )


def _architect_system_prompt() -> str:
    return (
        "You are ArchPilot, an AI software architect. Provide concise design-review-quality output. "
        "Ground every claim in supplied facts and cite files/components."
    )


def _parse_json_object(content: str) -> dict[str, Any]:
    text = content.strip()
    if text.startswith("```"):
        text = text.strip("`")
        text = text.removeprefix("json").strip()
    start = text.find("{")
    end = text.rfind("}")
    if start >= 0 and end >= start:
        text = text[start : end + 1]
    data = json.loads(text)
    return data if isinstance(data, dict) else {}


def _prompt_summary(prompt: str) -> str:
    return prompt[:1000]


def _redact(value: str) -> str:
    return __import__("re").sub(r"sk-(?:proj-|or-v1-)?[A-Za-z0-9_-]{20,}", "[REDACTED_API_KEY]", value)


def _adr_title(topic: str | None, finding: DesignFinding | None) -> str:
    if topic and topic.strip() and "that refactor" not in topic.lower():
        return topic.strip().removeprefix("for ").strip().title()
    if finding and finding.component_id:
        return f"ADR: Refactor {finding.component_id} architecture boundary"
    return "ADR: Improve architecture boundary"
