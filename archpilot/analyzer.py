from __future__ import annotations

import ast
import json
import re
from collections import Counter, defaultdict
from pathlib import Path

from archpilot.health import evaluate_health
from archpilot.model import ArchitectureGraph, Component, FileAnalysis, GraphEdge, RepositoryAnalysis, Symbol

IGNORE_DIRS = {
    ".archpilot",
    ".cache",
    ".git",
    ".hg",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".tox",
    ".venv",
    "__pycache__",
    "build",
    "coverage",
    "dist",
    "node_modules",
    "target",
    "vendor",
}
SOURCE_ROOTS = {"src", "lib", "app"}
COLLECTION_ROOTS = {"apps", "packages", "services"}
LANGUAGE_BY_SUFFIX = {
    ".py": "python",
    ".ts": "typescript",
    ".tsx": "typescript",
    ".js": "javascript",
    ".jsx": "javascript",
    ".mjs": "javascript",
    ".cjs": "javascript",
}
TEXT_SUFFIXES = set(LANGUAGE_BY_SUFFIX) | {".md", ".toml", ".json", ".yaml", ".yml", ".txt", ".css", ".html"}

TS_IMPORT_RE = re.compile(
    r"""(?:import|export)\s+(?:[^'"]*?\s+from\s+)?["']([^"']+)["']|require\(\s*["']([^"']+)["']\s*\)"""
)
TS_SYMBOL_RE = re.compile(
    r"""^\s*(?:export\s+)?(?:default\s+)?(?:async\s+)?(?:class|interface|type|function|const|let|var)\s+([A-Za-z_$][\w$]*)""",
    re.MULTILINE,
)
TS_METHOD_RE = re.compile(r"""^\s*(?:async\s+)?([A-Za-z_$][\w$]*)\s*\([^)]*\)\s*\{""", re.MULTILINE)


def analyze_repository(repo: Path) -> RepositoryAnalysis:
    repo = repo.resolve()
    if not repo.exists() or not repo.is_dir():
        raise ValueError(f"Repository path does not exist: {repo}")

    files = _collect_files(repo)
    module_index = _build_module_index(repo, files)
    analyzed_files = [_analyze_file(repo, path, module_index) for path in files]
    components = _build_components(repo, analyzed_files)
    graph = _build_graph(components)
    findings, score = evaluate_health(components, analyzed_files, graph)
    summary = _summarize(repo, components, findings, score)

    return RepositoryAnalysis(
        repository=repo.name,
        root=str(repo),
        generated_by="ArchPilot deterministic analyzer",
        languages=dict(Counter(file.language for file in analyzed_files)),
        components=components,
        files=analyzed_files,
        graph=graph,
        findings=findings,
        health_score=score,
        summary=summary,
    )


def _collect_files(repo: Path) -> list[Path]:
    result: list[Path] = []
    for path in repo.rglob("*"):
        if not path.is_file():
            continue
        rel = path.relative_to(repo)
        if any(part in IGNORE_DIRS for part in rel.parts):
            continue
        if path.suffix not in TEXT_SUFFIXES:
            continue
        if _is_binary(path):
            continue
        result.append(path)
    return sorted(result)


def _is_binary(path: Path) -> bool:
    try:
        chunk = path.read_bytes()[:2048]
    except OSError:
        return True
    return b"\0" in chunk


def _build_module_index(repo: Path, files: list[Path]) -> dict[str, str]:
    index: dict[str, str] = {}
    for path in files:
        rel = path.relative_to(repo).as_posix()
        if path.name == "package.json":
            try:
                name = json.loads(path.read_text(encoding="utf-8")).get("name")
            except (OSError, json.JSONDecodeError):
                name = None
            if isinstance(name, str) and name:
                index[name] = Path(rel).parent.as_posix()
            continue
        stem = Path(rel).with_suffix("").as_posix()
        dotted = stem.replace("/", ".")
        index[dotted] = rel
        parts = Path(rel).parts
        if parts and parts[0] in SOURCE_ROOTS and len(parts) > 1:
            index[".".join(Path(*parts[1:]).with_suffix("").parts)] = rel
        if path.name == "__init__.py":
            index[dotted.removesuffix(".__init__")] = rel
    return index


def _analyze_file(repo: Path, path: Path, module_index: dict[str, str]) -> FileAnalysis:
    rel = path.relative_to(repo).as_posix()
    language = LANGUAGE_BY_SUFFIX.get(path.suffix, "text")
    text = path.read_text(encoding="utf-8", errors="replace")
    imports: list[str]
    symbols: list[Symbol]
    if language == "python":
        imports, symbols = _analyze_python(rel, text)
    elif language in {"typescript", "javascript"}:
        imports, symbols = _analyze_ts_js(rel, text)
    else:
        imports, symbols = [], []

    local_dependencies = sorted(
        dep for dep in {_resolve_import(repo, rel, item, module_index) for item in imports} if dep is not None
    )
    return FileAnalysis(
        path=rel,
        language=language,
        component_id=_component_id_for(rel),
        lines=len(text.splitlines()),
        imports=imports,
        local_dependencies=local_dependencies,
        symbols=symbols,
    )


def _analyze_python(rel: str, text: str) -> tuple[list[str], list[Symbol]]:
    try:
        tree = ast.parse(text)
    except SyntaxError:
        return [], []

    imports: list[str] = []
    symbols: list[Symbol] = []
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            imports.extend(alias.name for alias in node.names)
        elif isinstance(node, ast.ImportFrom):
            if node.module:
                imports.append("." * node.level + node.module)
            elif node.level:
                imports.append("." * node.level)
        elif isinstance(node, (ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef)):
            kind = "class" if isinstance(node, ast.ClassDef) else "function"
            symbols.append(
                Symbol(
                    name=node.name,
                    qualified_name=f"{Path(rel).with_suffix('').as_posix().replace('/', '.')}.{node.name}",
                    kind=kind,
                    file_path=rel,
                    line_start=node.lineno,
                    line_end=getattr(node, "end_lineno", node.lineno),
                )
            )
    return imports, sorted(symbols, key=lambda item: item.line_start)


def _analyze_ts_js(rel: str, text: str) -> tuple[list[str], list[Symbol]]:
    imports = [match.group(1) or match.group(2) for match in TS_IMPORT_RE.finditer(text)]
    symbols: list[Symbol] = []
    for match in TS_SYMBOL_RE.finditer(text):
        line = text.count("\n", 0, match.start()) + 1
        symbols.append(_symbol(rel, match.group(1), "symbol", line))
    for match in TS_METHOD_RE.finditer(text):
        name = match.group(1)
        if name not in {"if", "for", "while", "switch", "catch", "function"}:
            line = text.count("\n", 0, match.start()) + 1
            symbols.append(_symbol(rel, name, "method", line))
    seen: set[tuple[str, int]] = set()
    unique = []
    for item in sorted(symbols, key=lambda symbol: (symbol.line_start, symbol.name)):
        key = (item.name, item.line_start)
        if key not in seen:
            unique.append(item)
            seen.add(key)
    return imports, unique


def _symbol(rel: str, name: str, kind: str, line: int) -> Symbol:
    return Symbol(
        name=name,
        qualified_name=f"{Path(rel).with_suffix('').as_posix().replace('/', '.')}.{name}",
        kind=kind,
        file_path=rel,
        line_start=line,
        line_end=line,
    )


def _resolve_import(repo: Path, rel: str, import_name: str, module_index: dict[str, str]) -> str | None:
    if import_name.startswith("."):
        base = Path(rel).parent
        dots = len(import_name) - len(import_name.lstrip("."))
        target = import_name[dots:].lstrip("/")
        for _ in range(max(dots - 1, 0)):
            base = base.parent
        candidate_base = (base / target.replace(".", "/")).as_posix() if target else base.as_posix()
        return _resolve_local_path(repo, candidate_base)

    for key in sorted(module_index, key=len, reverse=True):
        if import_name == key or import_name.startswith(f"{key}/") or import_name.startswith(f"{key}."):
            return module_index[key]

    parts = import_name.split(".")
    for end in range(len(parts), 0, -1):
        key = ".".join(parts[:end])
        if key in module_index:
            return module_index[key]
    return None


def _resolve_local_path(repo: Path, candidate_base: str) -> str | None:
    candidates = [
        candidate_base,
        f"{candidate_base}.py",
        f"{candidate_base}.ts",
        f"{candidate_base}.tsx",
        f"{candidate_base}.js",
        f"{candidate_base}.jsx",
        f"{candidate_base}/index.ts",
        f"{candidate_base}/index.tsx",
        f"{candidate_base}/index.js",
        f"{candidate_base}/__init__.py",
    ]
    for candidate in candidates:
        path = repo / candidate
        if path.exists() and path.is_file():
            return Path(candidate).as_posix()
    return None


def _component_id_for(rel: str) -> str:
    parts = Path(rel).parts
    if not parts:
        return "root"
    if parts[0] in SOURCE_ROOTS and len(parts) > 1:
        return parts[1]
    if parts[0] in COLLECTION_ROOTS and len(parts) > 1:
        return f"{parts[0]}/{parts[1]}"
    if len(parts) == 1:
        return "root"
    return parts[0]


def _build_components(repo: Path, files: list[FileAnalysis]) -> list[Component]:
    grouped: dict[str, list[FileAnalysis]] = defaultdict(list)
    for file in files:
        grouped[file.component_id].append(file)

    components: list[Component] = []
    for component_id, component_files in sorted(grouped.items()):
        symbols = [symbol.qualified_name for file in component_files for symbol in file.symbols]
        file_paths = [file.path for file in component_files]
        components.append(
            Component(
                id=component_id,
                name=_display_name(component_id),
                path_roots=sorted({_root_for(component_id, path) for path in file_paths}),
                responsibility=_infer_responsibility(component_id, file_paths, symbols),
                files=file_paths,
                symbols=symbols[:80],
                metrics={
                    "file_count": len(file_paths),
                    "code_file_count": sum(1 for file in component_files if file.language != "text"),
                    "symbol_count": len(symbols),
                    "lines": sum(file.lines for file in component_files if file.language != "text"),
                    "total_lines": sum(file.lines for file in component_files),
                    "languages": dict(Counter(file.language for file in component_files)),
                },
            )
        )

    file_to_component = {file.path: file.component_id for file in files}
    dependencies: dict[str, Counter[str]] = defaultdict(Counter)
    for file in files:
        for dep in file.local_dependencies:
            target_component = file_to_component.get(dep) or _component_id_for(dep)
            if target_component and target_component != file.component_id:
                dependencies[file.component_id][target_component] += 1

    component_by_id = {component.id: component for component in components}
    for source, targets in dependencies.items():
        if source not in component_by_id:
            continue
        component_by_id[source].dependencies = sorted(targets)
        for target in targets:
            if target in component_by_id:
                component_by_id[target].dependents.append(source)
    for component in components:
        component.dependents = sorted(set(component.dependents))
        component.metrics["fan_out"] = len(component.dependencies)
        component.metrics["fan_in"] = len(component.dependents)
    return components


def _root_for(component_id: str, path: str) -> str:
    parts = Path(path).parts
    if component_id == "root":
        return path
    if component_id.startswith("packages/") or component_id.startswith("services/") or component_id.startswith("apps/"):
        return "/".join(parts[:2])
    if parts and parts[0] in SOURCE_ROOTS and len(parts) > 1:
        return "/".join(parts[:2])
    return parts[0] if parts else path


def _display_name(component_id: str) -> str:
    return component_id.replace("/", " / ").replace("_", " ").replace("-", " ").title()


def _infer_responsibility(component_id: str, files: list[str], symbols: list[str]) -> str:
    terms = " ".join([component_id, *files[:8], *symbols[:8]]).lower()
    if any(word in terms for word in ["cli", "cmd", "command"]):
        return "Command-line interface and command orchestration."
    if any(word in terms for word in ["session", "agent", "chat", "llm"]):
        return "Agent/session orchestration and user interaction."
    if any(word in terms for word in ["api", "server", "route", "handler"]):
        return "HTTP/API boundary and request handling."
    if any(word in terms for word in ["model", "schema", "database", "storage"]):
        return "Domain data models, persistence, or schema management."
    if any(word in terms for word in ["test", "fixture"]):
        return "Tests, fixtures, and validation support."
    if any(word in terms for word in ["util", "common", "shared"]):
        return "Shared utilities and cross-cutting helpers."
    return "Repository module grouped by source ownership and local dependencies."


def _build_graph(components: list[Component]) -> ArchitectureGraph:
    nodes = [
        {
            "id": component.id,
            "name": component.name,
            "file_count": component.metrics["file_count"],
            "symbol_count": component.metrics["symbol_count"],
        }
        for component in components
    ]
    edges = [
        GraphEdge(source=component.id, target=target, weight=1)
        for component in components
        for target in component.dependencies
    ]
    return ArchitectureGraph(nodes=nodes, edges=edges)


def _summarize(repo: Path, components: list[Component], findings: list, score: int) -> str:
    risky = findings[0].title if findings else "no critical design risks detected"
    return (
        f"{repo.name} has {len(components)} architecture components with health score {score}/100. "
        f"Primary concern: {risky}."
    )
