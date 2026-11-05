//! Tool definitions the provider sends to the model: names, short
//! descriptions that state each limit, and tight input schemas.

use govrun_provider::ToolSpec;
use serde_json::{Value, json};

use crate::Limits;

/// One paragraph explaining the TOON notation that structured results use.
/// It goes once into the stable prefix beside the tool specs; the specs
/// themselves do not repeat it. Byte-stable.
pub const LEGEND: &str = govrun_toon::LEGEND;

fn spec(name: &str, description: String, properties: Value, required: &[&str]) -> ToolSpec {
    ToolSpec {
        name: name.to_string(),
        description,
        input_schema: json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        }),
        cache: true,
    }
}

/// The system line a vision model gets beside the tool rules.
pub const SEES_IMAGES_LINE: &str = "You can see images: read an image file in the workspace, or the user attaches one with @image or by pasting.";

/// Tells the model, in the `read` description, whether image files come
/// back as images. Applied per request, as the model can change.
pub fn note_images(specs: &mut [ToolSpec], vision: bool) {
    let note = if vision {
        "Image files (png, jpeg, gif, webp) are returned as images you can see."
    } else {
        "Image files are not readable on this model."
    };
    for s in specs.iter_mut().filter(|s| s.name == "read") {
        s.description = format!("{} {note}", s.description);
    }
}

pub fn read(l: &Limits) -> ToolSpec {
    spec(
        "read",
        format!(
            "Read a text file with line numbers. Over {} lines or {} KiB: an outline plus the \
             first {} lines; use start and end (1-based) for a range; next says where to \
             continue. .ipynb reads as cells (start and end are cells), outputs summarised.",
            l.outline_threshold_lines,
            l.read_max_bytes / 1024,
            l.read_window_lines
        ),
        json!({
            "path": {"type": "string", "description": "Path relative to the workspace."},
            "start": {"type": "integer", "minimum": 1},
            "end": {"type": "integer", "minimum": 1},
        }),
        &["path"],
    )
}

pub fn edit(_: &Limits) -> ToolSpec {
    spec(
        "edit",
        "Replace exact text in an existing file; old must match once unless all. Never creates \
         files; use write. Returns a diff. .ipynb: edits one cell's source (cell n); new_cell \
         {after, kind, source} adds one; delete_cell n removes one."
            .to_string(),
        json!({
            "path": {"type": "string"},
            "old": {"type": "string", "description": "Exact text to replace, including indentation."},
            "new": {"type": "string"},
            "all": {"type": "boolean", "description": "Replace every occurrence."},
            "cell": {"type": "integer", "minimum": 1, "description": "Notebook cell to match in."},
            "new_cell": {"type": "object", "description": "Notebook: {after (0 = first), kind (code or markdown), source}."},
            "delete_cell": {"type": "integer", "minimum": 1},
        }),
        &["path"],
    )
}

pub fn write(_: &Limits) -> ToolSpec {
    spec(
        "write",
        "Create or overwrite a file (parent folders are created). A path outside the \
         workspace asks the user first. .git is read-only."
            .to_string(),
        json!({
            "path": {"type": "string"},
            "content": {"type": "string"},
        }),
        &["path", "content"],
    )
}

pub fn patch(_: &Limits) -> ToolSpec {
    spec(
        "patch",
        format!(
            "Related changes across files that must land together: one approval, one /undo. \
             Entry: edit (path, old, new, all), write (path, content) or delete (path, delete: true). \
             Applied in order; one failing entry changes no file. 1 to {} entries. One change: use edit.",
            crate::tools::patch::MAX_ENTRIES
        ),
        json!({
            "edits": {
                "type": "array",
                "minItems": 1,
                "maxItems": crate::tools::patch::MAX_ENTRIES,
                "items": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "old": {"type": "string", "description": "Exact text to replace."},
                        "new": {"type": "string"},
                        "all": {"type": "boolean"},
                        "content": {"type": "string", "description": "Whole new file content."},
                        "delete": {"type": "boolean"},
                    },
                    "required": ["path"],
                    "additionalProperties": false,
                },
            },
            "note": {"type": "string", "description": "A few words on what the change does."},
        }),
        &["edits"],
    )
}

pub fn glob(l: &Limits) -> ToolSpec {
    spec(
        "glob",
        format!(
            "List files matching a glob such as **/*.rs, newest first, at most {} entries. \
             Respects .gitignore. Returns paths[N], or dirs grouped by folder when shorter \
             (folders ordered by their newest file, newest first).",
            l.glob_max_entries
        ),
        json!({
            "pattern": {"type": "string"},
            "path": {"type": "string", "description": "Folder to search; defaults to the workspace."},
        }),
        &["pattern"],
    )
}

pub fn grep(l: &Limits) -> ToolSpec {
    spec(
        "grep",
        format!(
            "Search file contents with a regular expression, at most {} matches. Skips binaries \
             and .gitignore'd files. Returns a matches[N]{{file,line,text}} table.",
            l.grep_max_matches
        ),
        json!({
            "pattern": {"type": "string"},
            "path": {"type": "string", "description": "File or folder; defaults to the workspace."},
            "glob": {"type": "string", "description": "Only files matching this glob."},
            "context": {"type": "integer", "minimum": 0, "maximum": 20},
            "case_insensitive": {"type": "boolean"},
        }),
        &["pattern"],
    )
}

pub fn bash(l: &Limits) -> ToolSpec {
    spec(
        "bash",
        format!(
            "Run a shell command with the workspace as its folder with a scrubbed environment; it may read anywhere the floor allows; a write or cd outside the workspace asks the user first. Times out after \
             {} s; output over {} KiB keeps the head and tail and spills the middle to a file \
             you can read.",
            l.bash_timeout.as_secs(),
            l.bash_output_cap / 1024
        ),
        json!({
            "command": {"type": "string"},
            "timeout_s": {"type": "integer", "minimum": 1},
            "cwd": {"type": "string", "description": "Working folder: relative to the workspace, or absolute; one outside is checked like a cd."},
        }),
        &["command"],
    )
}

pub fn fetch(l: &Limits) -> ToolSpec {
    spec(
        "fetch",
        format!(
            "GET an http(s) URL and return its text (HTML is stripped). At most {} KiB. \
             Private addresses are refused; a redirect to another site is named, not followed.",
            l.fetch_max_bytes / 1024
        ),
        json!({
            "url": {"type": "string"},
            "max_bytes": {"type": "integer", "minimum": 1},
        }),
        &["url"],
    )
}

/// `search`, naming the provider the user config picked.
pub fn search(provider: &str) -> ToolSpec {
    spec(
        "search",
        format!(
            "Search the web ({provider}) and return up to 10 results, each a title, a url and \
             a short snippet. Read a result's page with fetch."
        ),
        json!({
            "query": {"type": "string"},
            "count": {"type": "integer", "minimum": 1, "maximum": 10, "description": "Results wanted; 5 when not given."},
        }),
        &["query"],
    )
}

pub fn todo(_: &Limits) -> ToolSpec {
    spec(
        "todo",
        "Replace your task list. Each item has text and a state: open, doing or done. Returns \
         todos[N]{id,status,text}."
            .to_string(),
        json!({
            "items": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "text": {"type": "string"},
                        "state": {"type": "string", "enum": ["open", "doing", "done"]},
                    },
                    "required": ["text", "state"],
                    "additionalProperties": false,
                },
            },
        }),
        &["items"],
    )
}

/// `ask_user`: one question to the user, shown in the pane. The tool
/// writes nothing and runs nothing.
pub fn ask_user() -> ToolSpec {
    spec(
        "ask_user",
        "Ask the user one question and wait for the answer. Ask only when the answer changes \
         what you would build; otherwise state your assumption and continue. question is at \
         most 300 characters. options (2 to 5, each at most 60 characters) are shown numbered \
         and the user can pick one or type an answer; default is what a skip means. Returns \
         {\"answer\": string|null, \"chosen\": index|null, \"skipped\": bool}. Where no one can \
         answer (a headless run, a queue, --auto, a sub-agent) it returns {\"answer\": null, \
         \"skipped\": true, \"reason\": \"no one to ask\"}: then state your assumption and \
         continue. One question at a time."
            .to_string(),
        json!({
            "question": {"type": "string", "description": "One question, plain words, at most 300 characters."},
            "options": {"type": "array", "items": {"type": "string"}, "minItems": 2, "maxItems": 5, "description": "Choices, each at most 60 characters."},
            "default": {"type": "string", "description": "The answer a skip means."},
        }),
        &["question"],
    )
}

/// `decide`: one question to the session's decision model, offered only
/// while one is picked. The tool writes nothing and runs nothing.
pub fn decide() -> ToolSpec {
    spec(
        "decide",
        "Ask the session's decision model one bounded question about a state you give, and \
         get a typed answer with a confidence and the probabilities as JSON. kind is choice \
         (give options, 2 to 20), yes_no, or score (give levels, lowest first, 2 to 10). \
         state is the text it judges, at most 32k tokens (cut beyond). It writes nothing and \
         runs nothing; the answer is advice for you to weigh. A refusal returns \
         {\"answer\": null, \"reason\": \"refusal\"}."
            .to_string(),
        json!({
            "question": {"type": "string", "description": "One question, plain words."},
            "kind": {"type": "string", "enum": ["choice", "yes_no", "score"]},
            "options": {"type": "array", "items": {"type": "string"}, "description": "For choice."},
            "levels": {"type": "array", "items": {"type": "string"}, "description": "For score, lowest first."},
            "state": {"type": "string", "description": "The text the question is about."},
        }),
        &["question", "kind"],
    )
}

/// `job`: a command that keeps running after the call returns.
pub fn job(l: &Limits) -> ToolSpec {
    spec(
        "job",
        format!(
            "A command that keeps running (dev server, watcher), judged like bash. start returns its id; \
             read gives new output (wait_ms waits); stop ends it. At most {}; all end with the session.",
            l.jobs
        ),
        json!({
            "action": {"type": "string", "enum": ["start", "read", "stop", "list"]},
            "command": {"type": "string"},
            "cwd": {"type": "string"},
            "name": {"type": "string"},
            "id": {"type": "string"},
            "wait_ms": {"type": "integer", "minimum": 0, "maximum": 30000},
        }),
        &["action"],
    )
}

/// `test`: the project's tests, only the failures back.
pub fn test(l: &Limits) -> ToolSpec {
    spec(
        "test",
        format!(
            "Run the project's tests (its test command, or command) judged like bash; returns \
             counts and only the failures (name, file, line, message) and the log path. filter \
             narrows by test name. Times out after {} s.",
            l.bash_timeout.as_secs()
        ),
        json!({
            "command": {"type": "string", "description": "Instead of the project's test command."},
            "filter": {"type": "string", "description": "Only tests matching this name."},
            "timeout_s": {"type": "integer", "minimum": 1},
        }),
        &[],
    )
}

/// `lsp`: exact answers from a language server, when one is installed.
pub fn lsp(l: &Limits) -> ToolSpec {
    spec(
        "lsp",
        format!(
            "Definition, references, hover, symbols or diagnostics from a language server found on \
             PATH (rust-analyzer, pyright, typescript-language-server, gopls). At most {} rows. \
             If none is installed it says so: use grep.",
            l.grep_max_matches
        ),
        json!({
            "action": {"type": "string", "enum": ["definition", "references", "hover", "symbols", "diagnostics", "servers"]},
            "path": {"type": "string", "description": "The file."},
            "line": {"type": "integer", "minimum": 1},
            "col": {"type": "integer", "minimum": 1},
            "query": {"type": "string", "description": "For symbols: search the workspace."},
        }),
        &["action"],
    )
}
