#!/usr/bin/env python3
"""Check wiki Markdown against the source catalogues without building Entropy."""

import argparse
from pathlib import Path
import re
import sys
from urllib.parse import unquote, urlsplit


ROOT = Path(__file__).resolve().parents[1]
HARNESS = ROOT / "crates/harness/src"
REPO = "/Quat3rnion/entropy"
ENV = r"\bENTROPY_[A-Za-z0-9_]+\b"
ENV_PATTERN = re.compile(ENV)
RUST_ENV_READ = re.compile(r'\benv::var(?:_os)?\s*\(\s*"([A-Z][A-Z0-9_]*)"')
ROUTE = re.compile(r"(?<![\w/.-])/api/[^\s?#,;\"'`]+")
SCRIPT = re.compile(r"(?<![\w/-])(?:\./)?(scripts/[\w./-]+)")
IDENTIFIER = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
CODE = re.compile(r"(?<!`)(`+)(?!`)(.+?)(?<!`)\1(?!`)")
FENCE = re.compile(r"^ {0,3}(`{3,}|~{3,})(.*)$")
LINK = re.compile(
    r"\[\[([^\]\n]+)\]\]|"  # GitHub wiki links: [[Page]] or [[Label|Page]]
    r"\[[^\]\n]*\]\(\s*(?:<([^>\n]+)>|([^\s)]+))"  # Inline link or image
    r"|^\s*\[[^\]\n]+\]:\s*(?:<([^>\n]+)>|(\S+))"  # Reference definition
    r"|<(https?://[^>\s]+)>"  # Autolink
)

LITERALS = {
    "api",              # GitLab token scope.
    "OK",               # Output from sha256sum.
    "SHA256SUMS",        # Generated release artifact.
    "None", "false",     # Rust and JSON literals.
}


def text(path):
    return path.read_text(encoding="utf-8")


def block(source, declaration):
    """Read a Rust declaration up to the closing brace at the same indent."""
    start = re.search(rf"^( *){re.escape(declaration)}", source, re.M)
    if not start:
        raise ValueError(f"missing Rust declaration: {declaration}")
    return source[start.end():].split("\n" + start[1] + "}", 1)[0]


def rust_names(source, declaration):
    return set(re.findall(r'=> "([\w-]+)"', block(source, declaration)))


def enum_names(source, enum):
    body = block(source, f"pub enum {enum} {{")
    variants = re.findall(r'(?:^    #\[serde\(rename = "([^"]+)"\)\]\n)?^    ([A-Z]\w*)[, ]',
                          body, re.M)
    return {rename or re.sub(r"(?<!^)(?=[A-Z])", "_", name).lower()
            for rename, name in variants}


def fields(source, struct):
    return set(re.findall(r"^    pub (\w+):", block(source, f"pub struct {struct} {{"), re.M))


def catalogues():
    env = set()
    for path in (ROOT / "crates").glob("*/src/**/*.rs"):
        env.update(RUST_ENV_READ.findall(text(path)))
    # ACP passes keys from this table to std::env::var(key). The shell
    # installer and backup tools read their own options via parameter expansion.
    acp = text(ROOT / "crates/cli/src/acp.rs")
    env.update(re.findall(rf'\("({ENV})", &mut config\.', acp))
    for name in ("install", "backup", "restore"):
        env.update(re.findall(rf"\$\{{({ENV})(?=[:}}])", text(ROOT / f"scripts/{name}.sh")))

    # Read the route macros directly. Native launch controls are not panel APIs.
    server = HARNESS / "server"
    sources = [server / "routes.rs", *sorted((server / "routes").glob("*.rs"))]
    paths = {
        path for source in sources
        for path in re.findall(
            r'"(?:GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)",\s*"(/api/[^"\s]+)",(?!\s*NativeLaunchCredential)',
            text(source).split("#[cfg(test)]", 1)[0])
    }
    routes = [
        re.compile("/".join(r"[^/]+" if part.startswith("{") else re.escape(part)
                            for part in path.split("/")))
        for path in paths
    ]
    # The HTTP tool catalogue uses tools::schemas(), plus editor and heartbeat
    # tools. schemas() uses Builtin::name, including delegated board tool names.
    tools = rust_names(text(HARNESS / "tools.rs"), "pub fn name(self)")
    tools |= rust_names(text(HARNESS / "board_tools.rs"), "pub fn name(self)")
    tools.update(re.findall(r'const NAME: &str = "(\w+)"', text(HARNESS / "sandbox_install.rs")))
    editor = text(HARNESS / "editor_chat.rs").split("const TOOLS:", 1)[1]
    tools.update(re.findall(r'"(\w+)"', editor.split("=", 1)[1].split(";", 1)[0]))
    tools.update(re.findall(r'const TOOL: &str = "(\w+)"', text(HARNESS / "goals/heartbeat.rs")))

    profiles = text(HARNESS / "profiles.rs")
    sandbox = text(HARNESS / "sandbox.rs")
    known = LITERALS | tools | fields(profiles, "ProfileConfig")
    known |= fields(sandbox, "ProjectSettings") | fields(sandbox, "WorkstationSettings")
    known |= rust_names(text(HARNESS / "board.rs"), "pub(crate) fn as_str(self)")
    known |= rust_names(text(HARNESS / "server.rs"), "pub fn check_display(")
    known |= rust_names(text(HARNESS / "storage.rs"), "fn name(self)")
    known |= enum_names(profiles, "MemoryMode") | enum_names(profiles, "ContextMode")
    known |= enum_names(text(HARNESS / "tool_permissions.rs"), "ToolPermission")
    known |= enum_names(text(HARNESS / "provider_config.rs"), "AuthSource")
    known.update(re.findall(r'const GENERAL: &str = "(\w+)"', profiles))
    known.update(env & {"PATH", "TMPDIR"})

    commands = set(re.findall(r'\(\s*"(/[a-z]+)",', text(HARNESS / "slash_commands.rs")))
    return env, routes, known, commands


def is_repo_file(path):
    candidate = (ROOT / path).resolve()
    return candidate.is_relative_to(ROOT) and candidate.is_file()


def check_code(code, env, routes, known, commands):
    for name in ENV_PATTERN.findall(code):
        if name not in env:
            yield f"unknown environment variable `{name}`"
    for route in ROUTE.findall(code):
        if not any(template.fullmatch(route) for template in routes):
            yield f"unknown API route `{route}`"
    for script in SCRIPT.findall(code):
        if ".." in Path(script).parts or not is_repo_file(script):
            yield f"missing script `{script}`"
    if IDENTIFIER.fullmatch(code) and not ENV_PATTERN.fullmatch(code) and code not in known:
        yield f"unknown identifier `{code}`"
    if re.fullmatch(r"/[a-z][a-z-]*(?:\s+.*)?", code):
        command = code.split()[0]
        # An existing root directory can also appear as an absolute path.
        if command not in commands and command != "/arboretum":
            yield f"unknown slash command `{command}`"


def check_link(target, pages, current_page):
    url = urlsplit(target)
    path = unquote(url.path)
    host = url.hostname
    if host == "raw.githubusercontent.com":
        prefix = f"{REPO}/main/"
        image = path.removeprefix(prefix)
        if not path.startswith(prefix + "docs/images/") or ".." in Path(image).parts or not is_repo_file(image):
            yield f"missing wiki image `{image}` (use docs/images/)"
    elif host in (None, "github.com") and path.startswith(REPO + "/blob/main/"):
        file = path.removeprefix(REPO + "/blob/main/")
        if not is_repo_file(file):
            yield f"missing repository file `{file}`"
    elif (not host and not url.scheme) or (host == "github.com" and (
        path == REPO + "/wiki" or path.startswith(REPO + "/wiki/")
    )):
        page = path.removeprefix(REPO + "/wiki").removeprefix("./").lstrip("/")
        slug = page.removesuffix(".md").replace(" ", "-") or (current_page if url.fragment else "Home")
        if slug not in pages:
            yield f"missing wiki page `{page}`"


def check_page(path, pages, catalogues):
    fence = None
    for number, line in enumerate(text(path).splitlines(), 1):
        marker = FENCE.match(line)
        if fence:
            if marker and marker[1].startswith(fence) and not marker[2].strip():
                fence = None
            continue
        if marker:
            fence = marker[1]
            continue
        for span in CODE.finditer(line):
            for error in check_code(span[2].strip(), *catalogues):
                yield f"{path}:{number}: {error}"
        for link in LINK.finditer(CODE.sub("", line)):
            target = link[1].split("|")[-1] if link[1] else next(filter(None, link.groups()[1:]), "")
            for error in check_link(target.strip(), pages, path.stem):
                yield f"{path}:{number}: {error}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("wiki_dir", nargs="?", type=Path, default=ROOT / "wiki")
    args = parser.parse_args()
    pages = {path.stem: path for path in sorted(args.wiki_dir.glob("*.md"))}
    if not pages:
        parser.error(f"no wiki pages in {args.wiki_dir}")
    sources = catalogues()
    errors = [error for path in pages.values() for error in check_page(path, pages, sources)]
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1
    print(f"Checked {len(pages)} wiki pages.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
