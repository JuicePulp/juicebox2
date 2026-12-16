#!/usr/bin/env python3
"""Sweep all code/rustdoc comments from juicebox2 Rust files (except juicefront).

Usage:
    comment_sweep.py check   # (re)generate the checklist with comment counts
    comment_sweep.py strip   # delete comments, then mark checklist DONE

The stripper is a small Rust tokenizer: it tracks normal strings, byte
strings, raw strings (r#""#), char literals and nested block comments, so
`//` or `/*` inside string literals is never touched.
"""

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]  # juicebox2/
CHECKLIST = ROOT.parents[1] / "comment-sweep-checklist.txt"  # juicesuite/
EXCLUDE = ("crates/juicefront",)


def in_scope(path: Path) -> bool:
    rel = path.relative_to(ROOT).as_posix()
    return rel.endswith(".rs") and not rel.startswith(EXCLUDE)


def rust_files() -> list[Path]:
    files = [p for p in sorted((ROOT / "crates").rglob("*.rs")) if in_scope(p)]
    return files


def strip_comments(src: str) -> tuple[str, int]:
    """Return (code_without_comments, comment_line_count)."""
    out: list[str] = []
    i, n = 0, len(src)
    commented_lines: set[int] = set()
    line = 1

    def blank_to_newline(start_line: int, end_line: int) -> None:
        for ln in range(start_line, end_line):
            commented_lines.add(ln)

    while i < n:
        c = src[i]
        two = src[i : i + 2]

        # Block comment (Rust nests them).
        if two == "/*":
            depth = 1
            i += 2
            start_line = line
            while i < n and depth > 0:
                if src[i] == "\n":
                    line += 1
                elif src[i : i + 2] == "/*":
                    depth += 1
                    i += 1
                elif src[i : i + 2] == "*/":
                    depth -= 1
                    i += 1
                i += 1
            blank_to_newline(start_line, line + 1)
            out.append(" ")
            continue

        # Line comment (covers //, ///, //!).
        if two == "//":
            commented_lines.add(line)
            while i < n and src[i] != "\n":
                i += 1
            continue

        # Raw / byte strings: r".." br".." r#".."# br##".."##.
        if c in "rb":
            j = i + (1 if c == "b" and i + 1 < n and src[i + 1] == "r" else 0)
            if j < n and src[j] == "r":
                k = j + 1
                hashes = 0
                while k < n and src[k] == "#":
                    hashes += 1
                    k += 1
                if k < n and src[k] == '"':
                    closer = '"' + "#" * hashes
                    end = src.find(closer, k + 1)
                    end = n if end == -1 else end + len(closer)
                    out.append(src[i:end])
                    line += src.count("\n", i, end)
                    i = end
                    continue
            # Byte string / byte char literal.
            if c == "b" and i + 1 < n and src[i + 1] in "\"'":
                if src[i + 1] == '"':
                    end = i + 2
                    while end < n:
                        if src[end] == "\\":
                            end += 2
                            continue
                        if src[end] == '"':
                            end += 1
                            break
                        if src[end] == "\n":
                            line += 1
                        end += 1
                    out.append(src[i:end])
                    i = end
                    continue
                m = re.match(r"b'(?:\\.|[^'\\])'", src[i:])
                if m:
                    out.append(m.group(0))
                    i += len(m.group(0))
                    continue

        # Raw string starting with r.
        if c == "r":
            k = i + 1
            hashes = 0
            while k < n and src[k] == "#":
                hashes += 1
                k += 1
            if k < n and src[k] == '"':
                closer = '"' + "#" * hashes
                end = src.find(closer, k + 1)
                end = n if end == -1 else end + len(closer)
                out.append(src[i:end])
                line += src.count("\n", i, end)
                i = end
                continue

        # Normal string.
        if c == '"':
            end = i + 1
            while end < n:
                if src[end] == "\\":
                    end += 2
                    continue
                if src[end] == '"':
                    end += 1
                    break
                if src[end] == "\n":
                    line += 1
                end += 1
            out.append(src[i:end])
            i = end
            continue

        # Char literal 'x' / escape (lifetimes fall through untouched).
        if c == "'":
            m = re.match(r"'(?:\\.|[^'\\])'", src[i:])
            if m:
                out.append(m.group(0))
                i += len(m.group(0))
                continue
            out.append(c)
            i += 1
            continue

        if c == "\n":
            line += 1
        out.append(c)
        i += 1

    code = "".join(out)
    # Collapse runs of blank lines left behind, strip trailing whitespace.
    lines = [ln.rstrip() for ln in code.split("\n")]
    collapsed: list[str] = []
    blanks = 0
    for ln in lines:
        if ln.strip() == "":
            blanks += 1
            if blanks <= 1:
                collapsed.append("")
        else:
            blanks = 0
            collapsed.append(ln)
    code = "\n".join(collapsed).strip() + "\n"
    return code, len(commented_lines)


def count_comments(path: Path) -> int:
    _, count = strip_comments(path.read_text())
    return count


def do_check() -> None:
    files = rust_files()
    total = 0
    rows = []
    for path in files:
        rel = path.relative_to(ROOT).as_posix()
        count = count_comments(path)
        total += count
        rows.append(f"[ ] TODO {rel} — {count} comment lines")
    header = (
        "# Comment sweep checklist — strip every code/rustdoc comment\n"
        "# Scope: juicebox2 crates EXCEPT crates/juicefront (handled separately)\n"
        "# Generated by scripts/comment_sweep.py check; strip with: check -> strip\n"
        f"# Files: {len(files)}, total comment lines: {total}\n\n"
    )
    CHECKLIST.write_text(header + "\n".join(rows) + "\n")
    print(f"{len(files)} files, {total} comment lines -> {CHECKLIST}")


def do_strip() -> None:
    files = rust_files()
    touched = 0
    for path in files:
        src = path.read_text()
        code, _ = strip_comments(src)
        if code != src:
            path.write_text(code)
            touched += 1
    subprocess.run(["cargo", "fmt"], cwd=ROOT, check=False)
    # Mark checklist DONE.
    if CHECKLIST.exists():
        text = CHECKLIST.read_text()
        text = text.replace("[ ] TODO ", "[x] DONE ")
        CHECKLIST.write_text(text)
    print(f"stripped {touched}/{len(files)} files, checklist updated")


if __name__ == "__main__":
    mode = sys.argv[1] if len(sys.argv) > 1 else "check"
    if mode == "check":
        do_check()
    elif mode == "strip":
        do_strip()
    else:
        sys.exit(f"unknown mode: {mode} (use check|strip)")
