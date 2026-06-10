from __future__ import annotations

import json
from pathlib import Path

from archpilot.diagram import mermaid_diagram
from archpilot.model import RepositoryAnalysis, artifact_dir


def write_artifacts(repo: Path, analysis: RepositoryAnalysis) -> dict[str, Path]:
    out = artifact_dir(repo)
    out.mkdir(parents=True, exist_ok=True)
    (out / "adrs").mkdir(exist_ok=True)

    paths = {
        "analysis": out / "analysis.json",
        "graph": out / "architecture_graph.json",
        "health": out / "health_report.json",
        "summary": out / "summary.md",
        "diagram": out / "diagram.mmd",
        "graph_markdown": out / "graph.md",
        "graph_html": out / "graph.html",
        "llm_insights": out / "llm_insights.json",
    }
    paths["analysis"].write_text(json.dumps(analysis.to_dict(), indent=2), encoding="utf-8")
    paths["graph"].write_text(
        json.dumps(
            {
                "nodes": analysis.graph.nodes,
                "edges": [edge.__dict__ for edge in analysis.graph.edges],
            },
            indent=2,
        ),
        encoding="utf-8",
    )
    paths["health"].write_text(
        json.dumps(
            {
                "repository": analysis.repository,
                "health_score": analysis.health_score,
                "top_design_risks": [finding.__dict__ for finding in analysis.findings],
            },
            indent=2,
        ),
        encoding="utf-8",
    )
    paths["summary"].write_text(summary_markdown(analysis), encoding="utf-8")
    paths["diagram"].write_text(mermaid_diagram(analysis), encoding="utf-8")
    write_graph_visualizations(analysis)
    return paths


def summary_markdown(analysis: RepositoryAnalysis) -> str:
    top_components = sorted(analysis.components, key=lambda item: item.metrics.get("lines", 0), reverse=True)[:10]
    top_findings = analysis.findings[:10]
    lines = [
        f"# ArchPilot Summary: {analysis.repository}",
        "",
        analysis.summary,
        "",
        f"Architecture health score: **{analysis.health_score}/100**",
        "",
        "## Main Components",
    ]
    for component in top_components:
        lines.append(
            f"- **{component.name}** (`{component.id}`): {component.responsibility} "
            f"{component.metrics.get('file_count')} files, {component.metrics.get('lines')} lines."
        )
    lines.extend(["", "## Top Design Risks"])
    if not top_findings:
        lines.append("- No major deterministic findings.")
    for finding in top_findings:
        evidence = "; ".join(finding.evidence[:2])
        lines.append(f"- **{finding.severity.upper()} {finding.category}**: {finding.title}. {evidence}")
    if analysis.llm:
        lines.extend(["", "## LLM Architecture Insights", "", analysis.llm.get("architecture_summary", "")])
        recommendations = analysis.llm.get("design_recommendations", [])
        if recommendations:
            lines.extend(["", "### LLM Recommendations"])
            for item in recommendations[:6]:
                lines.append(f"- {item}")
    lines.extend(["", "## Mermaid Diagram", "", "```mermaid", *mermaid_diagram(analysis).splitlines(), "```", ""])
    return "\n".join(lines)


def load_analysis(repo: Path) -> RepositoryAnalysis:
    path = artifact_dir(repo) / "analysis.json"
    if not path.exists():
        raise FileNotFoundError(f"Missing {path}. Run `archpilot analyze {repo}` first.")
    return RepositoryAnalysis.from_dict(json.loads(path.read_text(encoding="utf-8")))


def write_graph_visualizations(analysis: RepositoryAnalysis) -> dict[str, Path]:
    out = artifact_dir(Path(analysis.root))
    out.mkdir(parents=True, exist_ok=True)
    paths = {
        "markdown": out / "graph.md",
        "html": out / "graph.html",
    }
    diagram = mermaid_diagram(analysis)
    paths["markdown"].write_text(_graph_markdown(analysis, diagram), encoding="utf-8")
    paths["html"].write_text(_graph_html(analysis, diagram), encoding="utf-8")
    return paths


def _graph_markdown(analysis: RepositoryAnalysis, diagram: str) -> str:
    lines = [
        f"# Architecture Graph: {analysis.repository}",
        "",
        f"Health score: **{analysis.health_score}/100**",
        "",
        "Open `graph.html` for browser rendering, or paste this Mermaid graph into any Mermaid viewer.",
        "",
        "```mermaid",
        *diagram.splitlines(),
        "```",
        "",
        "## Top Components",
    ]
    for component in sorted(analysis.components, key=lambda item: item.metrics.get("lines", 0), reverse=True)[:15]:
        lines.append(
            f"- `{component.id}`: {component.metrics.get('code_file_count', component.metrics.get('file_count'))} code files, "
            f"{component.metrics.get('lines')} lines, fan-in {component.metrics.get('fan_in')}, fan-out {component.metrics.get('fan_out')}"
        )
    lines.extend(["", "## Top Risks"])
    for finding in analysis.findings[:10]:
        files = ", ".join(f"`{file}`" for file in finding.files[:3])
        lines.append(f"- **{finding.severity.upper()}** {finding.title}. {files}")
    return "\n".join(lines) + "\n"


def _graph_html(analysis: RepositoryAnalysis, diagram: str) -> str:
    risks = "\n".join(
        f"<li><strong>{finding.severity.upper()}</strong> {finding.title}</li>" for finding in analysis.findings[:8]
    )
    components = "\n".join(
        "<tr>"
        f"<td>{component.id}</td>"
        f"<td>{component.metrics.get('code_file_count', component.metrics.get('file_count'))}</td>"
        f"<td>{component.metrics.get('lines')}</td>"
        f"<td>{component.metrics.get('fan_in')}</td>"
        f"<td>{component.metrics.get('fan_out')}</td>"
        "</tr>"
        for component in sorted(analysis.components, key=lambda item: item.metrics.get("lines", 0), reverse=True)[:20]
    )
    return f"""<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>ArchPilot Graph: {analysis.repository}</title>
  <style>
    body {{ font-family: ui-sans-serif, system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; margin: 0; color: #1f2937; background: #f8fafc; }}
    header {{ padding: 24px 32px; background: #111827; color: #f9fafb; }}
    main {{ padding: 24px 32px; display: grid; gap: 24px; }}
    section {{ background: #fff; border: 1px solid #e5e7eb; border-radius: 8px; padding: 18px; }}
    table {{ border-collapse: collapse; width: 100%; font-size: 14px; }}
    th, td {{ border-bottom: 1px solid #e5e7eb; padding: 8px; text-align: left; }}
    .score {{ font-size: 24px; font-weight: 700; }}
    .mermaid {{ overflow: auto; }}
  </style>
</head>
<body>
  <header>
    <h1>ArchPilot Architecture Graph: {analysis.repository}</h1>
    <div class="score">Health score: {analysis.health_score}/100</div>
  </header>
  <main>
    <section>
      <h2>Component Graph</h2>
      <pre class="mermaid">
{diagram}
      </pre>
    </section>
    <section>
      <h2>Top Components</h2>
      <table>
        <thead><tr><th>Component</th><th>Code files</th><th>Lines</th><th>Fan-in</th><th>Fan-out</th></tr></thead>
        <tbody>{components}</tbody>
      </table>
    </section>
    <section>
      <h2>Top Risks</h2>
      <ul>{risks}</ul>
    </section>
  </main>
  <script type="module">
    import mermaid from "https://cdn.jsdelivr.net/npm/mermaid@10/dist/mermaid.esm.min.mjs";
    mermaid.initialize({{ startOnLoad: true, theme: "default" }});
  </script>
</body>
</html>
"""
