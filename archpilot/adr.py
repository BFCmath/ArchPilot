from __future__ import annotations

import re
from pathlib import Path

from archpilot.model import DesignFinding, RepositoryAnalysis, artifact_dir


def generate_adr(analysis: RepositoryAnalysis, topic: str | None = None, finding: DesignFinding | None = None) -> Path:
    out = artifact_dir(Path(analysis.root)) / "adrs"
    out.mkdir(parents=True, exist_ok=True)
    title = _title(topic, finding)
    path = next_adr_path(analysis, title)
    number = _number_from_path(path)
    path.write_text(_body(number, title, analysis, finding), encoding="utf-8")
    return path


def next_adr_path(analysis: RepositoryAnalysis, title: str) -> Path:
    out = artifact_dir(Path(analysis.root)) / "adrs"
    out.mkdir(parents=True, exist_ok=True)
    number = _next_number(out)
    return out / f"ADR-{number:03d}-{_slug(title)}.md"


def _next_number(out: Path) -> int:
    existing = []
    for path in out.glob("ADR-*.md"):
        match = re.match(r"ADR-(\d+)-", path.name)
        if match:
            existing.append(int(match.group(1)))
    return max(existing, default=0) + 1


def _number_from_path(path: Path) -> int:
    match = re.match(r"ADR-(\d+)-", path.name)
    return int(match.group(1)) if match else 1


def _title(topic: str | None, finding: DesignFinding | None) -> str:
    if topic and topic.strip() and "that refactor" not in topic.lower():
        return topic.strip().removeprefix("for ").strip().title()
    if finding and finding.component_id:
        return f"Refactor {finding.component_id} architecture boundary"
    return "Improve architecture boundary"


def _slug(title: str) -> str:
    slug = re.sub(r"[^a-z0-9]+", "-", title.lower()).strip("-")
    return slug or "decision"


def _body(number: int, title: str, analysis: RepositoryAnalysis, finding: DesignFinding | None) -> str:
    context = finding.explanation if finding else analysis.summary
    recommendation = finding.recommendation if finding else "Use smaller cohesive modules with explicit dependency direction."
    evidence = "\n".join(f"- {item}" for item in (finding.evidence if finding else [])) or "- Repository analysis evidence in `.archpilot/analysis.json`."
    files = "\n".join(f"- `{path}`" for path in (finding.files if finding else [])) or "- See `.archpilot/summary.md`."
    return f"""# ADR-{number:03d}: {title}

## Status
Proposed

## Context
{context}

Evidence:
{evidence}

Affected files:
{files}

## Decision
{recommendation}

## Consequences
Positive:
- Lower coupling and clearer ownership.
- Smaller blast radius for future changes.
- Better testability around extracted seams and stable interfaces.

Negative:
- Short-term migration cost.
- Temporary compatibility layer may be needed during extraction.

## Migration Plan
1. Add characterization tests around current behavior.
2. Extract smallest cohesive service or module boundary.
3. Move callers incrementally to the new boundary.
4. Remove obsolete direct dependencies after parity is proven.

## Testing Strategy
- Unit-test extracted behavior.
- Add integration coverage for affected component interactions.
- Run repository test suite and smoke-test changed entrypoints.
"""
