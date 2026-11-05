"""Screen helpers shared by the suites: find the status row, the Warden's
faces, and the rows that are new since an earlier frame."""
import os
import re

# The Warden: strip faces (5 cells), one grammar at every size.
STRIP = {
    "rest": " ◉_◉ ", "blink": " -_- ", "thinking": " ◌_◌ ", "tool": " _◉◉ ",
    "sensor": " _◉◉ ", "ask": " ◉?◉ ", "blocked": " ✕_✕ ", "flagged": " ◉!◉ ",
    "done": " ◉◡◉ ",
}
TOOL_ALT = " ◉◉_ "      # the working scan's other side frame
SENSOR_ALT = " ◉◉_ "    # a sensor is drawn as working
PLAIN_REST = " o_o "
PLAIN = (" ._. ", " _oo ", " oo_ ", " o?o ", " x_x ", " ^_^ ", " o!o ")
EYES = "◉◌✕"
DOTS = re.compile(r"[●◦·]{3}")


FACES = tuple(f.strip() for f in (*STRIP.values(), TOOL_ALT, SENSOR_ALT, PLAIN_REST, *PLAIN))


def has_face(line):
    return any(f in line for f in FACES)


def status_row(lines):
    """The harness row under the input: the face, the model and the recorded count
    (the last such row; the collapsed governance strip on the header is not it).
    A narrow window wraps the facts onto a second row under the face and the
    model: the two rows come back joined, as one."""
    i, head = status_index(lines), face_index(lines)
    if i < 0:
        return ""
    if head != i:
        return lines[head].rstrip() + " · " + lines[i].strip()
    return lines[i]


def face_index(lines):
    """The status row's first row, the one with the face: the row above the
    facts when a narrow window wraps them."""
    i = status_index(lines)
    if i > 0 and not has_face(lines[i]) and has_face(lines[i - 1]):
        return i - 1
    return i


def status_index(lines):
    for i in range(len(lines) - 1, -1, -1):
        if re.search(r"\d+ (recorded|checked)", lines[i]) and "governance ·" not in lines[i]:
            return i
    return -1


def new_rows(before, after):
    """Rows of `after` that are not in `before` (by text), in order."""
    seen = set(before)
    return [r for r in after if r.strip() and r not in seen]


def eye_count(text):
    return sum(text.count(c) for c in EYES) + 2 * text.count("◦-◦")


def cell_span(d, y, face):
    """The on-screen columns `face` covers on row `y` (from the first cell
    to the last, wide glyphs counted as two), or 0 when it is not there."""
    cells = [(x, d.screen.buffer[y][x].data) for x in range(d.cols)]
    cells = [(x, ch) for x, ch in cells if ch != ""]  # the tail cell of a wide glyph is empty
    chars = [ch for _, ch in cells]
    n = len(face)
    for i in range(len(chars) - n + 1):
        if "".join(chars[i:i + n]) == face:
            last_x, last = cells[i + n - 1]
            import unicodedata
            wide = 2 if unicodedata.east_asian_width(last) in ("W", "F") else 1
            return last_x + wide - cells[i][0]
    return 0


def drawer_shown(lines):
    """The governance drawer is on screen: its section headers are Title
    Case (`Tool Calls (`), which nothing else draws."""
    return any("Tool Calls (" in ln for ln in lines)


def ensure_drawer(d, settle=0.6):
    """Shows the governance drawer: it is open at start where it fits
    and `g` would hide it, so `g` only when it is not shown."""
    if not drawer_shown(d.lines()):
        d.keys("g", settle=settle)


def transcript_part(lines):
    """`lines` without the governance drawer beside the transcript (open at
    start where it fits): each cut at the drawer's column."""
    xs = [ln.find(m) for ln in lines for m in ("Governance", "Tool Calls (") if ln.find(m) > 40]
    if not xs:
        return list(lines)
    x = min(xs)
    return [ln[:x].rstrip() for ln in lines]


def mask_tmp_root(text, root):
    """`text` with the sandbox's temp root (as given and resolved) read as
    `<tmp>`, also where a row cuts the path inside it (`/private/var/fol…`):
    no machine temp path ever reaches a golden or a recording."""
    for r in sorted({root, os.path.realpath(root)}, key=len, reverse=True):
        text = text.replace(r, "<tmp>")
    def cut(m):
        p = m.group(1)
        hit = any(len(p) >= 8 and r.startswith(p) for r in (root, os.path.realpath(root)))
        return "<tmp>" + m.group(2) if hit else m.group(0)
    return re.sub(r"(/[^\s…<>]*)(…|<)", cut, text)
