"""Copy rules for E18: forbidden words, em dashes, all-caps labels and
Title Case labels on any screen or in any `--help`.

Engine names are allowed only in an engine-name context: the launcher's
engine chooser and rail, and the engine list line of `govrun launch --help`
(the caller says which lines are that context)."""
import re

FORBIDDEN = ["firewall", "Mission Control"]
# Other harnesses' names: copy only outside an engine-name context.
ENGINE_NAMES = ["Claude Code", "Codex", "Copilot", "Cursor", "Aider", "OpenCode"]
# Engine ids as the launcher lists them (lower case) count as engine names too.
ENGINE_IDS = ["claude-code", "codex", "gemini", "opencode", "aider", "cursor", "copilot"]
ACRONYMS = {"API", "CLI", "URL", "PTY", "TUI", "HTTP", "JSON", "TOML", "OSC", "CJK", "RSS", "CPU", "MB", "GB"}
# Proper nouns a Title Case check must not count as a capitalised label word.
PROPER = {"GovRun", "SecureVector", "Anthropic", "OpenAI", "Ollama", "Google", "Enter", "Esc", "Tab", "Ctrl",
          "Shift", "Alt", "PgUp", "PgDn", "Up", "Down", "Claude", "Linux", "Windows", "macOS", "Gemini", "Kimi",
          "MiniMax", "Moonshot", "Rust", "Python", "Node", "Ctrl-C", "Ctrl-G", "Ctrl-J", "Shift-Enter",
          "Alt-Enter", "Up/Down", "JetBrains", "Mono", "Iosevka", "SecureVector's", "OpenAI-compatible", "GPT"}
EM_DASH = "—"
CAPS = re.compile(r"\b[A-Z]{4,}\b")


MODEL_ID = re.compile(r"[\w.]+(?:[-/:][\w.]+)+")


def without_model_ids(line):
    """Blank every model id that carries an engine id (`opencode/big-pickle`,
    `gpt-5-codex`): a model id is not copy naming another harness. An
    engine id on its own (`claude-code`) stays."""
    def blank(m):
        low = m.group(0).lower()
        if low not in ENGINE_IDS and any(i in low for i in ENGINE_IDS):
            return " " * len(m.group(0))
        return m.group(0)
    return MODEL_ID.sub(blank, line)


def forbidden_hits(line, engine_context=False):
    """Forbidden words on a line (case-insensitive for plain words, exact
    for names). Engine names pass on an engine-name line and inside a model
    id."""
    hits = [w for w in FORBIDDEN if w.lower() in line.lower()]
    line = without_model_ids(line)
    if not engine_context:
        hits += [w for w in ENGINE_NAMES if re.search(rf"(?<![\w-]){re.escape(w)}(?![\w-])", line, re.I)]
    return hits


def engine_names_in(line):
    """The distinct engines a line names (a display name and its id count once)."""
    low = line.lower()
    keys = {w.lower().replace(" ", "-") for w in ENGINE_NAMES if w.lower() in low}
    keys |= {i for i in ENGINE_IDS if re.search(rf"(?<![\w-]){re.escape(i)}(?![\w-])", low)}
    return sorted(keys)


def engine_list_line(line):
    """A line that lists engines (two or more names or ids): the engine
    list of `govrun launch --help` or a chooser row."""
    return len(set(engine_names_in(line))) >= 2


def em_dashes(line):
    return line.count(EM_DASH)


METAVAR = re.compile(r"<[A-Z_]+>|\[[A-Z_]+\]")


def caps_labels(line):
    """All-caps words of 4+ letters that are not allowed acronyms. A `--help`
    argument placeholder (`<MODEL>`, `[OPTIONS]`) is the command-line
    convention, not a label."""
    return [w for w in CAPS.findall(METAVAR.sub("", line)) if w not in ACRONYMS]


def title_case(line):
    """Runs of 3+ capitalised words that are not proper nouns (a Title Case
    label like `Pick A Model`). Sentence case has one capital at the start."""
    out = []
    for seg in re.split(r"\s{2,}|·|│|:|\|", line):
        words = [w for w in re.findall(r"[A-Za-z][\w'/-]*", seg)]
        run = [w for w in words if w[0].isupper() and w not in PROPER and not w.isupper()]
        if len(words) >= 3 and len(run) >= 3 and len(run) == len(words):
            out.append(seg.strip())
    return out


def scan(text, engine_lines=()):
    """Every copy problem in `text`: a list of (rule, line, detail)."""
    problems = []
    engine_lines = set(engine_lines)
    for i, line in enumerate(text.splitlines()):
        for w in forbidden_hits(line, i in engine_lines):
            problems.append(("forbidden", line.strip(), w))
        if em_dashes(line):
            problems.append(("em dash", line.strip(), EM_DASH))
        for w in caps_labels(line):
            problems.append(("all caps", line.strip(), w))
        for seg in title_case(line):
            problems.append(("title case", line.strip(), seg))
    return problems
