# GovRun on Windows, Linux and macOS

GovRun is one binary per platform. The terminal UI, the harness and the launcher run on all three. Each release is built for all six targets; the tests run on macOS, Linux and Windows x64 on every push to master, while the arm64 Windows and arm64 Linux builds are compiled and linted in CI but their tests are not run there.

## Supported terminals

| OS | Terminals | Newline in the prompt |
|---|---|---|
| macOS | iTerm2, WezTerm, Ghostty, kitty, Alacritty, Terminal.app | Shift-Enter where the terminal reports it (iTerm2, WezTerm, Ghostty, kitty, Alacritty); Alt-Enter or Ctrl-J everywhere |
| Linux | kitty, WezTerm, Ghostty, foot, Alacritty, GNOME Terminal, Konsole, xterm | Shift-Enter on kitty, WezTerm, Ghostty, foot, Alacritty; Alt-Enter or Ctrl-J everywhere |
| Windows | Windows Terminal, WezTerm, the classic console (conhost) | Alt-Enter or Ctrl-J |

`govrun keys` prints each key event your terminal sends, so you can check which keys arrive.

## Where files live

| | Settings (`config.toml`) | Data (audit trail, launcher tasks) |
|---|---|---|
| Linux | `~/.config/govrun` | `~/.local/share/govrun` |
| macOS | `~/Library/Application Support/govrun` | `~/Library/Application Support/govrun` |
| Windows | `%APPDATA%\govrun` | `%LOCALAPPDATA%\govrun` |

Setting `GOVRUN_HOME` puts both in that folder instead. It must be an absolute path outside the current workspace; a relative path, or a folder inside the repository you run GovRun in, is refused and the defaults are used. `govrun doctor` prints the settings path, and a `home:` line naming the reason when the variable was refused. Each project keeps its own `.govrun/` folder in the repository.

## The bash tool on Windows

The harness runs shell commands with `bash`. On Windows it uses the bash from Git for Windows (found under Program Files, your user Programs folder, or next to the `git` on `PATH`), otherwise another `bash.exe` on `PATH` such as MSYS2. It never uses the WSL launcher (`System32\bash.exe`) or the Microsoft Store alias, which would run commands in a different system. If no bash is found, the tool answers `bash not found · install Git for Windows` and never falls back to `cmd`. Commands run with a small environment. On Windows that environment keeps the variables every program needs: `SystemRoot`, `PATH`, `PATHEXT`, `TEMP`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA` and `COMSPEC`. When a command runs past its time limit, the command and every process it started are stopped: through its process group on Linux and macOS, and through a Job Object on Windows. When no Job Object can be made for the command, Windows falls back to `taskkill /T /F` on the command's process tree, only while that process is still ours to name.

## The safety floor on Windows

What the floor reads the Windows way:

- Git Bash, MSYS2 and Cygwin drive mounts: `/c/Users/you` and `/cygdrive/c/Users/you` are `C:\Users\you`, judged like the plain spelling.
- The shell's own `/tmp`, `/usr`, `/bin`, `/etc`, `/home` and `/dev`: a write there asks, never auto-approved.
- Drive-relative paths: `C:x` on the workspace's drive joins the current folder; on another drive it asks.
- Device and admin-share spellings of a local drive (`\\?\C:\`, `\\.\C:\`, `//?/C:/`, `\\localhost\C$\`): judged like the plain drive path.
- The home folder from `USERPROFILE` when `HOME` is unset or not a Windows path.
- Policy path rules written `C:\x\**` or `C:/x/**`: matched as `/C:/x/**`.

Not yet:

- A write outside the workspace cannot be kept for the session with `s`: it asks each time.
- A temp file the session wrote, deleted under another spelling, counts as a delete and asks.

## Known limitations

- The classic Windows console (conhost) cannot report Shift-Enter. Use Alt-Enter or Ctrl-J for a new line.
- Terminal.app does not report Shift-Enter either. Use Alt-Enter (with "Use Option as Meta key" on) or Ctrl-J.
- The classic console shows fewer colours than Windows Terminal; for the full palette use Windows Terminal.
- On Windows, GovRun's files get the default permissions of the folder they are in. On Linux and macOS the audit folder is readable by you only.

## Terminal setup

Font: Cascadia Mono or JetBrains Mono (both SIL OFL); the mascot's block glyphs need a font that covers Symbols for Legacy Computing. 13 to 14 pt draws every glyph the view uses; no Nerd Font is required. `govrun doctor` prints this line in Apple Terminal, whose default font lacks those glyphs.

GovRun sets the window title to `GovRun · <task or folder>` while it runs and clears it on exit.

The Guardian's face shows the agent's state, the same at every size (the status row, the head in the mascot block, each child on the agents strip):

| State | Face | ASCII | Colour |
|---|---|---|---|
| Rest (a blink `-_-` every 6 s) | ` ◉_◉ ` | ` o_o ` | grey |
| Thinking (pulses between two greys) | ` ◌_◌ ` | ` ._. ` | grey |
| Working (the eyes scan) | ` _◉◉ ` ` ◉_◉ ` ` ◉◉_ ` | ` _oo ` | teal |
| Asking (held until answered) | ` ◉?◉ ` | ` o?o ` | amber |
| Blocked (held until your next key) | ` ✕_✕ ` | ` x_x ` | red |
| Flagged (a flag that did not stop the call) | ` ◉!◉ ` | ` o!o ` | amber |
| Done (2 s, then rest) | ` ◉◡◉ ` | ` ^_^ ` | green |

ASCII is used with `GOVRUN_GLYPHS=ascii` or `TERM=dumb`; without colour (`NO_COLOR`) the faces alone tell the states apart. Its state comes from recorded events only, colour is state only (the head's visor carries it, the shell stays grey), and it redraws its own cells without shifting a row. `GOVRUN_REDUCED_MOTION=1` holds every face still; the light theme draws it still.
