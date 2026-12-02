"""Render the shared skill for the Swift and Rust binaries."""

import argparse
from pathlib import Path
import sys


DIRECTORY = Path(__file__).resolve().parent
ROOT = DIRECTORY.parent.parent
PLATFORMS = ("macos", "windows")


def render(template, platform):
    lines = []
    branch = None
    for number, line in enumerate(template.splitlines(keepends=True), start=1):
        directive = line.rstrip("\n")
        if directive == "@if macos" and branch is None:
            branch = "macos"
        elif directive == "@else" and branch == "macos":
            branch = "windows"
        elif directive == "@endif" and branch == "windows":
            branch = None
        elif directive.startswith(("@if", "@else", "@endif")):
            raise ValueError(f"unexpected template directive on line {number}: {directive}")
        elif branch in (None, platform):
            lines.append(line)
    if branch is not None:
        raise ValueError("unclosed template block")
    return "".join(lines)


def swift_source(markdown):
    # Swift excludes the newline before the closing delimiter from the string.
    pounds = "#"
    while '"""' + pounds in markdown or "\\" + pounds in markdown:
        pounds += "#"
    return (
        "// Generated from spec/skill/SKILL.md.tmpl by spec/skill/generate.py.\n"
        f'let skillMarkdown = {pounds}"""\n{markdown}"""{pounds}\n'
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--check", action="store_true", help="check the committed outputs")
    mode.add_argument("--platform", choices=PLATFORMS, help="print skill Markdown for one platform")
    args = parser.parse_args()

    template = (DIRECTORY / "SKILL.md.tmpl").read_text(encoding="utf-8")
    if args.platform:
        sys.stdout.buffer.write(render(template, args.platform).encode("utf-8"))
        return 0
    outputs = {
        ROOT / "Sources/backstage/Skill.swift": swift_source(render(template, "macos")),
        DIRECTORY / "windows.md": render(template, "windows"),
    }
    stale = []
    for path, content in outputs.items():
        data = content.encode("utf-8")
        if args.check:
            if not path.exists() or path.read_bytes() != data:
                stale.append(str(path.relative_to(ROOT)))
        else:
            path.write_bytes(data)
    if stale:
        print(f"Regenerate with spec/skill/generate.py: {', '.join(stale)}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
