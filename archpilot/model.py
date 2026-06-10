from __future__ import annotations

from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any


@dataclass
class Symbol:
    name: str
    qualified_name: str
    kind: str
    file_path: str
    line_start: int
    line_end: int


@dataclass
class FileAnalysis:
    path: str
    language: str
    component_id: str
    lines: int
    imports: list[str] = field(default_factory=list)
    local_dependencies: list[str] = field(default_factory=list)
    symbols: list[Symbol] = field(default_factory=list)


@dataclass
class Component:
    id: str
    name: str
    path_roots: list[str]
    responsibility: str
    files: list[str] = field(default_factory=list)
    symbols: list[str] = field(default_factory=list)
    dependencies: list[str] = field(default_factory=list)
    dependents: list[str] = field(default_factory=list)
    metrics: dict[str, Any] = field(default_factory=dict)


@dataclass
class GraphEdge:
    source: str
    target: str
    weight: int
    files: list[str] = field(default_factory=list)


@dataclass
class ArchitectureGraph:
    nodes: list[dict[str, Any]]
    edges: list[GraphEdge]


@dataclass
class DesignFinding:
    id: str
    category: str
    severity: str
    title: str
    component_id: str | None
    files: list[str]
    explanation: str
    recommendation: str
    evidence: list[str] = field(default_factory=list)


@dataclass
class RepositoryAnalysis:
    repository: str
    root: str
    generated_by: str
    languages: dict[str, int]
    components: list[Component]
    files: list[FileAnalysis]
    graph: ArchitectureGraph
    findings: list[DesignFinding]
    health_score: int
    summary: str
    llm: dict[str, Any] = field(default_factory=dict)

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "RepositoryAnalysis":
        components = [Component(**item) for item in data.get("components", [])]
        files = [
            FileAnalysis(
                **{
                    **item,
                    "symbols": [Symbol(**sym) for sym in item.get("symbols", [])],
                }
            )
            for item in data.get("files", [])
        ]
        graph = ArchitectureGraph(
            nodes=data.get("graph", {}).get("nodes", []),
            edges=[GraphEdge(**edge) for edge in data.get("graph", {}).get("edges", [])],
        )
        findings = [DesignFinding(**item) for item in data.get("findings", [])]
        return cls(
            repository=data["repository"],
            root=data["root"],
            generated_by=data.get("generated_by", "archpilot"),
            languages=data.get("languages", {}),
            components=components,
            files=files,
            graph=graph,
            findings=findings,
            health_score=int(data.get("health_score", 100)),
            summary=data.get("summary", ""),
            llm=data.get("llm", {}),
        )

    @property
    def component_by_id(self) -> dict[str, Component]:
        return {component.id: component for component in self.components}

    @property
    def component_by_name(self) -> dict[str, Component]:
        return {component.name.lower(): component for component in self.components}

    @property
    def file_by_path(self) -> dict[str, FileAnalysis]:
        return {file.path: file for file in self.files}


def artifact_dir(repo: Path) -> Path:
    return repo / ".archpilot"
