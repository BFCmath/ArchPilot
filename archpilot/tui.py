from __future__ import annotations

import curses
import sys
import textwrap
import time
import webbrowser
from dataclasses import dataclass
from pathlib import Path

from archpilot.adr import generate_adr
from archpilot.agent_chat import agent_answer
from archpilot.analyzer import analyze_repository
from archpilot.chat import ArchitectureChat
from archpilot.llm_workflow import generate_architecture_insights, generate_llm_adr, generate_llm_refactor, record_llm_error
from archpilot.render import load_analysis, write_artifacts, write_graph_visualizations


@dataclass
class TuiMessage:
    role: str
    text: str
    created_at: float


def run_tui(args, analysis, chat: ArchitectureChat, llm_config=None) -> int:
    app = ArchPilotTui(args, analysis, chat, llm_config)
    return curses.wrapper(app.run)


class ArchPilotTui:
    def __init__(self, args, analysis, chat: ArchitectureChat, llm_config=None):
        self.args = args
        self.analysis = analysis
        self.chat = chat
        self.llm_config = llm_config
        self.messages = [
            TuiMessage(
                "system",
                (
                    f"Loaded {analysis.repository}: {len(analysis.components)} components, "
                    f"health {analysis.health_score}/100. Type /help for commands."
                ),
                time.time(),
            )
        ]
        self.input_text = ""
        self.scroll = 0
        self.status = "ready"
        self.running = True

    def run(self, stdscr) -> int:
        self.stdscr = stdscr
        curses.curs_set(1)
        curses.use_default_colors()
        curses.init_pair(1, curses.COLOR_CYAN, -1)
        curses.init_pair(2, curses.COLOR_GREEN, -1)
        curses.init_pair(3, curses.COLOR_YELLOW, -1)
        curses.init_pair(4, curses.COLOR_RED, -1)
        curses.init_pair(5, curses.COLOR_BLACK, curses.COLOR_WHITE)
        stdscr.keypad(True)
        curses.mousemask(curses.ALL_MOUSE_EVENTS | curses.REPORT_MOUSE_POSITION)
        while self.running:
            self.draw()
            key = stdscr.getch()
            self.handle_key(key)
        return 0

    def draw(self) -> None:
        self.stdscr.erase()
        height, width = self.stdscr.getmaxyx()
        if height < 8 or width < 40:
            self.stdscr.addnstr(0, 0, "Terminal too small for ArchPilot TUI", width - 1, curses.color_pair(4))
            self.stdscr.refresh()
            return

        self.draw_header(width)
        transcript_top = 2
        input_top = height - 4
        transcript_height = max(1, input_top - transcript_top)
        self.draw_transcript(transcript_top, transcript_height, width)
        self.draw_input(input_top, width)
        self.stdscr.refresh()

    def draw_header(self, width: int) -> None:
        title = f" ArchPilot  {self.analysis.repository}  health {self.analysis.health_score}/100 "
        mode = f" LLM {self.args.model} " if self.llm_config else " deterministic "
        self.stdscr.addnstr(0, 0, title.ljust(max(1, width - len(mode))), width - len(mode), curses.color_pair(5))
        self.stdscr.addnstr(0, max(0, width - len(mode)), mode, len(mode), curses.color_pair(5))
        self.stdscr.addnstr(
            1,
            0,
            " /help /scan /graph /open graph /risks /blast <target> /refactor /adr [topic] /exit ".ljust(width),
            width,
            curses.color_pair(1),
        )

    def draw_transcript(self, top: int, height: int, width: int) -> None:
        lines = self.transcript_lines(width)
        max_scroll = max(0, len(lines) - height)
        self.scroll = min(self.scroll, max_scroll)
        start = max(0, len(lines) - height - self.scroll)
        visible = lines[start : start + height]
        for idx, (text, color) in enumerate(visible):
            self.stdscr.addnstr(top + idx, 0, text.ljust(width), width, curses.color_pair(color))

    def draw_input(self, top: int, width: int) -> None:
        self.stdscr.hline(top, 0, curses.ACS_HLINE, width)
        status = f" {self.status} "
        self.stdscr.addnstr(top, 2, status, min(len(status), width - 4), curses.color_pair(3))
        prompt = "archpilot> "
        self.stdscr.addnstr(top + 1, 0, prompt, min(len(prompt), width), curses.color_pair(1))
        input_width = max(1, width - len(prompt) - 1)
        shown = self.input_text[-input_width:]
        self.stdscr.addnstr(top + 1, len(prompt), shown, input_width)
        hint = "Enter submit | PgUp/PgDn/↑↓/mouse scroll | Ctrl+C exit"
        lines = self.transcript_lines(width)
        max_scroll = max(0, len(lines) - max(1, top - 2))
        if max_scroll:
            hint += f" | scroll {self.scroll}/{max_scroll}"
        self.stdscr.addnstr(top + 2, 0, hint.ljust(width), width, curses.color_pair(3))
        self.stdscr.move(top + 1, min(width - 1, len(prompt) + len(shown)))

    def transcript_lines(self, width: int) -> list[tuple[str, int]]:
        result: list[tuple[str, int]] = []
        body_width = max(20, width - 4)
        for message in self.messages:
            color = {"user": 2, "assistant": 0, "system": 3, "error": 4}.get(message.role, 0)
            label = {"user": "You", "assistant": "ArchPilot", "system": "System", "error": "Error"}.get(
                message.role, message.role
            )
            result.append((f"{label}:", color))
            for para in message.text.splitlines() or [""]:
                wrapped = textwrap.wrap(para, body_width, replace_whitespace=False) or [""]
                result.extend((f"  {line}", color) for line in wrapped)
            result.append(("", 0))
        return result

    def handle_key(self, key: int) -> None:
        if key in (3, 4):
            self.running = False
            return
        if key in (curses.KEY_PPAGE,):
            self.scroll += 10
            return
        if key in (curses.KEY_NPAGE,):
            self.scroll = max(0, self.scroll - 10)
            return
        if key in (curses.KEY_UP,):
            self.scroll += 1
            return
        if key in (curses.KEY_DOWN,):
            self.scroll = max(0, self.scroll - 1)
            return
        if key == curses.KEY_HOME:
            self.scroll = 10**9
            return
        if key == curses.KEY_END:
            self.scroll = 0
            return
        if key == curses.KEY_MOUSE:
            self.handle_mouse()
            return
        if key in (curses.KEY_BACKSPACE, 127, 8):
            self.input_text = self.input_text[:-1]
            return
        if key in (10, 13):
            prompt = self.input_text.strip()
            self.input_text = ""
            if prompt:
                self.submit(prompt)
            return
        if key == curses.KEY_RESIZE:
            return
        if 32 <= key <= 126:
            self.input_text += chr(key)

    def submit(self, prompt: str) -> None:
        self.messages.append(TuiMessage("user", prompt, time.time()))
        if prompt.lower() in {"/exit", "/quit", "exit", "quit"}:
            self.running = False
            return
        self.status = "thinking..."
        self.draw()
        try:
            answer = self.handle_prompt(prompt)
            if answer == "__exit__":
                self.running = False
                return
            if answer:
                self.messages.append(TuiMessage("assistant", answer, time.time()))
            self.status = "ready"
            self.scroll = 0
        except Exception as exc:
            self.status = "error"
            self.messages.append(TuiMessage("error", str(exc), time.time()))

    def handle_prompt(self, prompt: str) -> str:
        if prompt.startswith("/"):
            return self.handle_slash(prompt)
        if self.llm_config:
            try:
                return agent_answer(self.analysis, prompt, self.llm_config)
            except Exception as exc:
                record_llm_error(self.analysis, "chat", self.args.model, prompt, exc)
                if self.args.llm_strict:
                    raise
        answer = self.chat.answer(prompt)
        if answer == "__exit__":
            return answer
        return answer

    def handle_slash(self, prompt: str) -> str:
        command, _, rest = prompt.partition(" ")
        command = command.lower()
        rest = rest.strip()
        if command in {"/help", "/h", "/?"}:
            return self.chat.help()
        if command in {"/summary", "/explain"}:
            return self.analysis.llm.get("architecture_summary") if self.llm_config and self.analysis.llm else self.chat.explain()
        if command in {"/components", "/component"}:
            return self.chat.components()
        if command in {"/risks", "/risk", "/health"}:
            return self.chat.risks()
        if command in {"/smells", "/smell-files", "/evidence"}:
            return self.chat.smell_files(rest)
        if command in {"/blast", "/impact"}:
            return self.chat.blast_radius(rest)
        if command == "/refactor":
            if self.llm_config:
                try:
                    text, _ = generate_llm_refactor(self.analysis, self.chat.last_finding, self.llm_config)
                    return text
                except Exception as exc:
                    record_llm_error(self.analysis, "refactor", self.args.model, "/refactor", exc)
                    if self.args.llm_strict:
                        raise
            return self.chat.refactor()
        if command == "/adr":
            path = (
                generate_llm_adr(self.analysis, rest or "that refactor", self.chat.last_finding, self.llm_config)
                if self.llm_config
                else generate_adr(self.analysis, topic=rest or "that refactor", finding=self.chat.last_finding)
            )
            return f"ADR generated: {path}"
        if command == "/graph":
            paths = write_graph_visualizations(self.analysis)
            return "\n".join(
                [
                    f"Mermaid: {Path(self.analysis.root) / '.archpilot' / 'diagram.mmd'}",
                    f"Markdown: {paths['markdown']}",
                    f"HTML: {paths['html']}",
                    "Open HTML in browser for visual graph.",
                ]
            )
        if command == "/open" and rest.lower() == "graph":
            paths = write_graph_visualizations(self.analysis)
            opened = webbrowser.open(paths["html"].resolve().as_uri())
            return f"Graph HTML: {paths['html']}\nBrowser opened: {opened}"
        if command == "/files":
            return self.component_files(rest) if rest else self.chat.smell_files(rest)
        if command == "/scan":
            repo = Path(self.analysis.root)
            self.status = "scanning..."
            self.draw()
            new_analysis = analyze_repository(repo)
            if self.llm_config:
                try:
                    generate_architecture_insights(new_analysis, self.llm_config)
                except Exception as exc:
                    record_llm_error(new_analysis, "architecture_insights", self.args.model, "/scan", exc)
                    if self.args.llm_strict:
                        raise
            paths = write_artifacts(repo, new_analysis)
            self.analysis = new_analysis
            self.chat = ArchitectureChat(new_analysis)
            return f"Scan complete.\nArtifacts: {paths['analysis'].parent}\nGraph HTML: {paths['graph_html']}"
        return f"Unknown command: {command}\n\n{self.chat.help()}"

    def handle_mouse(self) -> None:
        try:
            _, _x, _y, _z, bstate = curses.getmouse()
        except curses.error:
            return
        if bstate & getattr(curses, "BUTTON4_PRESSED", 0):
            self.scroll += 3
        elif bstate & getattr(curses, "BUTTON5_PRESSED", 0):
            self.scroll = max(0, self.scroll - 3)

    def component_files(self, target: str) -> str:
        if not target:
            return "Usage: /files <component-id-or-name>"
        lowered = target.lower()
        for component in self.analysis.components:
            if component.id.lower() == lowered or component.name.lower() == lowered or lowered in component.id.lower():
                lines = [f"Files for {component.name} (`{component.id}`):"]
                lines.extend(f"- {file}" for file in component.files[:80])
                if len(component.files) > 80:
                    lines.append(f"... {len(component.files) - 80} more")
                return "\n".join(lines)
        return f"No component matched: {target}"
