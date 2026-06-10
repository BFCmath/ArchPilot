from __future__ import annotations

import json
import os
import re
import urllib.error
import urllib.request
from dataclasses import dataclass
from typing import Any
from pathlib import Path

from archpilot.model import RepositoryAnalysis


OPENROUTER_URL = "https://openrouter.ai/api/v1/chat/completions"
DEFAULT_MODEL = "openrouter/owl-alpha"


@dataclass
class LLMConfig:
    provider: str = "openrouter"
    model: str = DEFAULT_MODEL
    api_key: str = ""
    timeout: int = 90


@dataclass
class LLMResponse:
    content: str
    model: str
    usage: dict[str, Any]
    raw: dict[str, Any]


def load_openrouter_config(
    api_key_file: Path | None = None, model: str = DEFAULT_MODEL, timeout: int = 90
) -> LLMConfig:
    key = os.environ.get("OPENROUTER_API_KEY", "").strip()
    if not key and api_key_file is not None:
        key = extract_api_key(api_key_file)
    if not key:
        raise ValueError("OpenRouter key missing. Set OPENROUTER_API_KEY or pass --api-key-file.")
    return LLMConfig(model=model, api_key=key, timeout=timeout)


def extract_api_key(path: Path) -> str:
    text = path.read_text(encoding="utf-8", errors="replace")
    match = re.search(r"sk-(?:proj-|or-v1-)?[A-Za-z0-9_-]{20,}", text)
    if not match:
        raise ValueError(f"No API key pattern found in {path}")
    return match.group(0)


def ask_llm(analysis: RepositoryAnalysis, question: str, deterministic_answer: str, config: LLMConfig) -> str:
    return complete_chat(
        messages=[
            {
                "role": "system",
                "content": (
                    "You are ArchPilot, an AI software architect. Answer only from supplied architecture facts. "
                    "Cite component names and file paths when useful. If facts are insufficient, say so."
                ),
            },
            {"role": "user", "content": _prompt(analysis, question, deterministic_answer)},
        ],
        config=config,
        max_tokens=900,
    ).content


def complete_chat(
    messages: list[dict[str, str]], config: LLMConfig, max_tokens: int = 900, temperature: float = 0.2
) -> LLMResponse:
    payload = {
        "model": config.model,
        "messages": messages,
        "temperature": temperature,
        "max_tokens": max_tokens,
    }
    req = urllib.request.Request(
        OPENROUTER_URL,
        data=json.dumps(payload).encode("utf-8"),
        headers={
            "Authorization": f"Bearer {config.api_key}",
            "Content-Type": "application/json",
            "HTTP-Referer": "https://archpilot.local",
            "X-Title": "ArchPilot MVP",
        },
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=config.timeout) as resp:
            data = json.loads(resp.read().decode("utf-8"))
            return LLMResponse(
                content=data.get("choices", [{}])[0].get("message", {}).get("content", "").strip(),
                model=data.get("model", config.model),
                usage=data.get("usage", {}),
                raw=data,
            )
    except urllib.error.HTTPError as exc:
        body = exc.read().decode("utf-8", errors="replace")[:600]
        raise RuntimeError(f"OpenRouter request failed with HTTP {exc.code}: {body}") from exc


def _prompt(analysis: RepositoryAnalysis, question: str, deterministic_answer: str) -> str:
    facts = {
        "repository": analysis.repository,
        "health_score": analysis.health_score,
        "languages": analysis.languages,
        "top_components": [
            {
                "id": component.id,
                "name": component.name,
                "responsibility": component.responsibility,
                "files": component.files[:5],
                "dependencies": component.dependencies[:10],
                "dependents": component.dependents[:10],
                "metrics": component.metrics,
            }
            for component in sorted(analysis.components, key=lambda item: item.metrics.get("lines", 0), reverse=True)[
                :12
            ]
        ],
        "top_findings": [
            {
                "severity": finding.severity,
                "category": finding.category,
                "title": finding.title,
                "component_id": finding.component_id,
                "files": finding.files[:5],
                "explanation": finding.explanation,
                "recommendation": finding.recommendation,
                "evidence": finding.evidence,
            }
            for finding in analysis.findings[:10]
        ],
        "deterministic_answer": deterministic_answer,
    }
    return (
        f"Question: {question}\n\n"
        "Architecture facts JSON:\n"
        f"{json.dumps(facts, indent=2)}\n\n"
        "Write a concise architecture-level answer with evidence."
    )
