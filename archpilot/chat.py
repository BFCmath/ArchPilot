from __future__ import annotations

import re
from pathlib import Path

from archpilot.adr import generate_adr
from archpilot.model import Component, DesignFinding, RepositoryAnalysis, artifact_dir


class ArchitectureChat:
    def __init__(self, analysis: RepositoryAnalysis):
        self.analysis = analysis
        self.last_finding: DesignFinding | None = analysis.findings[0] if analysis.findings else None
        self.last_component: Component | None = None
        self.last_files: list[str] = []

    def answer(self, prompt: str) -> str:
        lowered = prompt.lower().strip()
        if not lowered:
            return ""
        if lowered in {"help", "/help", "?"}:
            return self.help()
        if lowered in {"exit", "quit", "/exit", "/quit"}:
            return "__exit__"
        if "show diagram" in lowered or lowered == "diagram" or lowered == "/diagram":
            return f"Diagram: {artifact_dir(Path(self.analysis.root)) / 'diagram.mmd'}"
        if "adr" in lowered:
            topic = re.sub(r"generate\s+an?\s+adr", "", prompt, flags=re.I).strip()
            path = generate_adr(self.analysis, topic=topic, finding=self.last_finding)
            return f"ADR generated: {path}"
        if "blast radius" in lowered or "impact" in lowered or "changing" in lowered:
            return self.blast_radius(prompt)
        if self._asks_for_smell_files(lowered):
            return self.smell_files(prompt)
        if "refactor" in lowered or "riskiest" in lowered:
            return self.refactor()
        if "risk" in lowered or "weakest" in lowered or "health" in lowered or "problem" in lowered or "smell" in lowered:
            return self.risks()
        if "component" in lowered or "module" in lowered:
            return self.components()
        if "auth" in lowered or "authentication" in lowered:
            return self.extension_point("auth")
        if "architecture" in lowered or "explain" in lowered or "overview" in lowered:
            return self.explain()
        return self.search(prompt)

    def help(self) -> str:
        return "\n".join(
            [
                "Slash commands:",
                "/help                 show commands",
                "/scan                 re-run repository analysis",
                "/summary              explain architecture",
                "/components           list main components",
                "/risks                list top design risks",
                "/smells               show files for current smell/risk",
                "/blast <target>       change impact for file/component",
                "/refactor             recommend refactor for current risk",
                "/adr [topic]          generate ADR",
                "/graph                write graph.md and graph.html paths",
                "/open graph           open graph.html in browser",
                "/files <component>    list files for component",
                "/exit                 quit",
                "",
                "Natural questions also work, e.g. `what current problem with the code?` then `show me the files for those smells`.",
            ]
        )

    def explain(self) -> str:
        top = sorted(self.analysis.components, key=lambda c: c.metrics.get("lines", 0), reverse=True)[:6]
        lines = [
            f"{self.analysis.repository} architecture health: {self.analysis.health_score}/100.",
            self.analysis.summary,
            "",
            "Main architecture components:",
        ]
        for component in top:
            lines.append(
                f"- {component.name}: {component.responsibility} Evidence: {', '.join(component.files[:3])}"
            )
        return "\n".join(lines)

    def components(self) -> str:
        lines = ["Main components:"]
        for component in sorted(self.analysis.components, key=lambda c: c.metrics.get("lines", 0), reverse=True)[:12]:
            lines.append(
                f"- {component.name} (`{component.id}`): {component.metrics.get('file_count')} files, "
                f"fan-in {component.metrics.get('fan_in')}, fan-out {component.metrics.get('fan_out')}"
            )
        return "\n".join(lines)

    def risks(self) -> str:
        if not self.analysis.findings:
            return "No major deterministic design risks found."
        lines = [f"Architecture health score: {self.analysis.health_score}/100", "", "Top design risks:"]
        for finding in self.analysis.findings[:8]:
            lines.append(
                f"- {finding.severity.upper()} {finding.category}: {finding.title}\n"
                f"  Why: {finding.explanation}\n"
                f"  Evidence: {', '.join(finding.evidence[:3])}"
            )
        self.last_finding = self.analysis.findings[0]
        self.last_component = self._component_for_finding(self.last_finding)
        self.last_files = list(self.last_finding.files)
        return "\n".join(lines)

    def blast_radius(self, prompt: str) -> str:
        component = self._match_component_or_file(prompt)
        if component is None:
            return "No matching file/component found. Try exact path or component name from `what are the main components?`."
        self.last_component = component
        self.last_files = component.files[:20]
        impacted = self._transitive_dependents(component)
        depends = self._transitive_dependencies(component)
        risk = "High" if len(impacted) >= 5 or len(component.dependents) >= 4 else "Medium" if impacted else "Low"
        return "\n".join(
            [
                f"Blast radius: {risk}",
                "",
                f"Target: {component.name} (`{component.id}`)",
                f"Direct dependents: {', '.join(component.dependents) or 'none'}",
                f"Direct dependencies: {', '.join(component.dependencies) or 'none'}",
                f"Transitive dependents: {', '.join(impacted[:12]) or 'none'}",
                f"Transitive dependencies: {', '.join(depends[:12]) or 'none'}",
                "",
                "What could break:",
                "- Callers relying on this component's public behavior.",
                "- Integration paths crossing listed dependencies.",
                "",
                "Recommendation:",
                "Prefer additive changes behind a stable interface. Extract new behavior into a smaller boundary when possible.",
            ]
        )

    def refactor(self) -> str:
        finding = self.last_finding or (self.analysis.findings[0] if self.analysis.findings else None)
        if finding is None:
            return "No high-priority refactor found. Keep components small, cohesive, and dependency direction explicit."
        self.last_finding = finding
        self.last_component = self._component_for_finding(finding)
        self.last_files = list(finding.files)
        principle = _principle(finding.category)
        return "\n".join(
            [
                f"Recommended refactor: {finding.title}",
                "",
                f"Problem: {finding.explanation}",
                f"Evidence: {', '.join(finding.evidence)}",
                f"Design principle: {principle}",
                f"Suggested refactor: {finding.recommendation}",
                "",
                "Migration steps:",
                "1. Add characterization tests around current behavior.",
                "2. Extract smallest cohesive interface/service/module.",
                "3. Move callers incrementally.",
                "4. Remove old direct dependencies after parity.",
                "",
                "Testing strategy:",
                "- Unit tests for extracted behavior.",
                "- Integration tests around affected component edges.",
                "- Smoke test CLI/API entrypoints that route through this component.",
                "",
                "Tradeoffs: short-term migration cost for lower coupling, clearer ownership, and smaller blast radius.",
            ]
        )

    def extension_point(self, topic: str) -> str:
        candidates = [
            component
            for component in self.analysis.components
            if any(word in component.id.lower() for word in ["auth", "server", "api", "session", "core", "cli"])
        ]
        component = candidates[0] if candidates else (self.analysis.components[0] if self.analysis.components else None)
        if not component:
            return "No component candidates found."
        return (
            f"Likely extension point for {topic}: {component.name} (`{component.id}`).\n"
            f"Reason: {component.responsibility}\n"
            f"Evidence: {', '.join(component.files[:5])}\n"
            "Keep policy isolated behind an interface so authentication does not leak across unrelated modules."
        )

    def search(self, prompt: str) -> str:
        terms = [term for term in re.split(r"\W+", prompt.lower()) if len(term) > 2]
        matches = []
        for component in self.analysis.components:
            haystack = " ".join([component.id, component.name, *component.files[:20]]).lower()
            if any(term in haystack for term in terms):
                matches.append(component)
        if not matches:
            return "I could not ground that in the architecture model. Ask `help` for supported architecture questions."
        self.last_component = matches[0]
        self.last_files = matches[0].files[:20]
        return "\n".join(
            [f"Matched component: {c.name} (`{c.id}`), files: {', '.join(c.files[:5])}" for c in matches[:5]]
        )

    def smell_files(self, prompt: str = "") -> str:
        lowered = prompt.lower()
        target_finding = self.last_finding
        if not any(word in lowered for word in ["those", "that", "current", "last", "above"]):
            generic = {"show", "file", "files", "indicate", "smell", "smells", "problem", "problems", "issue", "issues"}
            terms = [term for term in re.split(r"\W+", lowered) if len(term) > 3 and term not in generic]
            for finding in self.analysis.findings:
                text = " ".join([finding.title, finding.category, finding.component_id or "", *finding.files]).lower()
                if terms and any(term in text for term in terms):
                    target_finding = finding
                    break
        files = target_finding.files if target_finding and target_finding.files else self.last_files
        if not files and self.last_component:
            files = self.last_component.files[:12]
        if not files:
            return "No file evidence selected yet. Ask `/risks` or a risk/refactor question first."
        self.last_files = list(files)
        if target_finding:
            self.last_finding = target_finding
            self.last_component = self._component_for_finding(target_finding)
        lines = ["Files indicating current smell:"]
        if target_finding:
            lines.append(f"Smell: {target_finding.title}")
            lines.append(f"Why: {target_finding.explanation}")
        for file in files[:20]:
            lines.append(f"- {file}")
        if len(files) > 20:
            lines.append(f"... {len(files) - 20} more")
        return "\n".join(lines)

    def _component_for_finding(self, finding: DesignFinding | None) -> Component | None:
        if finding is None or finding.component_id is None:
            return None
        return self.analysis.component_by_id.get(finding.component_id)

    @staticmethod
    def _asks_for_smell_files(lowered: str) -> bool:
        file_words = any(word in lowered for word in ["file", "files", "where", "show me"])
        smell_words = any(word in lowered for word in ["smell", "risk", "problem", "issue", "those", "that"])
        return file_words and smell_words

    def _match_component_or_file(self, prompt: str) -> Component | None:
        lowered = prompt.lower()
        component_by_id = self.analysis.component_by_id
        for component in self.analysis.components:
            if component.id.lower() in lowered or component.name.lower() in lowered:
                return component
        for file in self.analysis.files:
            if file.path.lower() in lowered or Path(file.path).name.lower() in lowered:
                return component_by_id.get(file.component_id)
        tokens = [token for token in re.split(r"\W+", lowered) if len(token) > 2]
        for component in self.analysis.components:
            if all(token in component.name.lower() or token in component.id.lower() for token in tokens[-2:]):
                return component
        return None

    def _transitive_dependents(self, component: Component) -> list[str]:
        by_id = self.analysis.component_by_id
        return _walk(component.id, lambda cid: by_id[cid].dependents if cid in by_id else [])

    def _transitive_dependencies(self, component: Component) -> list[str]:
        by_id = self.analysis.component_by_id
        return _walk(component.id, lambda cid: by_id[cid].dependencies if cid in by_id else [])


def _walk(start: str, next_ids) -> list[str]:
    seen: set[str] = set()
    queue = list(next_ids(start))
    while queue:
        item = queue.pop(0)
        if item in seen or item == start:
            continue
        seen.add(item)
        queue.extend(next_ids(item))
    return sorted(seen)


def _principle(category: str) -> str:
    if "coupling" in category:
        return "Dependency Inversion and low coupling."
    if "cohesion" in category or "god" in category:
        return "Single Responsibility Principle and high cohesion."
    if "circular" in category or "layer" in category:
        return "Layered architecture and stable dependency direction."
    return "Maintainability, modularity, and evolvability."
