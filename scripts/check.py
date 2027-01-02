#!/usr/bin/env python3
import hashlib
import io
import os
import pathlib
import re
import shutil
import string
import subprocess
import sys
import tempfile
import tokenize
import tomllib
import urllib.request

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
H2_VERSION = "2.4.240"
H2_SHA256 = "29b70e427cc1c40cdc376283adbb0cc62853073797bb5fe5761f81fe73d57ce0"
H2_URL = (
    f"https://repo1.maven.org/maven2/com/h2database/h2/{H2_VERSION}/h2-{H2_VERSION}.jar"
)
IDENT_CHARS = frozenset(string.ascii_letters + string.digits + "_")
SKIP_DIRS = frozenset({".git", "target", "graphify-out", ".venv", "node_modules"})
HEREDOC_RE = re.compile(
    r"<<-?\s*(?:'([^']+)'|\"([^\"]+)\"|((?:\\.|[^\s;&|<>()\"'#])+))"
)


def iter_files(root: pathlib.Path, suffix: str) -> list[pathlib.Path]:
    found: list[pathlib.Path] = []
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = sorted(d for d in dirnames if d not in SKIP_DIRS)
        base = pathlib.Path(dirpath)
        found.extend(base / name for name in sorted(filenames) if name.endswith(suffix))
    return found


def scan_rs(path: pathlib.Path) -> list[str]:
    text = path.read_text(encoding="utf-8")
    n = len(text)
    i = 0
    line = 1
    out: list[str] = []
    while i < n:
        ch = text[i]
        if ch == "\n":
            line += 1
            i += 1
        elif ch == "/" and i + 1 < n and text[i + 1] == "/":
            end = text.find("\n", i)
            if end == -1:
                end = n
            out.append(f"{path}:{line}: forbidden comment")
            i = end
        elif ch == "/" and i + 1 < n and text[i + 1] == "*":
            start_line = line
            depth = 1
            i += 2
            while i < n and depth > 0:
                if text[i] == "\n":
                    line += 1
                    i += 1
                elif text[i] == "/" and i + 1 < n and text[i + 1] == "*":
                    depth += 1
                    i += 2
                elif text[i] == "*" and i + 1 < n and text[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    i += 1
            out.append(f"{path}:{start_line}: forbidden block comment")
        elif ch in ("r", "b", "c") and (i == 0 or text[i - 1] not in IDENT_CHARS):
            j = i
            if ch in ("b", "c") and j + 1 < n and text[j + 1] == "r":
                j += 1
            if text[j] == "r":
                k = j + 1
                while k < n and text[k] == "#":
                    k += 1
                if k < n and text[k] == '"':
                    hashes = k - (j + 1)
                    close = '"' + ("#" * hashes)
                    end = text.find(close, k + 1)
                    if end == -1:
                        break
                    line += text.count("\n", i, end + len(close))
                    i = end + len(close)
                    continue
            i += 1
        elif ch == '"':
            i += 1
            while i < n:
                if text[i] == "\\":
                    if i + 1 < n and text[i + 1] == "\n":
                        line += 1
                    i += 2
                elif text[i] == '"':
                    i += 1
                    break
                else:
                    if text[i] == "\n":
                        line += 1
                    i += 1
        elif ch == "'":
            if i + 1 < n and text[i + 1] == "\\":
                j = i + 2
                if j < n and text[j] in ("'", "\\"):
                    j += 1
                while j < n and text[j] not in ("'", "\n"):
                    j += 1
                if j < n and text[j] == "'":
                    i = j + 1
                    continue
            elif i + 2 < n and text[i + 1] != "\n" and text[i + 2] == "'":
                i += 3
                continue
            i += 1
        else:
            i += 1
    return out


def unescape_heredoc_delim(match: re.Match[str]) -> str:
    g1, g2, g3 = match.groups()
    if isinstance(g1, str):
        return g1
    if isinstance(g2, str):
        return g2
    assert isinstance(g3, str)
    return re.sub(r"\\(.)", r"\1", g3)


def scan_sh(path: pathlib.Path) -> list[str]:
    lines = path.read_text(encoding="utf-8").splitlines()
    out: list[str] = []
    heredocs: list[tuple[str, bool]] = []
    modes: list[str] = ["code"]
    for lineno, raw in enumerate(lines, 1):
        if heredocs:
            delim, strip_tabs = heredocs[0]
            candidate = raw.lstrip("\t") if strip_tabs else raw
            if candidate == delim:
                heredocs.pop(0)
            continue
        if lineno == 1 and raw.startswith("#!"):
            continue
        i = 0
        n = len(raw)
        at_word_start = True
        while i < n:
            mode = modes[-1]
            ch = raw[i]
            if mode == "single":
                if ch == "'":
                    modes.pop()
                i += 1
                at_word_start = False
            elif mode == "ansi":
                if ch == "\\" and i + 1 < n:
                    i += 2
                elif ch == "'":
                    modes.pop()
                    i += 1
                else:
                    i += 1
                at_word_start = False
            elif mode == "double":
                if ch == "\\" and i + 1 < n:
                    i += 2
                elif ch == '"':
                    modes.pop()
                    i += 1
                elif raw[i : i + 3] == "$((":
                    modes.append("arith")
                    i += 3
                elif raw[i : i + 2] == "$(":
                    modes.append("cmdsub")
                    i += 2
                    at_word_start = True
                    continue
                else:
                    i += 1
                at_word_start = False
            elif mode == "arith":
                if raw[i : i + 2] == "))":
                    modes.pop()
                    i += 2
                elif ch == "(":
                    modes.append("arith_paren")
                    i += 1
                else:
                    i += 1
                at_word_start = False
            elif mode == "arith_paren":
                if ch == ")":
                    modes.pop()
                elif ch == "(":
                    modes.append("arith_paren")
                i += 1
                at_word_start = False
            else:
                if ch == "\\" and i + 1 < n:
                    i += 2
                    at_word_start = False
                elif raw[i : i + 2] == "$'":
                    modes.append("ansi")
                    i += 2
                    at_word_start = False
                elif ch == "'":
                    modes.append("single")
                    i += 1
                    at_word_start = False
                elif ch == '"':
                    modes.append("double")
                    i += 1
                    at_word_start = False
                elif raw[i : i + 3] == "$((":
                    modes.append("arith")
                    i += 3
                    at_word_start = False
                elif raw[i : i + 2] == "$(":
                    modes.append("cmdsub")
                    i += 2
                    at_word_start = True
                elif ch == ")" and mode == "cmdsub":
                    modes.pop()
                    i += 1
                    at_word_start = False
                elif raw[i : i + 3] == "<<<":
                    i += 3
                    at_word_start = True
                elif raw[i : i + 2] == "<<":
                    match = HEREDOC_RE.match(raw, i)
                    if match is not None:
                        delim = unescape_heredoc_delim(match)
                        heredocs.append((delim, raw[i : i + 3] == "<<-"))
                        i = match.end()
                        at_word_start = True
                        continue
                    i += 2
                    at_word_start = True
                elif ch == "#" and at_word_start:
                    out.append(f"{path}:{lineno}: forbidden comment")
                    break
                elif ch in " \t;(&|<>":
                    i += 1
                    at_word_start = True
                else:
                    i += 1
                    at_word_start = False
    return out


def check_comments() -> None:
    bad: list[str] = []
    manifest = tomllib.loads((REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    members = manifest.get("workspace", {}).get("members", [])
    for member in members:
        for path in iter_files(REPO_ROOT / member, ".rs"):
            bad.extend(scan_rs(path))

    for path in iter_files(REPO_ROOT, ".py"):
        text = path.read_text(encoding="utf-8")
        bad.extend(
            f"{path}:{tok.start[0]}: forbidden comment"
            for tok in tokenize.generate_tokens(io.StringIO(text).readline)
            if tok.type == tokenize.COMMENT
            and not (tok.start == (1, 0) and tok.string.startswith("#!"))
        )

    for path in iter_files(REPO_ROOT, ".sh"):
        bad.extend(scan_sh(path))

    if bad:
        print("\n".join(bad), file=sys.stderr)
        sys.exit(1)


def run(cmd: list[str], env: dict[str, str] | None = None) -> None:
    result = subprocess.run(cmd, cwd=REPO_ROOT, env=env, check=False)
    if result.returncode != 0:
        sys.exit(result.returncode)


def require_tool(name: str) -> str:
    resolved = shutil.which(name)
    if resolved is None:
        print(f"Missing required tool: {name}", file=sys.stderr)
        sys.exit(1)
    return resolved


def resolve_tool(name: str, args: list[str]) -> list[str]:
    direct = shutil.which(name)
    if direct is not None:
        return [direct, *args]
    uvx = shutil.which("uvx")
    if uvx is not None:
        return [uvx, name, *args]
    print(f"Missing required tool: {name} (or uvx)", file=sys.stderr)
    sys.exit(1)


def file_matches_sha256(path: pathlib.Path, expected: str) -> bool:
    hasher = hashlib.sha256()
    try:
        with path.open("rb") as fh:
            while True:
                chunk = fh.read(65536)
                if not chunk:
                    break
                hasher.update(chunk)
    except OSError:
        return False
    return hasher.hexdigest() == expected


def resolve_h2_cache_dir() -> pathlib.Path:
    git_bin = shutil.which("git")
    if git_bin is not None:
        try:
            probe = subprocess.run(
                [git_bin, "rev-parse", "--git-common-dir"],
                cwd=REPO_ROOT,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                check=False,
            )
            raw = probe.stdout.strip()
            if probe.returncode == 0 and raw:
                git_dir = pathlib.Path(raw)
                if not git_dir.is_absolute():
                    git_dir = (REPO_ROOT / git_dir).resolve()
                if git_dir.is_dir():
                    return git_dir / "h2"
        except OSError:
            pass
    if os.name == "nt":
        local_app_data = os.environ.get("LOCALAPPDATA")
        if local_app_data is not None and local_app_data != "":
            return pathlib.Path(local_app_data) / "koma-server" / "h2"
    xdg_cache = os.environ.get("XDG_CACHE_HOME")
    base = (
        pathlib.Path(xdg_cache)
        if xdg_cache is not None and xdg_cache != ""
        else pathlib.Path.home() / ".cache"
    )
    return base / "koma-server" / "h2"


def ensure_h2_jar(env: dict[str, str]) -> None:
    for key in ("H2_JAR", "SERVER_JAR"):
        if env.get(key) == "":
            env.pop(key, None)
    if "H2_JAR" in env or "SERVER_JAR" in env:
        return

    cache_dir = resolve_h2_cache_dir()
    cached = cache_dir / f"h2-{H2_VERSION}.jar"
    if not (cached.is_file() and file_matches_sha256(cached, H2_SHA256)):
        cache_dir.mkdir(parents=True, exist_ok=True)
        tmp_path: pathlib.Path | None = None
        try:
            hasher = hashlib.sha256()
            with tempfile.NamedTemporaryFile(
                dir=cache_dir,
                prefix=f"h2-{H2_VERSION}.jar.",
                delete=False,
            ) as tmp:
                tmp_path = pathlib.Path(tmp.name)
                with urllib.request.urlopen(H2_URL, timeout=60) as resp:
                    while True:
                        chunk = resp.read(65536)
                        if not chunk:
                            break
                        hasher.update(chunk)
                        tmp.write(chunk)
            digest = hasher.hexdigest()
            if digest != H2_SHA256:
                print(
                    f"H2 jar checksum mismatch: expected {H2_SHA256}, got {digest}",
                    file=sys.stderr,
                )
                sys.exit(1)
            try:
                os.replace(tmp_path, cached)
                tmp_path = None
            except PermissionError:
                if not (cached.is_file() and file_matches_sha256(cached, H2_SHA256)):
                    raise
        finally:
            if tmp_path is not None and tmp_path.exists():
                tmp_path.unlink(missing_ok=True)
    env["H2_JAR"] = str(cached.resolve())


def main() -> None:
    if sys.argv[1:] == ["--comments-only"]:
        check_comments()
        print("Comment checks passed.")
        return

    cargo = require_tool("cargo")
    require_tool("java")

    check_comments()

    run([cargo, "fmt", "--all", "--", "--check"])
    run([cargo, "clippy", "--workspace", "--all-targets", "--", "-D", "warnings"])
    run(
        [
            cargo,
            "clippy",
            "-p",
            "suwayomi-server",
            "--all-targets",
            "--no-default-features",
            "--",
            "-D",
            "warnings",
        ]
    )
    wasm = [cargo, "clippy", "-p", "suwayomi-source-api", "--target", "wasm32-wasip2"]
    for features in ([], ["--features", "webview"]):
        run([*wasm, *features, "--", "-D", "warnings"])
    run(resolve_tool("ruff", ["format", "--check", "."]))
    run(resolve_tool("ruff", ["check", "--config", "pyproject.toml", "."]))
    run(resolve_tool("ty", ["check", "--project", "."]))

    test_env = dict(os.environ)
    ensure_h2_jar(test_env)
    run([cargo, "test", "--workspace"], env=test_env)

    print("All checks passed.")


if __name__ == "__main__":
    main()
