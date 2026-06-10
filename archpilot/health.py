from __future__ import annotations

from collections import defaultdict

from archpilot.model import ArchitectureGraph, Component, DesignFinding, FileAnalysis


def evaluate_health(
    components: list[Component], files: list[FileAnalysis], graph: ArchitectureGraph
) -> tuple[list[DesignFinding], int]:
    findings: list[DesignFinding] = []
    findings.extend(_coupling_findings(components))
    findings.extend(_size_findings(components, files))
    findings.extend(_cycle_findings(components))
    findings.extend(_cohesion_findings(components))
    findings.extend(_instability_findings(components))
    findings.sort(key=lambda item: (_severity_rank(item.severity), item.category, item.title))
    for idx, finding in enumerate(findings, 1):
        finding.id = f"F-{idx:03d}"
    raw_penalty = sum({"critical": 14, "warning": 7, "info": 2}[f.severity] for f in findings)
    scale = max(1.0, len(components) / 5)
    score = max(0, int(round(100 - min(75, raw_penalty / scale))))
    return findings, score


def _coupling_findings(components: list[Component]) -> list[DesignFinding]:
    findings = []
    for component in components:
        fan_out = int(component.metrics.get("fan_out", 0))
        fan_in = int(component.metrics.get("fan_in", 0))
        if fan_out >= 8:
            findings.append(
                DesignFinding(
                    id="",
                    category="high coupling",
                    severity="critical" if fan_out >= 12 else "warning",
                    title=f"{component.name} has high fan-out",
                    component_id=component.id,
                    files=component.files[:6],
                    explanation=(
                        f"{component.name} depends on {fan_out} components. This weakens modularity and increases "
                        "blast radius because changes in external services can force changes here."
                    ),
                    recommendation="Introduce smaller service boundaries or dependency inversion around external collaborators.",
                    evidence=[f"fan_out={fan_out}", f"dependencies={', '.join(component.dependencies[:10])}"],
                )
            )
        if fan_in >= 8:
            findings.append(
                DesignFinding(
                    id="",
                    category="change risk",
                    severity="critical" if fan_in >= 12 else "warning",
                    title=f"{component.name} is a high fan-in dependency",
                    component_id=component.id,
                    files=component.files[:6],
                    explanation=(
                        f"{component.name} is used by {fan_in} components. This component is architecture-critical; "
                        "changes can ripple through many callers."
                    ),
                    recommendation="Stabilize its public interface and prefer additive changes with compatibility tests.",
                    evidence=[f"fan_in={fan_in}", f"dependents={', '.join(component.dependents[:10])}"],
                )
            )
    return findings


def _size_findings(components: list[Component], files: list[FileAnalysis]) -> list[DesignFinding]:
    findings = []
    for component in components:
        lines = int(component.metrics.get("lines", 0))
        code_files = int(component.metrics.get("code_file_count", 0))
        if lines >= 5000 or code_files >= 80:
            findings.append(
                DesignFinding(
                    id="",
                    category="god module",
                    severity="critical" if lines >= 10000 else "warning",
                    title=f"{component.name} may be a god module",
                    component_id=component.id,
                    files=component.files[:8],
                    explanation=(
                        f"{component.name} contains {code_files} code files and {lines} code lines. "
                        "This suggests low separation of concerns and makes ownership hard to reason about."
                    ),
                    recommendation="Split by cohesive responsibility and move stable interfaces to a smaller boundary.",
                    evidence=[f"code_lines={lines}", f"code_files={code_files}"],
                )
            )
    for file in files:
        if file.language == "text":
            continue
        if file.lines >= 800:
            findings.append(
                DesignFinding(
                    id="",
                    category="oversized file",
                    severity="critical" if file.lines >= 1500 else "warning",
                    title=f"{file.path} is oversized",
                    component_id=file.component_id,
                    files=[file.path],
                    explanation=(
                        f"{file.path} has {file.lines} lines. Large files often mix responsibilities and hide "
                        "implicit coupling."
                    ),
                    recommendation="Extract cohesive classes/functions into focused modules and cover behavior with tests first.",
                    evidence=[f"lines={file.lines}"],
                )
            )
        for symbol in file.symbols:
            size = symbol.line_end - symbol.line_start + 1
            if size >= 150:
                findings.append(
                    DesignFinding(
                        id="",
                        category="oversized function/class",
                        severity="critical" if size >= 300 else "warning",
                        title=f"{symbol.qualified_name} is large",
                        component_id=file.component_id,
                        files=[file.path],
                        explanation=(
                            f"{symbol.qualified_name} spans {size} lines. This may violate Single Responsibility "
                            "Principle and reduce testability."
                        ),
                        recommendation="Extract decision logic and side effects into named collaborators.",
                        evidence=[f"lines={size}", f"kind={symbol.kind}"],
                    )
                )
    return findings


def _cycle_findings(components: list[Component]) -> list[DesignFinding]:
    cycles = _cycles({component.id: component.dependencies for component in components})
    component_by_id = {component.id: component for component in components}
    findings = []
    for cycle in cycles[:10]:
        files = []
        for cid in cycle:
            files.extend(component_by_id.get(cid, Component(cid, cid, [], "")).files[:2])
        findings.append(
            DesignFinding(
                id="",
                category="circular dependencies",
                severity="critical",
                title=f"Circular dependency: {' -> '.join(cycle)}",
                component_id=cycle[0] if cycle else None,
                files=files[:8],
                explanation=(
                    "Circular dependencies blur ownership and make dependency direction unstable. This harms "
                    "layered architecture and refactor safety."
                ),
                recommendation="Break the cycle by extracting a shared abstraction or inverting one dependency.",
                evidence=[f"cycle={' -> '.join(cycle)}"],
            )
        )
    return findings


def _cycles(graph: dict[str, list[str]]) -> list[list[str]]:
    result: list[list[str]] = []
    visiting: list[str] = []
    visited: set[str] = set()

    def visit(node: str) -> None:
        if node in visiting:
            cycle = visiting[visiting.index(node) :] + [node]
            if len(cycle) > 2 and cycle not in result:
                result.append(cycle)
            return
        if node in visited:
            return
        visiting.append(node)
        for target in graph.get(node, []):
            visit(target)
        visiting.pop()
        visited.add(node)

    for node in graph:
        visit(node)
    return result


def _cohesion_findings(components: list[Component]) -> list[DesignFinding]:
    findings = []
    for component in components:
        files = int(component.metrics.get("file_count", 0))
        symbols = int(component.metrics.get("symbol_count", 0))
        fan_out = int(component.metrics.get("fan_out", 0))
        if files >= 25 and symbols <= files and fan_out >= 4:
            findings.append(
                DesignFinding(
                    id="",
                    category="low cohesion",
                    severity="warning",
                    title=f"{component.name} may have weak cohesion",
                    component_id=component.id,
                    files=component.files[:8],
                    explanation=(
                        f"{component.name} has many files but relatively few identified cohesive symbols, while "
                        "depending on several components. This can indicate mixed concerns."
                    ),
                    recommendation="Review whether files share one reason to change; split unrelated responsibilities.",
                    evidence=[f"files={files}", f"symbols={symbols}", f"fan_out={fan_out}"],
                )
            )
    return findings


def _instability_findings(components: list[Component]) -> list[DesignFinding]:
    findings = []
    by_layer = defaultdict(list)
    for component in components:
        by_layer[_layer(component.id)].append(component)
    for component in components:
        source_layer = _layer(component.id)
        upward = [dep for dep in component.dependencies if _layer(dep) < source_layer]
        if upward:
            findings.append(
                DesignFinding(
                    id="",
                    category="layering violation",
                    severity="warning",
                    title=f"{component.name} depends upward across likely layers",
                    component_id=component.id,
                    files=component.files[:6],
                    explanation=(
                        "Dependency direction appears unstable: lower-level code depends on a higher-level module. "
                        "This works against dependency inversion and clean layering."
                    ),
                    recommendation="Move shared contracts downward or invert the dependency through an interface.",
                    evidence=[f"upward_dependencies={', '.join(upward)}"],
                )
            )
    return findings


def _layer(component_id: str) -> int:
    lowered = component_id.lower()
    if any(word in lowered for word in ["cli", "ui", "app", "web"]):
        return 3
    if any(word in lowered for word in ["server", "api", "route", "handler"]):
        return 2
    if any(word in lowered for word in ["core", "domain", "model", "schema"]):
        return 1
    return 2


def _severity_rank(severity: str) -> int:
    return {"critical": 0, "warning": 1, "info": 2}.get(severity, 3)
