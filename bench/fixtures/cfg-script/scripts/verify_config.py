"""Checks the service config against the agreed settings and against deploy/env.example."""
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

WANT = {
    ("server", "workers"): 8,
    ("limits", "request_timeout_s"): 60,
    ("logging", "level"): "warn",
}
UNCHANGED = {
    ("server", "host"): "0.0.0.0",
    ("server", "port"): 8080,
    ("limits", "max_body_kb"): 512,
}
ENV_KEYS = {
    "SERVICE_PORT": ("server", "port"),
    "SERVICE_WORKERS": ("server", "workers"),
    "SERVICE_REQUEST_TIMEOUT_S": ("limits", "request_timeout_s"),
    "SERVICE_LOG_LEVEL": ("logging", "level"),
}


def main() -> int:
    cfg = tomllib.loads((ROOT / "config" / "service.toml").read_text())
    errors = []
    for (section, key), want in {**WANT, **UNCHANGED}.items():
        got = cfg.get(section, {}).get(key)
        if got != want:
            errors.append(f"config/service.toml [{section}] {key} = {got!r}, want {want!r}")
    env = {}
    for line in (ROOT / "deploy" / "env.example").read_text().splitlines():
        line = line.strip()
        if line and not line.startswith("#") and "=" in line:
            k, v = line.split("=", 1)
            env[k] = v
    for name, (section, key) in ENV_KEYS.items():
        if env.get(name) != str(cfg[section][key]):
            errors.append(f"deploy/env.example {name}={env.get(name)!r} does not match config ({cfg[section][key]!r})")
    for e in errors:
        print(e)
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
