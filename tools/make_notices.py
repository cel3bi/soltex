"""Writes THIRD-PARTY-NOTICES.txt: every library built into Soltex, its licence and copyright.

    python tools/make_notices.py            write the file
    python tools/make_notices.py --check    fail when it is out of date (used by the tests on GitHub)

Fails when a library has a licence that can't be combined with GPL-3.0-or-later, or none at all.
"""

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "THIRD-PARTY-NOTICES.txt"
SHIPPED = {"soltex-app", "soltex-taskbar-helper", "soltex-cooling-helper"}
TARGET = "x86_64-pc-windows-msvc"
# In the order they are chosen when a library offers several.
COMPATIBLE = [
    "MIT", "MIT-0", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "BSD-2-Clause", "BSD-3-Clause", "ISC", "Zlib", "0BSD", "BSL-1.0",
    "Unlicense", "CC0-1.0", "Unicode-3.0", "Unicode-DFS-2016", "MPL-2.0", "OFL-1.1", "Ubuntu-font-1.0", "LicenseRef-UFL-1.0",
]
# Not crates, so cargo doesn't know them.
EXTRA = ROOT / "tools" / "notices"


def choose(expression: str, name: str) -> list[str]:
    """The licences used under an SPDX expression: one of each OR, all of each AND."""
    text = expression.replace("/", " OR ")
    tokens = re.findall(r"\(|\)|[^\s()]+(?: WITH [^\s()]+)?", text)

    def either():
        options = [both()]
        while tokens and tokens[0] == "OR":
            tokens.pop(0)
            options.append(both())
        usable = [option for option in options if option is not None]
        return min(usable, key=lambda option: [COMPATIBLE.index(item) for item in option]) if usable else None

    def both():
        parts = [single()]
        while tokens and tokens[0] == "AND":
            tokens.pop(0)
            parts.append(single())
        return None if None in parts else sorted({item for part in parts for item in part}, key=COMPATIBLE.index)

    def single():
        token = tokens.pop(0)
        if token == "(":
            inside = either()
            tokens.pop(0)
            return inside
        return [token] if token in COMPATIBLE else None

    chosen = either()
    if not chosen:
        sys.exit(f"{name}: its licence ({expression}) can't be used in Soltex.")
    return chosen


def licence_files(folder: Path, chosen: list[str]) -> list[Path]:
    files = sorted(path for path in folder.iterdir() if path.is_file() and re.match(r"(?i)(licen[cs]e|copying|unlicense|notice|copyright)", path.name))
    if len(files) < 2:
        return files
    # Of several files, the ones for the licences in use; NOTICE and COPYRIGHT always count.
    words = {word.split("-")[0].lower() for word in chosen}
    fitting = [path for path in files if any(word in path.name.lower() for word in words) or re.match(r"(?i)(notice|copyright)", path.name)]
    return fitting or files


def main() -> None:
    metadata = json.loads(
        subprocess.run(
            ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", TARGET], cwd=ROOT, check=True, capture_output=True
        ).stdout
    )
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    waiting = [identity for identity, package in packages.items() if package["name"] in SHIPPED]
    used = set()
    while waiting:
        identity = waiting.pop()
        if identity in used:
            continue
        used.add(identity)
        # Build scripts and test helpers aren't in the program.
        waiting += [dep["pkg"] for dep in nodes[identity]["deps"] if any(kind["kind"] is None for kind in dep["dep_kinds"])]

    texts: dict[str, list[str]] = {}
    for identity in used:
        package = packages[identity]
        if package["source"] is None:
            continue
        name = f"{package['name']} {package['version']}"
        chosen = choose(package["license"] or "", name)
        folder = Path(package["manifest_path"]).parent
        found = [path.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n").strip() for path in licence_files(folder, chosen)]
        authors = ", ".join(re.sub(r"\s*<[^>]*>", "", author) for author in package["authors"])
        if not found:
            # The library came without its licence text.
            found = [f"Copyright (c) {authors or 'the authors of ' + package['name']}"]
            found += [(EXTRA / "standard" / f"{licence}.txt").read_text(encoding="utf-8").strip() for licence in chosen]
        text = "\n\n".join(found)
        texts.setdefault(text, []).append(f"{name} ({' and '.join(chosen)})")

    line = "-" * 80
    parts = ["Soltex includes these free and open-source libraries. Thank you to everyone who wrote them."]
    for path in sorted(EXTRA.glob("*.txt")):
        parts.append(f"{line}\n{path.read_text(encoding='utf-8').strip()}")
    for text, names in sorted(texts.items(), key=lambda item: sorted(item[1])[0].lower()):
        parts.append(f"{line}\n" + "\n".join(sorted(names, key=str.lower)) + f"\n\n{text}")
    result = "\n\n".join(parts) + "\n"

    if "--check" in sys.argv:
        if not OUTPUT.exists() or OUTPUT.read_text(encoding="utf-8") != result:
            sys.exit("THIRD-PARTY-NOTICES.txt is out of date. Run: python tools/make_notices.py")
        return
    OUTPUT.write_text(result, encoding="utf-8", newline="\n")
    print(f"{OUTPUT.name}: {sum(map(len, texts.values()))} libraries, {len(texts)} licence texts")


if __name__ == "__main__":
    main()
