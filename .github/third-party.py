#!/usr/bin/env python3
"""Writes THIRD-PARTY.txt, the licenses of everything that ends up in the program.

  python3 .github/third-party.py          write the file, needs cargo, rust-src and ui/node_modules
  python3 .github/third-party.py --check  only see whether it is out of date, needs nothing else
"""
import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "THIRD-PARTY.txt"
# Texts that the packages lack, named after package and version so an update cannot keep an old one
ADDED = ROOT / ".github/licenses"
TARGETS = [
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "x86_64-pc-windows-msvc",
]
# Outside packages inside Rust's standard library on the targets above
STD_CRATES = ["addr2line", "adler2", "cfg-if", "gimli", "hashbrown", "libc", "memchr", "miniz_oxide", "object", "rustc-demangle"]
# Build tools that leave small helpers in the web page
UI_HELPERS = ["vite", "rolldown"]
ALLOWED = {
    "MIT", "MIT-0", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "BSD-2-Clause", "BSD-3-Clause", "0BSD", "ISC",
    "Zlib", "Unlicense", "CC0-1.0", "BSL-1.0", "Unicode-3.0", "CDLA-Permissive-2.0",
}
LICENSE_FILE = re.compile(r"(licen[sc]e|copying|copyright|notice|unlicense)", re.I)
NOT_SHIPPED = {"tests", "test", "benches", "examples", "fuzz", "node_modules"}
RULE = "=" * 80


def fingerprint():
    """Changes when a shipped package, the Rust version or an added text changes."""
    cargo = re.findall(r'name = "(.+)"\nversion = "(.+)"\nsource', (ROOT / "Cargo.lock").read_text())
    wanted = re.search(r"^\[dependencies\]\n(.*?)(?=^\[)", (ROOT / "Cargo.toml").read_text(), re.M | re.S)[1]
    ui = [
        (path, p["version"])
        for path, p in json.loads((ROOT / "ui/package-lock.json").read_text())["packages"].items()
        if path and (not p.get("dev") or path.split("node_modules/")[-1] in UI_HELPERS)
    ]
    added = [(p.name, p.read_text()) for p in sorted(ADDED.iterdir())]
    return hashlib.sha256(json.dumps([cargo, wanted, ui, rust_version(), added]).encode()).hexdigest()


def rust_version():
    return re.search(r"^FROM rust:([\d.]+)", (ROOT / "Dockerfile").read_text(), re.M)[1]


def run(*args):
    return subprocess.run(args, cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True).stdout


def license_texts(folder):
    found = []
    for base, dirs, files in os.walk(folder):
        dirs[:] = sorted(d for d in dirs if d.lower() not in NOT_SHIPPED)
        for name in sorted(files):
            if LICENSE_FILE.match(name) and Path(name).suffix not in {".rs", ".c", ".h", ".js", ".ts"}:
                found.append((Path(base) / name).read_text(errors="replace"))
    return found


def cargo_packages():
    """cargo tree knows which packages each target really uses, cargo metadata knows where they are."""
    used = set()
    for target in TARGETS:
        lines = run("cargo", "tree", "--offline", "--locked", "--target", target, "-e", "normal,no-proc-macro", "--prefix", "none")
        used |= {tuple(line.split()[:2]) for line in lines.splitlines()}
    for p in json.loads(run("cargo", "metadata", "--offline", "--locked", "--format-version", "1"))["packages"]:
        if p["source"] and (p["name"], "v" + p["version"]) in used:
            folder = Path(p["manifest_path"]).parent
            yield p["name"], p["version"], p["license"], p["repository"], license_texts(folder)


def rust_packages():
    found = run("rustc", "--version").split()[1]
    if found != rust_version():
        sys.exit(f"rustc is {found}, the Dockerfile uses {rust_version()}")
    root = Path(run("rustc", "--print", "sysroot").strip())
    source = root / "lib/rustlib/src/rust"
    library = source / "library"
    if not library.is_dir():
        sys.exit("The Rust library source is missing: rustup component add rust-src")
    home = "https://github.com/rust-lang/rust"

    texts = []
    for name in ["LICENSE-MIT", "LICENSE-APACHE", "Unicode-3.0.txt"]:
        path = next((p for p in [root / name, *sorted(root.glob(f"share/doc/rust*/**/{name}"))] if p.is_file()), None)
        if path is None:
            sys.exit(f"{name} not found in {root}")
        texts.append(path.read_text())
    for part in ["backtrace", "stdarch", "portable-simd"]:
        texts += license_texts(library / part)
    yield "Rust standard library", found, "(MIT OR Apache-2.0) AND Unicode-3.0", home, texts

    texts = license_texts(library / "compiler-builtins")
    yield "Rust compiler-builtins, with parts of musl and LLVM", found, "MIT AND Apache-2.0 WITH LLVM-exception AND (MIT OR Apache-2.0)", home, texts
    # The C library inside the Linux programs comes with Rust, so its text belongs to a Rust version
    yield "musl", f"rust-{found}", "MIT", "https://musl.libc.org", []
    texts = license_texts(source / "src/llvm-project/libunwind")
    yield "LLVM libunwind (Linux)", found, "Apache-2.0 WITH LLVM-exception", "https://github.com/llvm/llvm-project", texts

    for name in STD_CRATES:
        folder, = library.glob(f"vendor/{name}-[0-9]*")
        toml = (folder / "Cargo.toml").read_text()
        field = lambda key: re.search(rf'^{key} = "(.+)"', toml, re.M)[1]
        yield name, field("version"), field("license"), field("repository"), license_texts(folder)


def ui_packages():
    modules = ROOT / "ui/node_modules"
    todo = list(json.loads((ROOT / "ui/package.json").read_text())["dependencies"]) + UI_HELPERS
    seen = set()
    while todo:
        name = todo.pop()
        if name in seen:
            continue
        seen.add(name)
        p = json.loads((modules / name / "package.json").read_text())
        texts = license_texts(modules / name)
        if name in UI_HELPERS:
            # The rest of the file is about the tool itself, which does not ship
            texts = [t.split("# Licenses of bundled dependencies")[0] for t in texts]
        else:
            todo += p.get("dependencies", {})
        url = p.get("repository", "")
        url = url if isinstance(url, str) else url.get("url", "")
        yield name, p["version"], p.get("license"), re.sub(r"^git\+|\.git$", "", url), texts


def main():
    mark = f"Fingerprint: {fingerprint()}"
    if sys.argv[1:] == ["--check"]:
        if not OUT.is_file() or mark not in OUT.read_text().splitlines()[:12]:
            sys.exit("THIRD-PARTY.txt is out of date. Run: python3 .github/third-party.py")
        return

    listed, missing, unclear, texts = [], [], [], {}
    unused = {p.name for p in ADDED.iterdir()}
    for title, packages in [("Program", cargo_packages()), ("Rust itself", rust_packages()), ("Web page", ui_packages())]:
        listed.append(f"\n{title}\n")
        for name, version, terms, url, found in sorted(packages, key=lambda p: p[0].lower()):
            label = f"{name} {version}"
            listed.append(f"  {label}\n    {terms or 'no license named'}\n    {url or 'no address named'}\n")
            if not found:
                added = ADDED / f"{name}-{version}.txt"
                if added.is_file():
                    found = [added.read_text()]
                    unused.discard(added.name)
                else:
                    missing.append(f"  {label}, {terms}, {url}\n")
            parts = re.split(r" OR | AND |/", re.sub(r"[()]", "", terms or ""))
            if not set(parts) <= ALLOWED:
                unclear.append(f"  {label}: {terms}\n")
            for text in found:
                lines = [line.rstrip() for line in text.replace("\r", "").replace("\f", "\n").split("\n")]
                clean = "\n".join(lines).strip("\n")
                labels = texts.setdefault(" ".join(text.split()), (clean, []))[1]
                if label not in labels:
                    labels.append(label)

    if missing:
        sys.exit(f"No license text, add it to {ADDED.relative_to(ROOT)} as NAME-VERSION.txt:\n" + "".join(missing))
    if unused:
        sys.exit(f"Not needed any more in {ADDED.relative_to(ROOT)}: {', '.join(sorted(unused))}")
    if unclear:
        sys.exit("Look at these licenses by hand:\n" + "".join(unclear))
    body = [
        "WhoopSQL includes the software below. Each part keeps its own license.\n"
        "Where a package offers a choice of licenses, all its texts are here.\n"
        "Made by .github/third-party.py, do not edit by hand.\n"
        f"{mark}\n",
        *listed,
    ]
    for clean, labels in texts.values():
        body.append(f"\n{RULE}\n{', '.join(labels)}\n{RULE}\n\n{clean}\n")
    OUT.write_text("".join(body))
    print(f"{OUT.name}: {sum(e.startswith('  ') for e in listed)} packages, {len(texts)} texts, {OUT.stat().st_size // 1024} KB")


main()
