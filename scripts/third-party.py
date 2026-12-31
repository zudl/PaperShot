#!/usr/bin/env python3
"""third-party.py                  THIRD_PARTY.md of the apps for macOS and Windows and of the server
third-party.py linux <file>     that of the Linux package

The original notices, or no file. A package that ships without its notice: from its repository, at the revision it
was published from.
"""
import collections
import functools
import hashlib
import html
import io
import json
import pathlib
import re
import subprocess
import sys
import tarfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
SHIPPED = {
    "client": ["aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-pc-windows-msvc"],
    "server": ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"],
}
OUT = ROOT / "THIRD_PARTY.md"
if sys.argv[1:2] == ["linux"] and len(sys.argv) == 3:
    SHIPPED = {"client": ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]}
    OUT = pathlib.Path(sys.argv[2])
elif sys.argv[1:]:
    sys.exit(__doc__)
ACCEPTED = {
    "MIT", "Apache-2.0", "Zlib", "BSD-2-Clause", "BSD-3-Clause", "ISC", "Unicode-3.0", "CDLA-Permissive-2.0",
    "0BSD", "BSL-1.0", "CC0-1.0", "MIT-0", "Unlicense", "IJG",
}
FILES = ("LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE", "UNLICENSE")
UPSTREAM = ("LICENSE", "LICENSE.md", "LICENSE-MIT", "LICENSE-APACHE", "LICENSES/MIT.txt")
# The one inside Rust's target for musl, which the server is linked with.
MUSL = "musl-1.2.5"
MUSL_SHA256 = "a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4"


def cargo(part, *arguments):
    command = ["cargo", *arguments, "--locked"]
    return subprocess.run(command, cwd=ROOT / part, check=True, stdout=subprocess.PIPE, encoding="utf-8").stdout


@functools.cache
def fetch(url):
    """None: there is no such file."""
    command = ["curl", "-sSL", "--retry", "3", "--max-time", "60", "-w", "%{stderr}%{http_code}", url]
    done = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    status = done.stderr.decode()[-3:]
    if done.returncode or status not in ("200", "404"):
        sys.exit(f"{url}: {done.stderr.decode()}")
    return done.stdout if status == "200" else None


def upstream(package, folder):
    origin = folder / ".cargo_vcs_info.json"
    repository = re.match(r"https://github\.com/([^/]+/[^/]+?)(\.git)?/?$", package["repository"] or "")
    if not repository or not origin.exists():
        return []
    revision = json.loads(origin.read_text())["git"]["sha1"]
    found = [fetch(f"https://raw.githubusercontent.com/{repository[1]}/{revision}/{name}") for name in UPSTREAM]
    return [text.decode() for text in found if text]


def accepted(expression):
    """Every term of an AND needs one accepted choice; older manifests write "/" for OR."""
    terms = expression.replace("/", " OR ").replace("(", "").replace(")", "").split(" AND ")
    return all(any(choice.split(" WITH ")[0].strip() in ACCEPTED for choice in term.split(" OR ")) for term in terms)


shipped = {}
for part, targets in SHIPPED.items():
    names = set()
    for target in targets:
        tree = cargo(part, "tree", "--workspace", "-e", "normal", "--target", target, "--prefix", "none", "-f", "{p}")
        names |= {tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()}
    for package in json.loads(cargo(part, "metadata", "--format-version", "1"))["packages"]:
        key = (package["name"], "v" + package["version"])
        if package["source"] and key in names:
            shipped[key] = package

texts = collections.defaultdict(list)
originals = {}
problems = []


def add(text, user):
    """The same words in other lines are one text."""
    text = text.replace("\r\n", "\n").strip("\n").rstrip()
    key = " ".join(text.split())
    originals.setdefault(key, text)
    if user not in texts[key]:
        texts[key].append(user)


toolchain = subprocess.run(["rustc", "--print", "sysroot"], cwd=ROOT / next(iter(SHIPPED)), check=True,
                           stdout=subprocess.PIPE, encoding="utf-8").stdout.strip()
rust = pathlib.Path(toolchain) / "share/doc/rust"
mit = (rust / "licenses/MIT.txt").read_text(encoding="utf-8")
mit = mit[mit.index("Permission is hereby granted"):]

for (name, version), package in sorted(shipped.items()):
    licence = package["license"] or ""
    if not accepted(licence):
        problems.append(f"{name} {version}: licence {licence or 'missing'} is not on the accepted list")
    folder = pathlib.Path(package["manifest_path"]).parent
    files = sorted(f for f in folder.rglob("*") if f.name.upper().startswith(FILES) and f.suffix != ".rs" and f.is_file())
    found = [f.read_text(encoding="utf-8", errors="replace") for f in files]
    if not found:
        found = upstream(package, folder)
        # objc2 only links to the licence it names.
        if found and "MIT" in licence and not any("Permission is hereby granted" in text for text in found):
            found.append(mit)
    if not any(text.strip() for text in found):
        problems.append(f"{name} {version}: no licence text, neither in the package nor in {package['repository']}")
    for text in found:
        add(text, f"{name} {version[1:]} ({licence})")


def plain(page):
    text = html.unescape(re.sub(r"<[^>]+>", "", page[page.index("<body>"):] if "<body>" in page else page))
    return re.sub(r"\n\s*\n", "\n\n", re.sub(r"(?m)^[ \t]+|[ \t]+$", "", text))


library, *crates = (rust / "COPYRIGHT-library.html").read_text(encoding="utf-8").split("<h3>")
add(plain(library), "Rust standard library")
for crate in crates:
    name = plain(crate.split("</h3>")[0]).split()[-1]
    notices = re.findall(r"<pre>(.*?)</pre>", crate, re.DOTALL)
    # The page also lists tests and other systems. What programs are linked with lies in the toolchain, compiled.
    compiled = "lib" + re.sub(r"-\d.*", "", name).replace("-", "_") + "-*.rlib"
    if not notices and any(pathlib.Path(toolchain).glob("lib/rustlib/*/lib/" + compiled)):
        problems.append(f"{name}, in the Rust standard library: no licence text")
    for text in notices:
        add(html.unescape(text), f"{name} in the Rust standard library")

if "server" in SHIPPED:
    archive = fetch(f"https://musl.libc.org/releases/{MUSL}.tar.gz") or b""
    if hashlib.sha256(archive).hexdigest() == MUSL_SHA256:
        with tarfile.open(fileobj=io.BytesIO(archive)) as source:
            add(source.extractfile(f"{MUSL}/COPYRIGHT").read().decode(), f"{MUSL}, in the server")
    else:
        problems.append(f"{MUSL}: not the known archive")

if problems:
    sys.exit("\n".join(problems))
with open(OUT, "w", encoding="utf-8", newline="\n") as out:
    out.write("# Third-party software\n\nIn the apps and the server. SQLite, in the server, is in the public domain.\n")
    # Its licence asks for this sentence.
    if any("IJG" in (package["license"] or "") for package in shipped.values()):
        out.write("\nThis software is based in part on the work of the Independent JPEG Group.\n")
    for key, users in sorted(texts.items(), key=lambda item: item[1]):
        out.write("\n## " + ", ".join(users) + "\n\n~~~text\n" + originals[key] + "\n~~~\n")
print(f"THIRD_PARTY.md: {len(shipped)} packages, {len(texts)} texts")
