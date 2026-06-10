from __future__ import annotations

import argparse
import os
import sys
import webbrowser
from pathlib import Path

from archpilot import __version__
from archpilot.agent_chat import agent_answer
from archpilot.analyzer import analyze_repository
from archpilot.adr import generate_adr
from archpilot.chat import ArchitectureChat
from archpilot.llm import DEFAULT_MODEL, load_openrouter_config
from archpilot.llm_workflow import (
    generate_architecture_insights,
    generate_llm_adr,
    generate_llm_refactor,
    record_llm_error,
)
from archpilot.model import artifact_dir
from archpilot.render import load_analysis, write_artifacts
from archpilot.render import write_graph_visualizations


class Style:
    HIGHLIGHT = "\033[96m"
    DIM = "\033[90m"
    OK = "\033[92m"
    WARN = "\033[93m"
    BAD = "\033[91m"
    BOLD = "\033[1m"
    RESET = "\033[0m"


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        if args.command == "analyze":
            return cmd_analyze(args)
        if args.command == "demo":
            return cmd_demo(args)
        if args.command == "chat":
            return cmd_chat(args)
        if args.command == "show" and args.show_command == "diagram":
            return cmd_show_diagram(args)
    except Exception as exc:
        print(f"{Style.BAD}{Style.BOLD}Error:{Style.RESET} {exc}", file=sys.stderr)
        return 1
    parser.print_help()
    return 1


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="archpilot", description="AI-style software architecture intelligence agent")
    parser.add_argument("--version", action="version", version=f"ArchPilot {__version__}")
    sub = parser.add_subparsers(dest="command", required=True)

    analyze = sub.add_parser("analyze", help="Analyze a repository and write .archpilot artifacts")
    analyze.add_argument("repo", type=Path)
    add_llm_options(analyze)

    demo = sub.add_parser("demo", help="Run a presentation-friendly deterministic demo")
    demo.add_argument("repo", type=Path)
    add_llm_options(demo)

    chat = sub.add_parser("chat", help="Interactive architecture chat")
    chat.add_argument("repo", type=Path)
    chat.add_argument("--question", "-q", help="Ask one question and exit")
    chat.add_argument("--llm", action="store_true", help="Use OpenRouter LLM after deterministic grounding")
    chat.add_argument("--model", default=DEFAULT_MODEL, help="OpenRouter model name")
    chat.add_argument("--api-key-file", type=Path, help="File containing OpenRouter API key")
    chat.add_argument("--llm-timeout", type=int, default=90, help="OpenRouter request timeout seconds")
    chat.add_argument("--llm-strict", action="store_true", help="Fail command if LLM call fails")
    chat.add_argument("--plain", action="store_true", help="Use plain line-based chat instead of full-screen TUI")

    show = sub.add_parser("show", help="Show generated artifact locations")
    show_sub = show.add_subparsers(dest="show_command", required=True)
    diagram = show_sub.add_parser("diagram", help="Print Mermaid diagram path and content")
    diagram.add_argument("repo", type=Path)
    return parser


def add_llm_options(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--llm", action="store_true", help="Use OpenRouter LLM workflow")
    parser.add_argument("--model", default=DEFAULT_MODEL, help="OpenRouter model name")
    parser.add_argument("--api-key-file", type=Path, help="File containing OpenRouter API key")
    parser.add_argument("--llm-timeout", type=int, default=90, help="OpenRouter request timeout seconds")
    parser.add_argument("--llm-strict", action="store_true", help="Fail command if LLM call fails")


def cmd_analyze(args: argparse.Namespace) -> int:
    analysis, paths = analyze_and_write(args.repo, args)
    print_header("ArchPilot Analysis")
    print(f"Repository: {analysis.repository}")
    print(f"Components: {len(analysis.components)}")
    print(f"Health score: {_score(analysis.health_score)}")
    print(f"Artifacts: {paths['analysis'].parent}")
    print(f"Diagram: {paths['diagram']}")
    if args.llm:
        print(f"LLM: {args.model}")
        print("Grounding facts: analysis.json + architecture_graph.json + health_report.json")
        if analysis.llm:
            print(f"LLM answer saved: {paths['llm_insights']}")
    if analysis.findings:
        print("\nTop risks:")
        for finding in analysis.findings[:5]:
            print(f"- {finding.severity.upper()} {finding.title}")
    return 0


def cmd_demo(args: argparse.Namespace) -> int:
    analysis, paths = analyze_and_write(args.repo, args)
    chat = ArchitectureChat(analysis)
    print_header("ArchPilot Demo")
    print(f"1. Repository detected: {analysis.repository}")
    print(f"2. Main components found: {len(analysis.components)}")
    for component in sorted(analysis.components, key=lambda c: c.metrics.get("lines", 0), reverse=True)[:5]:
        print(f"   - {component.name}: {component.metrics.get('file_count')} files")
    print(f"3. Architecture health score: {_score(analysis.health_score)}")
    print("4. Top design risks:")
    for finding in analysis.findings[:5]:
        print(f"   - {finding.severity.upper()} {finding.title}")
    if not analysis.findings:
        print("   - No critical deterministic risks found")
    print(f"5. Architecture diagram: {paths['diagram']}")
    if args.llm:
        print(f"LLM: {args.model}")
        print("Grounding facts: analysis.json + architecture_graph.json + health_report.json")
        if analysis.llm:
            print(f"LLM answer saved: {paths['llm_insights']}")
    print("\n6. Architecture explanation:")
    if args.llm and analysis.llm.get("architecture_summary"):
        print(analysis.llm["architecture_summary"])
    else:
        print(chat.answer("explain the architecture"))
    target = (
        chat.last_finding.component_id
        if chat.last_finding and chat.last_finding.component_id
        else analysis.components[0].id
        if analysis.components
        else "root"
    )
    print("\n7. Blast radius example:")
    print(chat.answer(f"what is the blast radius of changing {target}?"))
    print("\n8. Refactor recommendation:")
    llm_config = _llm_config(args, analysis) if args.llm else None
    if llm_config:
        try:
            refactor, _ = generate_llm_refactor(analysis, chat.last_finding, llm_config)
            print(refactor)
        except Exception as exc:
            record_llm_error(analysis, "refactor", args.model, "demo refactor", exc)
            if args.llm_strict:
                raise
            print(chat.answer("recommend a refactor for the riskiest component"))
    else:
        print(chat.answer("recommend a refactor for the riskiest component"))
    print("\n9. ADR generated:")
    adr_path = (
        generate_llm_adr(analysis, "that refactor", chat.last_finding, llm_config)
        if llm_config
        else generate_adr(analysis, topic="that refactor", finding=chat.last_finding)
    )
    print(adr_path)
    return 0


def cmd_chat(args: argparse.Namespace) -> int:
    analysis = load_analysis(args.repo.resolve())
    chat = ArchitectureChat(analysis)
    llm_config = _chat_llm_config(args, analysis)
    if args.question:
        slash_result = _handle_slash_command(args.question, args, analysis, chat, llm_config)
        if slash_result == "__exit__":
            return 0
        if slash_result is not None:
            if isinstance(slash_result, tuple):
                print("Scan complete.")
            else:
                print(slash_result)
            return 0
        if args.llm and "adr" in args.question.lower():
            path = generate_llm_adr(analysis, args.question, chat.last_finding, llm_config)
            print(f"ADR generated: {path}")
            return 0
        answer = agent_answer(analysis, args.question, llm_config) if llm_config else chat.answer(args.question)
        if answer != "__exit__":
            print(answer)
        return 0

    if not args.plain and sys.stdin.isatty() and sys.stdout.isatty():
        from archpilot.tui import run_tui

        return run_tui(args, analysis, chat, llm_config)

    print_header("ArchPilot Chat")
    mode = f"LLM agent loaded: {args.model}" if llm_config else "Deterministic artifact mode. Pass --llm or add api-key.txt for model chat."
    print(f"Architecture model loaded. {mode} Type `/help` for commands, `/exit` to quit.")
    while True:
        try:
            prompt = input(f"{Style.HIGHLIGHT}archpilot>{Style.RESET} ")
        except EOFError:
            print()
            return 0
        slash_result = _handle_slash_command(prompt, args, analysis, chat, llm_config)
        if slash_result == "__exit__":
            return 0
        if slash_result is not None:
            if isinstance(slash_result, tuple):
                analysis, chat = slash_result
            else:
                print(slash_result)
            continue

        answer = agent_answer(analysis, prompt, llm_config) if llm_config else chat.answer(prompt)
        if answer == "__exit__":
            return 0
        if llm_config and "adr" in prompt.lower():
            path = generate_llm_adr(analysis, prompt, chat.last_finding, llm_config)
            print(f"ADR generated: {path}")
            continue
        if answer:
            print(answer)


def _handle_slash_command(
    prompt: str,
    args: argparse.Namespace,
    analysis: RepositoryAnalysis,
    chat: ArchitectureChat,
    llm_config,
):
    text = prompt.strip()
    if not text.startswith("/"):
        return None
    command, _, rest = text.partition(" ")
    command = command.lower()
    rest = rest.strip()

    if command in {"/exit", "/quit", "/q"}:
        return "__exit__"
    if command in {"/help", "/h", "/?"}:
        return chat.help()
    if command in {"/summary", "/explain"}:
        return analysis.llm.get("architecture_summary") if args.llm and analysis.llm else chat.explain()
    if command in {"/components", "/component"}:
        return chat.components()
    if command in {"/risks", "/risk", "/health"}:
        return chat.risks()
    if command in {"/smells", "/smell-files", "/evidence"}:
        return chat.smell_files(rest)
    if command in {"/blast", "/impact"}:
        return chat.blast_radius(rest)
    if command == "/refactor":
        if llm_config:
            try:
                refactor, _ = generate_llm_refactor(analysis, chat.last_finding, llm_config)
                return refactor
            except Exception as exc:
                record_llm_error(analysis, "refactor", args.model, "/refactor", exc)
                if args.llm_strict:
                    raise
        return chat.refactor()
    if command == "/adr":
        path = (
            generate_llm_adr(analysis, rest or "that refactor", chat.last_finding, llm_config)
            if llm_config
            else generate_adr(analysis, topic=rest or "that refactor", finding=chat.last_finding)
        )
        return f"ADR generated: {path}"
    if command == "/graph":
        paths = write_graph_visualizations(analysis)
        return "\n".join(
            [
                f"Mermaid: {artifact_dir(Path(analysis.root)) / 'diagram.mmd'}",
                f"Markdown: {paths['markdown']}",
                f"HTML: {paths['html']}",
                "Open HTML in browser for visual graph.",
            ]
        )
    if command == "/open" and rest.lower() == "graph":
        paths = write_graph_visualizations(analysis)
        opened = webbrowser.open(paths["html"].resolve().as_uri())
        return f"Graph HTML: {paths['html']}\nBrowser opened: {opened}"
    if command == "/files":
        return _component_files(analysis, rest) if rest else chat.smell_files(rest)
    if command == "/scan":
        new_analysis, paths = analyze_and_write(args.repo, args)
        new_chat = ArchitectureChat(new_analysis)
        print(f"Scan complete. Artifacts: {paths['analysis'].parent}")
        print(f"Graph HTML: {paths['graph_html']}")
        return new_analysis, new_chat
    return f"Unknown slash command: {command}\n\n{chat.help()}"


def cmd_show_diagram(args: argparse.Namespace) -> int:
    path = args.repo.resolve() / ".archpilot" / "diagram.mmd"
    if not path.exists():
        raise FileNotFoundError(f"Missing {path}. Run `archpilot analyze {args.repo}` first.")
    print(f"Diagram: {path}\n")
    print(path.read_text(encoding="utf-8"))
    return 0


def _component_files(analysis: RepositoryAnalysis, target: str) -> str:
    if not target:
        return "Usage: /files <component-id-or-name>"
    lowered = target.lower()
    for component in analysis.components:
        if component.id.lower() == lowered or component.name.lower() == lowered or lowered in component.id.lower():
            lines = [f"Files for {component.name} (`{component.id}`):"]
            lines.extend(f"- {file}" for file in component.files[:80])
            if len(component.files) > 80:
                lines.append(f"... {len(component.files) - 80} more")
            return "\n".join(lines)
    return f"No component matched: {target}"


def analyze_and_write(repo: Path, args: argparse.Namespace | None = None):
    repo = repo.resolve()
    print(f"{Style.DIM}Analyzing {repo}...{Style.RESET}", file=sys.stderr)
    analysis = analyze_repository(repo)
    if args is not None and getattr(args, "llm", False):
        llm_config = _llm_config(args, analysis)
        try:
            print(f"{Style.DIM}LLM: {args.model}{Style.RESET}", file=sys.stderr)
            print(
                f"{Style.DIM}Grounding facts: analysis.json + architecture_graph.json + health_report.json{Style.RESET}",
                file=sys.stderr,
            )
            generate_architecture_insights(analysis, llm_config)
        except Exception as exc:
            record_llm_error(analysis, "architecture_insights", args.model, "analyze", exc)
            if getattr(args, "llm_strict", False):
                raise
    paths = write_artifacts(repo, analysis)
    return analysis, paths


def _llm_config(args: argparse.Namespace, analysis: RepositoryAnalysis):
    key_file = args.api_key_file or Path(analysis.root).parent / "api-key.txt"
    return load_openrouter_config(key_file, args.model, args.llm_timeout)


def _chat_llm_config(args: argparse.Namespace, analysis: RepositoryAnalysis):
    key_file = args.api_key_file or Path(analysis.root).parent / "api-key.txt"
    has_key = bool(os.environ.get("OPENROUTER_API_KEY", "").strip()) or key_file.exists()
    if args.llm or has_key:
        config = load_openrouter_config(key_file, args.model, args.llm_timeout)
        args.llm = True
        return config
    return None


def print_header(title: str) -> None:
    print(f"{Style.BOLD}{Style.HIGHLIGHT}{title}{Style.RESET}")


def _score(value: int) -> str:
    color = Style.OK if value >= 80 else Style.WARN if value >= 60 else Style.BAD
    return f"{color}{value}/100{Style.RESET}"


if __name__ == "__main__":
    raise SystemExit(main())
