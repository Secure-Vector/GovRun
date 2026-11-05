#!/usr/bin/env python3
"""The pty + pyte driver: runs a full-screen program in a pseudo-terminal,
feeds its output to a pyte screen, and sends keys, mouse events, resizes
and signals. Used as a library (`Driver`) by the suites, or as a script
with commands on stdin (`wait`, `snap`, `keys`, `until`, `hover`, `click`,
`scroll`, `resize`, `signal`, `kill`, `quit`), the way the earlier end-to-end driver did.

pyte has no alternate screen: bytes after `?1049l` (the program left its
full-screen mode) go to `after` (the exit lines) instead of over the last
frame; `?1049h` resumes the screen.
"""
import argparse
import fcntl
import json
import os
import pty
import select
import shlex
import signal
import struct
import sys
import termios
import time

import pyte

ALT_ON, ALT_OFF = b"\x1b[?1049h", b"\x1b[?1049l"


def unescape(s):
    return (s.replace("\\n", "\n").replace("\\r", "\r").replace("\\x1b", "\x1b")
            .replace("\\t", "\t").replace("\\x03", "\x03").replace("\\x07", "\x07"))


class Driver:
    def __init__(self, cmd, env=None, cwd=None, cols=120, rows=40, out=None, preexec=None):
        self.cols, self.rows, self.out = cols, rows, out
        if out:
            os.makedirs(out, exist_ok=True)
        full = dict(env if env is not None else os.environ)
        full.setdefault("TERM", "xterm-256color")
        full.setdefault("COLORTERM", "truecolor")
        full["COLUMNS"], full["LINES"] = str(cols), str(rows)
        self.raw = bytearray()      # every byte the program wrote
        self.after = bytearray()    # bytes written after it left full screen
        self.alt = False
        self.seen_alt = False
        self.exit_code = None
        self.started = time.time()
        pid, fd = pty.fork()
        if pid == 0:
            try:
                # The size is set before the program starts, so its first
                # frame is drawn at the right size.
                fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
                if cwd:
                    os.chdir(cwd)
                if preexec:
                    preexec()  # e.g. a resource limit, set in the child only
                os.execvpe(cmd[0], cmd, full)
            finally:
                os._exit(127)
        self.pid, self.fd = pid, fd
        self._winsize()
        self.screen = pyte.Screen(cols, rows)
        self.stream = pyte.ByteStream(self.screen)
        self._carry = b""
        self.pump(0.05)
        self.signal(signal.SIGWINCH)

    # -- output -----------------------------------------------------------
    def _winsize(self):
        fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", self.rows, self.cols, 0, 0))

    def _feed(self, data):
        self.raw.extend(data)
        data = self._carry + data
        self._carry = b""
        # A `?1049h`/`?1049l` split across two reads: hold its start back.
        tail = data.rfind(b"\x1b", max(0, len(data) - len(ALT_ON) + 1))
        if tail >= 0 and (ALT_ON.startswith(data[tail:]) or ALT_OFF.startswith(data[tail:])):
            self._carry, data = data[tail:], data[:tail]
        while data:
            if self.alt:
                i = data.find(ALT_OFF)
                if i < 0:
                    self.stream.feed(data)
                    return
                self.stream.feed(data[:i])
                self.alt = False
                data = data[i + len(ALT_OFF):]
            else:
                i = data.find(ALT_ON)
                chunk = data if i < 0 else data[:i]
                if self.seen_alt:
                    self.after.extend(chunk)
                else:
                    self.stream.feed(chunk)
                if i < 0:
                    return
                self.alt = self.seen_alt = True
                data = data[i + len(ALT_ON):]

    def pump(self, timeout):
        end = time.time() + timeout
        while True:
            left = end - time.time()
            if left <= 0:
                return
            if self.fd < 0:
                return
            try:
                r, _, _ = select.select([self.fd], [], [], min(left, 0.05))
            except (OSError, ValueError):
                return
            if r:
                try:
                    data = os.read(self.fd, 65536)
                except OSError:
                    self._reap()
                    time.sleep(min(left, 0.05))
                    continue
                if not data:
                    self._reap()
                    return
                self._feed(data)

    def text(self):
        return "\n".join(line.rstrip() for line in self.screen.display)

    def lines(self):
        return [line.rstrip() for line in self.screen.display]

    def until(self, needle, secs=10.0, gone=False):
        """Pump until `needle` (a string or a predicate on the text) shows
        (or, with gone=True, is no longer shown). Returns True on success."""
        test = needle if callable(needle) else (lambda t: needle in t)
        end = time.time() + secs
        while time.time() < end:
            if bool(test(self.text())) != gone:
                return True
            if not self.alive() and not gone:
                self.pump(0.1)
                return bool(test(self.text())) != gone
            self.pump(0.1)
        return bool(test(self.text())) != gone

    def snap(self, name):
        """Write <out>/<name>.txt and .json (cells with colours) and a PNG
        under <out>/png/ when Pillow can draw it. Returns the .txt path."""
        self.pump(0.3)
        base = os.path.join(self.out, name)
        with open(base + ".txt", "w") as f:
            f.write(self.text() + "\n")
        cells = []
        for y in range(self.rows):
            line = self.screen.buffer[y]
            cells.append([[line[x].data, line[x].fg, line[x].bg, bool(line[x].bold), bool(line[x].reverse)]
                          for x in range(self.cols)])
        dump = {"cols": self.cols, "rows": self.rows, "cells": cells}
        with open(base + ".json", "w") as f:
            json.dump(dump, f)
        try:
            from render import render
            os.makedirs(os.path.join(self.out, "png"), exist_ok=True)
            render(dump, os.path.join(self.out, "png", name + ".png"))
        except Exception:  # a PNG is evidence, never a failure
            pass
        return base + ".txt"

    # -- input ------------------------------------------------------------
    def send(self, s):
        if isinstance(s, str):
            s = s.encode()
        if self.fd < 0:
            return
        try:
            os.write(self.fd, s)
        except OSError:
            pass

    def keys(self, s, settle=0.2):
        self.send(unescape(s) if isinstance(s, str) else s)
        self.pump(settle)

    def paste(self, s):
        self.send(b"\x1b[200~" + s.encode() + b"\x1b[201~")
        self.pump(0.2)

    def _mouse(self, code, x, y, release=False):
        # SGR mouse: 1-based column and row.
        self.send(f"\x1b[<{code};{x + 1};{y + 1}{'m' if release else 'M'}")

    def click(self, x, y):
        self._mouse(0, x, y)
        self._mouse(0, x, y, release=True)
        self.pump(0.2)

    def hover(self, x, y):
        self._mouse(35, x, y)
        self.pump(0.2)

    def scroll(self, x, y, up=True, n=1):
        for _ in range(n):
            self._mouse(64 if up else 65, x, y)
        self.pump(0.2)

    def resize(self, cols, rows):
        self.cols, self.rows = cols, rows
        self.screen.resize(rows, cols)
        self._winsize()
        self.signal(signal.SIGWINCH)
        self.pump(0.4)

    def signal(self, sig):
        try:
            os.kill(self.pid, sig)
        except ProcessLookupError:
            pass

    def killpg(self):
        """Kill the program's whole process group (it leads its own session),
        only while the leader has not been reaped."""
        if not self.alive():
            return
        try:
            os.killpg(self.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass
        self._reap(block=False)

    def kill(self):
        self.signal(signal.SIGKILL)
        self.pump(0.3)
        self._reap(block=True)

    # -- lifetime ---------------------------------------------------------
    def _reap(self, block=False):
        if self.exit_code is not None:
            return
        try:
            pid, status = os.waitpid(self.pid, 0 if block else os.WNOHANG)
            if pid:
                self.exit_code = os.waitstatus_to_exitcode(status)
        except ChildProcessError:
            pass

    def alive(self):
        self._reap()
        return self.exit_code is None

    def wait_exit(self, secs=5.0):
        end = time.time() + secs
        while time.time() < end and self.alive():
            self.pump(0.1)
        return self.exit_code

    def quit(self):
        """Ctrl-C twice, then SIGTERM if still running; returns the exit code."""
        for _ in range(2):
            if not self.alive():
                break
            self.send("\x03")
            self.pump(0.6)
        if self.wait_exit(3.0) is None:
            self.signal(signal.SIGTERM)
            if self.wait_exit(2.0) is None:
                self.kill()
        self.close()
        return self.exit_code

    def close(self):
        """Close the pty. A program still running is killed with its whole
        process group first; a reaped one is never signalled (its pid may
        belong to another process by now)."""
        if self.fd < 0:
            return
        if self.alive():
            self.killpg()
            self._reap(block=True)
        if self.out:
            with open(os.path.join(self.out, "after.txt"), "ab") as f:
                f.write(bytes(self.after))
        try:
            os.close(self.fd)
        except OSError:
            pass
        self.fd = -1  # never close a number another socket may reuse by now

    def after_text(self):
        return bytes(self.after).decode("utf-8", "replace")


def main():
    ap = argparse.ArgumentParser(description="drive a full-screen program from a script on stdin")
    ap.add_argument("--cols", type=int, default=120)
    ap.add_argument("--rows", type=int, default=40)
    ap.add_argument("--out", required=True)
    ap.add_argument("--env", action="append", default=[])
    ap.add_argument("cmd", nargs=argparse.REMAINDER)
    a = ap.parse_args()
    cmd = a.cmd[1:] if a.cmd and a.cmd[0] == "--" else a.cmd
    env = dict(os.environ)
    for kv in a.env:
        k, _, v = kv.partition("=")
        env[k] = v
    d = Driver(cmd, env=env, cols=a.cols, rows=a.rows, out=a.out)
    for line in sys.stdin:
        line = line.rstrip("\n")
        if not line or line.startswith("#"):
            continue
        op, _, rest = line.partition(" ")
        args = shlex.split(rest) if op not in ("keys",) else [rest]
        if op == "wait":
            d.pump(float(rest))
        elif op == "keys":
            d.keys(rest)
        elif op == "snap":
            d.snap(rest.strip())
        elif op == "until":
            d.until(args[0], float(args[1]) if len(args) > 1 else 10.0)
        elif op == "hover":
            d.hover(int(args[0]), int(args[1]))
        elif op == "click":
            d.click(int(args[0]), int(args[1]))
        elif op == "scroll":
            d.scroll(int(args[0]), int(args[1]), up=(len(args) < 3 or args[2] != "down"))
        elif op == "resize":
            d.resize(int(args[0]), int(args[1]))
        elif op == "signal":
            d.signal(getattr(signal, args[0]))
        elif op == "kill":
            d.kill()
            break
        elif op == "quit":
            break
    code = d.quit()
    with open(os.path.join(a.out, "exit.txt"), "w") as f:
        f.write(f"{code}\n")


if __name__ == "__main__":
    main()
