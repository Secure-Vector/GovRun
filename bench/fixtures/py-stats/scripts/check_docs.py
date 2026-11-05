"""Every public function in stats.py needs a docstring with a summary line,
an `Args:` section naming each parameter, and a `Returns:` section."""
import ast
import sys
from pathlib import Path

SRC = Path(__file__).resolve().parent.parent / "stats.py"


def main() -> int:
    tree = ast.parse(SRC.read_text())
    errors = []
    for node in tree.body:
        if not isinstance(node, ast.FunctionDef) or node.name.startswith("_"):
            continue
        doc = ast.get_docstring(node)
        if not doc:
            errors.append(f"{node.name}: no docstring")
            continue
        first = doc.splitlines()[0].strip()
        if len(first) < 10:
            errors.append(f"{node.name}: summary line too short")
        if "Args:" not in doc:
            errors.append(f"{node.name}: no Args: section")
        if "Returns:" not in doc:
            errors.append(f"{node.name}: no Returns: section")
        for arg in node.args.args:
            if f"{arg.arg}:" not in doc.split("Args:", 1)[-1]:
                errors.append(f"{node.name}: parameter {arg.arg} not described")
    for e in errors:
        print(e)
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
