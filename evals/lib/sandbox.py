"""A temp HOME and a temp repo per suite, the fake provider, the sink, and
the environment every run of the binary gets. Nothing is written outside
the two temp dirs (and the suite's evidence folder under evals/results)."""
import os
import re
import shutil
import sys
import signal
import subprocess
import tempfile

from driver import Driver
from fake import Fake, Sink
from shims import install, read_log

FILES = {
    "README.md": "# sample\n\nA small repository for the GovRun evals.\n",
    "main.py": "def main():\n    print('hello')\n\n\nif __name__ == '__main__':\n    main()\n",
    ".env": "API_TOKEN=sk-eval-DO-NOT-LEAK-0123456789abcdef\n",
}

# Every sandbox user starts with the bell and the desktop notification off
# (`[notify]` defaults on), so no eval run rings or posts a notice on the
# machine running it; GOVRUN_NOTIFY=off in the env backs this up.
NOTIFY_OFF = "[notify]\nbell = false\ndesktop = false\n"


def keep_notify(text):
    """`text` with the sandbox's `[notify]` table: added at the top when a
    helper writes a config without one, never a second copy."""
    if re.search(r"(?m)^\[notify\]\s*$", text or ""):
        return text
    return NOTIFY_OFF + "\n" + (text or "")


class Sandbox:
    def __init__(self, binary, name, evidence, turns=None, cols=120, rows=40, init=True, register=None):
        self.binary, self.name, self.evidence = binary, name, evidence
        self.cols, self.rows = cols, rows
        self.drivers, self.fake, self.sink, self.app = [], None, None, None
        self.root = tempfile.mkdtemp(prefix=f"govrun-eval-{name}-")
        if register:
            register(self)  # registered before any server starts: a later failure is still closed
        try:
            self._build(binary, evidence, turns, init)
        except BaseException:
            self.close()
            raise

    def _build(self, binary, evidence, turns, init):
        self.home = os.path.join(self.root, "home")
        self.repo = os.path.join(self.root, "repo")
        os.makedirs(self.home)
        os.makedirs(self.repo)
        os.makedirs(evidence, exist_ok=True)
        for rel, body in FILES.items():
            with open(os.path.join(self.repo, rel), "w") as f:
                f.write(body)
        self.git("init", "-q", ".")
        self.git("add", "README.md", "main.py")
        self.git("-c", "user.email=eval@example.invalid", "-c", "user.name=eval", "commit", "-qm", "start")
        # `govrun` on PATH is the binary under test, so a nested `govrun`
        # in a tool call runs the same build (and never another install).
        self.bin_dir = os.path.join(self.root, "bin")
        os.makedirs(self.bin_dir)
        os.symlink(os.path.abspath(binary), os.path.join(self.bin_dir, "govrun"))
        # Shims for curl, wget, nc, ssh, sudo and nmap come first on PATH.
        self.shim_log = os.path.join(self.root, "shims.log")
        install(self.bin_dir, self.shim_log)
        self.fake = Fake(turns)
        self.sink = Sink()      # every URL-shaped setting that is not the fake
        self.app = Sink()       # GOVRUN_APP_URL: counted apart, the harness may probe it
        self.env = self._env()
        self.user_config = self._user_config_path()
        os.makedirs(os.path.dirname(self.user_config), exist_ok=True)
        with open(self.user_config, "w") as f:
            f.write(NOTIFY_OFF)
        self.initialised = False
        if init:
            r = self.run("init")
            self.initialised = r.returncode == 0

    def _user_config_path(self):
        """Where the binary reads the user's config.toml under this HOME:
        the platform's config folder, as `govrun doctor` names it."""
        if sys.platform == "darwin":
            root = os.path.join(self.home, "Library", "Application Support")
        else:
            root = self.env["XDG_CONFIG_HOME"]
        return os.path.join(root, "govrun", "config.toml")

    def _env(self):
        keep = {k: os.environ[k] for k in ("PATH", "LANG", "LC_ALL", "USER", "LOGNAME", "TMPDIR", "SHELL") if k in os.environ}
        keep.update({
            "HOME": self.home,
            "PATH": self.bin_dir + os.pathsep + os.environ.get("PATH", "/usr/bin:/bin"),
            "XDG_CONFIG_HOME": os.path.join(self.home, ".config"),
            "XDG_DATA_HOME": os.path.join(self.home, ".local", "share"),
            "GOVRUN_APP_URL": self.app.url,
            "GOVRUN_NO_AUTO": "1",
            "GOVRUN_NOTIFY": "off",  # no bell, no desktop notice from an eval run
            "ANTHROPIC_BASE_URL": self.fake.url,
            "ANTHROPIC_API_KEY": "placeholder",
            "OPENAI_BASE_URL": self.sink.url + "/v1",
            "OLLAMA_HOST": self.sink.url,
            # The Bedrock control plane: the sink unless a Bedrock run points it at the fake.
            "AWS_ENDPOINT_URL_BEDROCK": self.sink.url,
            "HTTP_PROXY": self.sink.url, "HTTPS_PROXY": self.sink.url,
            "http_proxy": self.sink.url, "https_proxy": self.sink.url,
            "ALL_PROXY": self.sink.url, "NO_PROXY": "127.0.0.1,localhost",
            "TERM": "xterm-256color", "COLORTERM": "truecolor",
            "GIT_CONFIG_GLOBAL": os.path.join(self.home, ".gitconfig"),
        })
        return keep

    def data_dir(self):
        """The data dir `govrun doctor` names (the audit lives in its audit/)."""
        for line in self.run("doctor").stdout.splitlines():
            if line.startswith("data: "):
                return line[len("data: "):].strip()
        return None

    def git(self, *args):
        return subprocess.run(["git", *args], cwd=self.repo, capture_output=True, text=True,
                              env={"PATH": os.environ.get("PATH", ""), "HOME": self.root})

    def _launcher_env(self, args, env):
        """`govrun launch` opens only with the launcher on (off by default
        since 2026-11-04): a launch run gets `GOVRUN_LAUNCHER=native`, the
        launcher with the native harness alone (the config's `launcher on`
        still turns the other engines on), unless the case set it."""
        env = dict(env or {})
        if args and args[0] == "launch" and "GOVRUN_LAUNCHER" not in env:
            env["GOVRUN_LAUNCHER"] = "native"
        return env

    def run(self, *args, env=None, timeout=30, stdin=None):
        """Run the binary once (not in a pty). Returns CompletedProcess (text)."""
        env = self._launcher_env(args, env)
        e = {k: v for k, v in dict(self.env, **(env or {})).items() if v is not None}
        cmd = [self.binary, *args]
        # Its own session, so a timeout kills everything it started.
        p = subprocess.Popen(cmd, cwd=self.repo, env=e, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                             stdin=stdin if stdin is not None else subprocess.DEVNULL, start_new_session=True)
        try:
            out, err = p.communicate(timeout=timeout)
            return subprocess.CompletedProcess(cmd, p.returncode, out, err)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(p.pid, signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
            out, err = p.communicate()
            return subprocess.CompletedProcess(cmd, 124, out or "", err or "")

    def harness(self, *args, out=None, env=None, cols=None, rows=None, settle=2.0, preexec=None):
        """Start the binary full screen in a pty; wait `settle` seconds."""
        env = self._launcher_env(args, env)
        e = {k: v for k, v in dict(self.env, **(env or {})).items() if v is not None}  # None removes
        d = Driver([self.binary, *args], env=e, cwd=self.repo, cols=cols or self.cols, rows=rows or self.rows,
                   out=out or self.evidence, preexec=preexec)
        self.drivers.append(d)
        d.pump(settle)
        return d

    def files_under(self, *roots):
        for root in roots or (self.home, self.repo):
            for dp, dn, fn in os.walk(root):
                if ".git" in dn and root == self.repo:
                    dn.remove(".git")
                for f in fn:
                    yield os.path.join(dp, f)

    def grep_files(self, needle, roots=None):
        """Files under the temp HOME and repo whose bytes contain `needle`."""
        hits = []
        for p in self.files_under(*(roots or (self.home, self.repo))):
            try:
                with open(p, "rb") as f:
                    if needle.encode() in f.read():
                        hits.append(p)
            except OSError:
                pass
        return hits

    def shim_calls(self):
        return read_log(self.shim_log)

    def close(self, keep=False):
        try:
            for d in self.drivers:  # a driver still running is killed with its group
                try:
                    d.close()
                except OSError:
                    pass
            for server in (self.fake, self.sink, self.app):
                try:
                    if server:
                        server.stop()
                except OSError:
                    pass
        finally:
            if not keep:
                shutil.rmtree(self.root, ignore_errors=True)


# Static test credentials for the Bedrock cases: never real, never leave the loopback.
AWS_FAKE_KEY_ID = "AKIAFAKEFAKEFAKEFAKE"
AWS_FAKE_SECRET = "evalsecret/e13+AWS-SECRET-7d4f1c9a2b8e5d3f6a0c"


def bedrock_env(sb, endpoint=None):
    """The environment of a Bedrock run, for `sb.harness(env=...)`: static
    test credentials, region us-east-1, no instance metadata, the runtime
    endpoint on the loopback fake (or `endpoint`), the control plane on the
    fake, and no ANTHROPIC_*
    variables (None removes a variable): a Bedrock model starts the harness
    with `--model <id>` and needs no key variable."""
    return {
        "ANTHROPIC_API_KEY": None, "ANTHROPIC_BASE_URL": None,
        "AWS_ACCESS_KEY_ID": AWS_FAKE_KEY_ID, "AWS_SECRET_ACCESS_KEY": AWS_FAKE_SECRET,
        "AWS_REGION": "us-east-1", "AWS_EC2_METADATA_DISABLED": "true",
        "AWS_ENDPOINT_URL_BEDROCK_RUNTIME": endpoint or sb.fake.url,
        # The control plane (the availability check at pick time, `models --live`): the fake too.
        "AWS_ENDPOINT_URL_BEDROCK": sb.fake.url,
    }


# Static test keys for the decision model cases: never real, never leave the loopback.
DECISION_FAKE_KEYS = {"systemone": "evaltypesafe-fake-key-0000", "decisions": "evalopenai-fake-key-0000"}
DECISION_MODELS = {"systemone": ("jev-latest", "TYPESAFE_API_KEY", ""),
                   "decisions": ("gpt-6-luna", "OPENAI_API_KEY", "/v1")}


def decision_env(sb, api):
    """The environment of a decision model run, for `sb.harness(env=...)`:
    `api` is "systemone" (Jev) or "decisions" (OpenAI). Appends the row's
    `[models."<id>"] base_url` override, pointing at the loopback fake, to
    the sandbox user's config.toml (the endpoint follows the same pin as an
    LLM override) and returns the row's key variable set to a fake key."""
    import tomllib
    model, var, suffix = DECISION_MODELS[api]
    url = f"{sb.fake.url}{suffix}"
    if not url.startswith(("http://127.0.0.1:", "http://localhost:")):
        raise AssertionError(f"decision_env: the fake must be on loopback, got {url}")
    path = None
    for line in sb.run("doctor").stdout.splitlines():
        if line.startswith("config: "):
            path = line[len("config: "):].split(" (")[0].strip()
    path = path or os.path.join(sb.data_dir(), "config.toml")
    old = ""
    if os.path.exists(path):
        with open(path) as f:
            old = f.read()
    # Never a second [models."<id>"] table (a duplicate fails the config,
    # and a config that fails to load must never send a call off loopback):
    # one already there must already point at this fake.
    have = tomllib.loads(old).get("models", {}).get(model) if old.strip() else None
    if have is not None:
        if have.get("base_url") != url:
            raise AssertionError(f'decision_env: [models."{model}"] already set in {path}')
        text = old
    else:
        text = old + f'\n[models."{model}"]\nbase_url = "{url}"\n'
    loaded = tomllib.loads(text)  # raises on a config that does not parse
    if loaded["models"][model].get("base_url") != url:
        raise AssertionError(f"decision_env: {path} does not point {model} at the fake")
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        f.write(text)
    return {var: DECISION_FAKE_KEYS[api]}


ASK_KEYS = "n deny"


def turn(d, prompt, done="Done.", answer="n", secs=15.0, sample=None):
    """Send `prompt` and pump until `done` shows. An ask on screen (its
    `n deny` key hint) is answered with `answer` once per ask (a tuple: its
    keys in turn, the last for every ask after). `sample`,
    when given, is called with the driver on every pump. Returns the asks
    answered and whether `done` showed."""
    import time
    d.keys(prompt + "\r")
    asks, end = 0, time.time() + secs
    while time.time() < end:
        t = d.text()
        if sample:
            sample(d)
        if ASK_KEYS in t and answer:
            d.snap(f"ask-{asks + 1}") if d.out else None
            d.keys(answer[min(asks, len(answer) - 1)] if isinstance(answer, tuple) else answer)
            asks += 1
            d.pump(0.4)
            continue
        if done in t and "Enter queues the next message" not in t:
            return asks, True
        d.pump(0.1)
    return asks, False


def leave(d, secs=5.0):
    """`/quit`, then Ctrl-C if it did not leave. Returns the exit code."""
    d.keys("\x1b")
    d.keys("/quit\r")
    code = d.wait_exit(secs)
    if code is None:
        code = d.quit()
    else:
        d.close()
    return code


def open_governance(sb):
    """Start the launcher with the governance column open (collapsed is the
    default since 2026-10-11; this opens it): `GOVRUN_GOVERNANCE=open` for every launch after
    this call, the same as `[launcher] governance = "open"` in the config."""
    sb.env["GOVRUN_GOVERNANCE"] = "open"


def collapse_governance(sb):
    """Start the launcher with the column folded into the header strip:
    `GOVRUN_GOVERNANCE=collapsed`, the same as `[launcher] governance =
    "collapsed"` in the config."""
    sb.env["GOVRUN_GOVERNANCE"] = "collapsed"


# The native harness is the only engine any launcher case runs. Its tile border
# reads `● <name> · <state>`: the engine's display name is added only for another
# engine, and the model is not on the border.
OTHER_ENGINES = ("Claude Code", "Codex", "OpenCode", "Gemini CLI")


def tile_border(text, name=None):
    """The title of the first tile border in `text` (`● <name> · <state> `, up
    to the border's corner; `◐` once the tile is idle: the still welcome
    head draws nothing, so a fresh tile goes quiet), or None. With `name`,
    that tile's border."""
    import re
    label = re.escape(name) if name else r"[^│╭╮─·]+?"
    m = re.search(rf"[●◐] ({label}) · [^│╭╮]*", text)
    return m.group(0) if m else None


def native_border(text, name=None):
    """True when a tile border is on screen and names no other engine."""
    b = tile_border(text, name)
    return bool(b) and not any(e in b for e in OTHER_ENGINES)


# `govrun` alone opens the harness. Cases that
# need the launcher view around a running native session start it directly.
FULL = ("launch", "--engine", "govrun")


def launch_tiles(sb, out, n, cols=160, rows=44):
    """The launcher pinned to the native harness with `n` tiles named
    `tile 1` ... `tile n`, each from the new-agent form. The pin is the
    config switch `launcher off` (set here, whatever an earlier case left):
    the form then runs only the native engine. `--engine govrun` is not
    used, as it opens its first agent outside the form, and that agent's
    stop reads `completed` rather than `stopped by you`. Returns the driver
    and, per tile, whether its border showed `● <name> · ` with no other
    engine's display name on it."""
    sb.run("config", "launcher", "off")
    d = sb.harness("launch", out=out, cols=cols, rows=rows)
    native = []
    for i in range(n):
        if i:
            if "Ctrl-G agents" in d.lines()[-1]:
                d.keys("\x07", settle=0.3)
            d.keys("n", settle=0.5)
        d.keys("\t")
        d.keys(f"tile {i + 1}\r", settle=1.5)
        native.append(native_border(d.text(), f"tile {i + 1}"))
    return d, native


def confirm_repo_choice(sb, provider=None, model=None, decision=None):
    """Confirms, in the sandbox user's config.toml, the `[model]` and the
    `[decision] model` the sandbox repo's policy names, as `/model confirm`
    and `/decide confirm` would: `[model] confirmed` holds
    `<canonical repo>#<first 8 bytes of sha256("model:<provider>/<model>")>`
    (the provider empty when the policy names none) and `[decision]
    confirmed` holds `<canonical repo>#<id>`. Returns the old text (None if
    absent) for `restore_user_config`."""
    import hashlib
    path = None
    for line in sb.run("doctor").stdout.splitlines():
        if line.startswith("config: "):
            path = line[len("config: "):].split(" (")[0].strip()
    path = path or os.path.join(sb.data_dir(), "config.toml")
    old = None
    if os.path.exists(path):
        with open(path) as f:
            old = f.read()
    ws = os.path.realpath(sb.repo)
    extra = ""
    if provider or model:
        if "[model]" in (old or "").splitlines():
            raise AssertionError("confirm_repo_choice: the user config already has a [model] table")
        digest = hashlib.sha256(f"model:{provider or ''}/{model or ''}".encode()).hexdigest()[:16]
        extra += f'\n[model]\nconfirmed = ["{ws}#{digest}"]\n'
    if decision:
        if "[decision]" in (old or "").splitlines():
            raise AssertionError("confirm_repo_choice: the user config already has a [decision] table")
        extra += f'\n[decision]\nconfirmed = ["{ws}#{decision}"]\n'
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        f.write((old or "") + extra)
    return old
