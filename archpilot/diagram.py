from __future__ import annotations

import re

from archpilot.model import RepositoryAnalysis


def mermaid_diagram(analysis: RepositoryAnalysis) -> str:
    lines = ["graph LR"]
    for component in analysis.components:
        lines.append(f'    {node_id(component.id)}["{_label(component.name)}"]')
    for edge in analysis.graph.edges:
        lines.append(f'    {node_id(edge.source)} -->|{edge.weight}| {node_id(edge.target)}')
    if len(lines) == 1:
        lines.append('    empty["No components found"]')
    return "\n".join(lines) + "\n"


def node_id(value: str) -> str:
    cleaned = re.sub(r"[^A-Za-z0-9_]", "_", value)
    if cleaned and cleaned[0].isdigit():
        return f"n_{cleaned}"
    return cleaned or "root"


def _label(value: str) -> str:
    return value.replace('"', "'")

