#!/usr/bin/env python3
"""The cleanup pass: what a review would ask to remove or rewrite.

    python3 checks/cleanup.py [--only unused,dupes,slop,deps,lints] [--users DIR...]
                              [--repeat N --crates a,b]

It reports and changes nothing. Each finding names a file and a line; a
finding that is kept on purpose goes, as printed, into
`checks/cleanup-accepted.txt` with a reason, and the next pass leaves it
out. The exit status is 1 while a finding is neither fixed nor accepted.

- unused: a public item no file of the repository names but its own.
- dupes:  the same run of code lines in two places.
- slop:   comments that are notes to self, code commented out, unused
          code let through by an attribute, the same doc paragraph twice.
- unsteady (with `--repeat N --crates a,b`): the tests of those crates
          run N times; a test that fails in some runs only is reported.
- lints:  clippy with the lints of slow paths, unstable logic and pointless
          code that the gate does not hold (checks/cleanup-lints.txt).
- deps:   a dependency a crate's manifest names and its code never uses.

Standard library only; `lints` and `deps` run cargo.
"""
import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

ACCEPTED = "checks/cleanup-accepted.txt"
# Files the pass reports nothing in (none here).
FROZEN_LISTS = []
FROZEN_DIRS = []
LINTS = "checks/cleanup-lints.txt"
# Folders each of whose entries stands alone: what two of them repeat is
# not reported (none here).
SELF_CONTAINED = ()
DUPE_LINES = 10  # a duplicate is at least this many significant lines
DUPE_TEST_LINES = 30  # in tests, where a case spelled out in full is often the point


def rust_files(root):
    out = subprocess.run(["git", "-C", root, "ls-files", "*.rs"], capture_output=True, text=True, check=True)
    return [p for p in out.stdout.split() if not p.startswith("crates/wire/fuzz/")]


def module_of(p):
    """The stand-alone entry `p` is in (`venues/pumpfun`), else None."""
    for top in SELF_CONTAINED:
        if p.startswith(top):
            return top + p[len(top):].split("/", 1)[0]
    return None


def apart(a, b):
    """`a` and `b` are in two different stand-alone folders."""
    return module_of(a) is not None and module_of(b) is not None and module_of(a) != module_of(b)


def is_test_path(p):
    parts = p.split("/")
    return "tests" in parts or "benches" in parts or p.endswith("/tests.rs") or "/tests/" in p or p.endswith("_tests.rs")


def strip_strings_and_comments(text, keep_strings=False):
    """The code of a file with string literals and comments blanked, lines
    kept; with `keep_strings`, the comments alone."""
    out = []
    i, n = 0, len(text)
    while i < n:
        c = text[i]
        if text.startswith("//", i):
            j = text.find("\n", i)
            j = n if j < 0 else j
            out.append(" " * (j - i))
            i = j
        elif text.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if text.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif text.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            out.append("".join(ch if ch == "\n" else " " for ch in text[i:j]))
            i = j
        elif c == "r" and re.match(r'r#*"', text[i:i + 10]) and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_")):
            m = re.match(r'r(#*)"', text[i:])
            end = '"' + m.group(1)
            j = text.find(end, i + len(m.group(0)))
            j = n if j < 0 else j + len(end)
            out.append(text[i:j] if keep_strings else '""' + "".join("\n" for ch in text[i:j] if ch == "\n"))
            i = j
        elif c == '"':
            j = i + 1
            while j < n and text[j] != '"':
                j += 2 if text[j] == "\\" else 1
            j += 1
            out.append(text[i:j] if keep_strings else '""' + "".join("\n" for ch in text[i:j] if ch == "\n"))
            i = j
        elif c == "'" and re.match(r"'(\\.|[^\\'])'", text[i:i + 4]) or text.startswith("'\\u{", i):
            j = text.find("'", i + 2) + 1
            out.append(text[i:j] if keep_strings else "' '")
            i = j
        else:
            out.append(c)
            i += 1
    return "".join(out)


class Repo:
    def __init__(self, root):
        self.root = root
        self.files = rust_files(root)
        self.text = {p: Path(root, p).read_text(encoding="utf-8", errors="replace") for p in self.files}
        self._code = {}
        self._tests = {}
        self._lit = {}

    def code(self, p):
        if p not in self._code:
            self._code[p] = strip_strings_and_comments(self.text[p])
        return self._code[p]

    def literal(self, p):
        """The code with its strings as written, for comparing code."""
        if p not in self._lit:
            self._lit[p] = strip_strings_and_comments(self.text[p], keep_strings=True)
        return self._lit[p]


# --- unused -------------------------------------------------------------

PUB_ITEM = re.compile(
    r"^[ \t]*pub(?:\([^)]*\))?[ \t]+(?:(?:const|async|unsafe|extern[ \t]+\"[^\"]*\")[ \t]+)*"
    r"(fn|struct|enum|trait|type|const|static|mod|union)[ \t]+(r#)?([A-Za-z_][A-Za-z0-9_]*)",
    re.M,
)


def find_unused(repo, users):
    """`users` are checkouts of other projects that build on the crates: a
    name they write counts as a use, since the crates' interface is theirs."""
    words = defaultdict(lambda: defaultdict(int))  # name -> file -> count
    token = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
    for p in repo.files:
        # Strings count: a path in an attribute (`deserialize_with = "..."`) is a use.
        for w in token.findall(repo.literal(p)):
            words[w][p] += 1
    for u in users:
        for f in Path(u).rglob("*.rs"):
            if "target" in f.parts or f.resolve().is_relative_to(Path(repo.root).resolve()):
                continue
            for w in set(token.findall(strip_strings_and_comments(f.read_text(errors="replace"), keep_strings=True))):
                words[w][str(f)] += 1
    # Names Markdown and manifests give (docs, macros) count as uses.
    extra = subprocess.run(["git", "-C", repo.root, "ls-files", "*.md", "*.toml"], capture_output=True, text=True).stdout.split()
    for p in extra:
        for w in set(token.findall(Path(repo.root, p).read_text(errors="replace"))):
            words[w][p] += 1
    out = []
    for p in repo.files:
        if is_test_path(p):
            continue
        code = repo.code(p)
        for m in PUB_ITEM.finditer(code):
            kind, name = m.group(1), m.group(3)
            if kind == "fn" and name in ("main", "new", "default", "fmt", "from", "drop"):
                continue
            uses = words.get(name, {})
            here = uses.get(p, 0)
            elsewhere = {f: c for f, c in uses.items() if f != p}
            line = code.count("\n", 0, m.start()) + 1
            before = code[:m.start()].rstrip().rsplit("\n", 1)[-1]
            if "cfg(test)" in before or in_test(repo, p, line):
                continue
            if here <= 1 and not elsewhere:
                out.append(f"unused {p}:{line} pub {kind} {name}: named nowhere else")
            elif here <= 1 and all(is_test_path(f) for f in elsewhere):
                out.append(f"unused {p}:{line} pub {kind} {name}: only tests name it")
    return out


# --- dupes --------------------------------------------------------------

def significant(line):
    s = line.strip()
    return s and s not in ("{", "}", "};", "})", ")", ");", "},", "]", "];", "),") and not s.startswith("use ")


def find_dupes(repo, tests):
    size = DUPE_TEST_LINES if tests else DUPE_LINES
    seen = defaultdict(list)  # hash -> [(file, first line, last line)]
    for p in repo.files:
        lines = repo.literal(p).split("\n")
        sig = [(i + 1, re.sub(r"\s+", " ", l.strip())) for i, l in enumerate(lines)
               if significant(l) and in_test(repo, p, i + 1) == tests]
        for k in range(len(sig) - size + 1):
            window = sig[k:k + size]
            h = hashlib.blake2b("\n".join(w for _, w in window).encode(), digest_size=12).digest()
            seen[h].append((p, window[0][0], window[-1][0], k))
    # Merge consecutive windows of the same pair of places into one range.
    pairs = defaultdict(list)
    for places in seen.values():
        if len(places) < 2 or len(places) > 6:
            continue
        a = places[0]
        for b in places[1:]:
            if a[0] == b[0] and abs(a[3] - b[3]) < size:
                continue  # overlapping windows of one file: a repeated short pattern
            if apart(a[0], b[0]):
                continue
            pairs[(a[0], b[0], a[3] - b[3])].append((a, b))
    out = []
    for (fa, fb, _), runs in pairs.items():
        runs.sort(key=lambda r: r[0][3])
        start = prev = runs[0]
        groups = []
        for r in runs[1:]:
            if r[0][3] == prev[0][3] + 1 and r[1][3] == prev[1][3] + 1:
                prev = r
                continue
            groups.append((start, prev))
            start = prev = r
        groups.append((start, prev))
        for s, e in groups:
            n = e[0][3] - s[0][3] + size
            out.append(f"dupe {fa}:{s[0][1]}-{e[0][2]} = {fb}:{s[1][1]}-{e[1][2]} ({n} lines)")
    out.sort(key=lambda f: -int(re.search(r"\((\d+) lines\)", f).group(1)))
    return out


# --- slop ---------------------------------------------------------------

NOTE = re.compile(r"//.*\b(TODO|FIXME|XXX|HACK)\b")
CODE_COMMENT = re.compile(
    r"^\s*//\s*(let (mut )?\w+(: [^=]+)? = .*;|(if|while|match) .*\{|for \w+ in .*\{|return .*;|(pub )?fn \w+\(|use [\w:]+(::\{.*\})?;"
    r"|[\w.:]+\(.*\)[?]?;|\w+ = .*;|\}( else \{)?)\s*$"
)
# A lint silenced that hides code nothing uses.
ALLOW = re.compile(r"#!?\[(?:allow|expect)\(((?:dead_code|unused\w*)[^)]*)\)\]")


def find_slop(repo):
    out = []
    docs = defaultdict(list)
    for p in repo.files:
        lines = repo.text[p].split("\n")
        para, para_start = [], 0
        for i, l in enumerate(lines, 1):
            if NOTE.search(l):
                out.append(f"slop {p}:{i} note to self: {l.strip()[:90]}")
            if CODE_COMMENT.match(l) and not l.strip().startswith(("///", "//!")):
                out.append(f"slop {p}:{i} code in a comment: {l.strip()[:90]}")
            m = ALLOW.search(l)
            if m:
                out.append(f"slop {p}:{i} silenced: {m.group(1).strip()}")
            s = l.strip()
            if s.startswith(("///", "//!")):
                text = s[3:].strip()
                if not para:
                    para_start = i
                if text:
                    para.append(text)
            else:
                if len(para) >= 3:
                    docs[" ".join(para)].append(f"{p}:{para_start}")
                para = []
    for text, where in docs.items():
        files = [w.rsplit(":", 1)[0] for w in where]
        if len(where) > 1 and not all(apart(x, y) for i, x in enumerate(files) for y in files[i + 1:]):
            out.append(f"slop {where[0]} doc paragraph repeated at {', '.join(where[1:])}: {text[:70].rstrip()}")
    return out


# --- tests --------------------------------------------------------------

def test_lines(repo, p):
    """The lines of `p` that are tests: all of a test file, else its
    `#[cfg(test)]` modules."""
    if p not in repo._tests:
        code = repo.code(p)
        if is_test_path(p):
            spans = [(1, code.count("\n") + 1)]
        else:
            spans = []
            for m in re.finditer(r"#\[cfg\(test\)\]\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*\{", code):
                depth, j = 1, m.end()
                while j < len(code) and depth:
                    depth += {"{": 1, "}": -1}.get(code[j], 0)
                    j += 1
                spans.append((code.count("\n", 0, m.start()) + 1, code.count("\n", 0, j) + 1))
        repo._tests[p] = spans
    return repo._tests[p]


def in_test(repo, p, line):
    return any(a <= line <= b for a, b in test_lines(repo, p))


def find_unsteady(root, crates, times):
    """Runs the tests of `crates` `times` times, all at once and loaded as a
    shared machine is: a test that fails in some runs and passes in others
    is unsteady. A test that fails in every run is a failure, reported too."""
    results = defaultdict(lambda: defaultdict(int))  # test -> outcome -> runs
    line = re.compile(r"^test (.+?) \.\.\. (ok|FAILED)$")
    for n in range(times):
        for c in crates:
            r = run(["cargo", "test", "--locked", "-p", c, "--all-features", "--no-fail-fast"], root)
            failed = 0
            for l in (r.stdout + r.stderr).splitlines():
                m = line.match(l.strip())
                if m:
                    results[(c, m.group(1))][m.group(2)] += 1
                    failed += m.group(2) == "FAILED"
            if r.returncode and not failed:
                sys.stderr.write(r.stderr[-4000:])
                results[(c, "(its tests did not build or run)")]["FAILED"] += 1
    out = []
    for (c, t), seen in sorted(results.items()):
        if seen["FAILED"] and seen["ok"]:
            out.append(f"unsteady {c}: {t} failed {seen['FAILED']} of {times} runs")
        elif seen["FAILED"]:
            out.append(f"unsteady {c}: {t} failed every run")
    return out


# --- lints and deps -----------------------------------------------------

def run(cmd, root):
    print("$", " ".join(cmd), file=sys.stderr)
    return subprocess.run(cmd, cwd=root, capture_output=True, text=True)


def find_lints(root, manifests):
    lints = [l.split("#")[0].strip() for l in Path(root, LINTS).read_text().splitlines()]
    flags = [x for l in lints if l for x in ("-W", l)]
    out = []
    for m in manifests:
        r = run(["cargo", "clippy", "--locked", *m, "--workspace", "--all-targets", "--all-features",
                 "--message-format=json", "--", *flags], root)
        for line in r.stdout.splitlines():
            try:
                msg = json.loads(line)
            except ValueError:
                continue
            d = msg.get("message") or {}
            if msg.get("reason") != "compiler-message" or d.get("level") != "warning" or not d.get("spans"):
                continue
            code = (d.get("code") or {}).get("code") or ""
            span = next((s for s in d["spans"] if s.get("is_primary")), d["spans"][0])
            base = m[1].rsplit("/", 1)[0] + "/" if m else ""
            out.append(f"lint {base}{span['file_name']}:{span['line_start']} {code}: {d['message']}")
        if r.returncode:
            sys.stderr.write(r.stderr[-4000:])
            out.append(f"lint {' '.join(m) or '.'}: clippy failed (exit {r.returncode})")
    return sorted(set(out))


def find_deps(root, manifests):
    """A dependency is used when its crate name appears in the crate's code."""
    out = []
    for m in manifests:
        meta = json.loads(run(["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1", *m], root).stdout)
        for pkg in meta["packages"]:
            folder = Path(pkg["manifest_path"]).parent
            code = ""
            for f in folder.rglob("*.rs"):
                if "target" not in f.parts:
                    code += strip_strings_and_comments(f.read_text(errors="replace"))
            build = (folder / "build.rs").exists()
            for dep in pkg["dependencies"]:
                name = (dep.get("rename") or dep["name"]).replace("-", "_")
                if re.search(rf"\b{name}\b", code):
                    continue
                if dep["kind"] == "build" and build:
                    continue
                rel = os.path.relpath(pkg["manifest_path"], root)
                out.append(f"deps {rel}: {dep['name']} ({dep['kind'] or 'normal'}) is never used")
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--root", default=str(Path(__file__).resolve().parent.parent))
    ap.add_argument("--only", default="unused,dupes,slop,deps,lints")
    ap.add_argument("--all", action="store_true", help="print the accepted findings too")
    ap.add_argument("--repeat", type=int, default=0, metavar="N",
                    help="with --crates: run their tests N times and report the unsteady ones")
    ap.add_argument("--crates", default="", help="the crates --repeat runs, comma-separated")
    ap.add_argument("--users", nargs="*", default=[], metavar="DIR",
                    help="checkouts of projects that use the crates: their uses count for `unused`")
    a = ap.parse_args()
    only = set(a.only.split(","))
    root = a.root
    manifests = [[]]
    repo = Repo(root)
    findings = []
    if "unused" in only:
        findings += find_unused(repo, a.users)
    if "dupes" in only:
        findings += find_dupes(repo, tests=False) + [f.replace("dupe ", "dupe-test ", 1) for f in find_dupes(repo, tests=True)]
    if "slop" in only:
        findings += find_slop(repo)
    if "deps" in only:
        findings += find_deps(root, manifests)
    if "lints" in only:
        findings += find_lints(root, manifests)
    if a.repeat and a.crates:
        findings += find_unsteady(root, a.crates.split(","), a.repeat)
    accepted_path = Path(root, ACCEPTED)
    accepted = set()
    if accepted_path.exists():
        for l in accepted_path.read_text().splitlines():
            if l.strip() and not l.startswith("#"):
                accepted.add(l.split("  # ")[0].strip())

    def key(f):  # line numbers move: a finding is its kind, file and words
        return re.sub(r":\d+(-\d+)?", "", f)

    frozen = set()
    for lst in FROZEN_LISTS:
        if Path(root, lst).exists():
            frozen |= {l.split()[1] for l in Path(root, lst).read_text().splitlines() if l.strip()}

    def thaw(f):
        files = re.findall(r"(?:^|\s)([\w./-]+\.rs)(?::\d|\b)", f)
        return not any(p in frozen or p.startswith(tuple(FROZEN_DIRS)) for p in files)

    findings = [f for f in findings if thaw(f)]
    keys = {key(x) for x in accepted}
    left = [f for f in findings if key(f) not in keys]
    for f in (findings if a.all else left):
        print(f)
    counts = defaultdict(int)
    for f in left:
        counts[f.split()[0]] += 1
    print(f"\n{len(left)} to fix or accept, {len(findings) - len(left)} accepted: "
          + ", ".join(f"{k} {v}" for k, v in sorted(counts.items())), file=sys.stderr)
    return 1 if left else 0


if __name__ == "__main__":
    sys.exit(main())
