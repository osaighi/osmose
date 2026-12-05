#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Avis des bibliothèques Rust tierces incluses dans les binaires d'Osmose.

Usage :
    third-party-notices.py --target <triple> [--manifest Cargo.toml] > avis.txt
    third-party-notices.py --metadata metadata.json > avis.txt   (tests)

Parcourt `cargo metadata` (résolution verrouillée, plateforme cible) depuis les membres du
workspace, en suivant les dépendances normales (ni `dev`, ni `build` : elles ne sont pas
livrées), et écrit pour chaque bibliothèque : nom, version, licence (expression SPDX déclarée),
dépôt, puis le texte des fichiers de licence et d'avis fournis par la bibliothèque (LICENSE*,
COPYING*, NOTICE*, COPYRIGHT*, UNLICENSE, dossier LICENSES/, champ `license-file`). Les textes
identiques ne sont écrits qu'une fois. Sortie déterministe (triée). Échoue (code 1) si une
bibliothèque ne déclare aucune licence.
"""

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys

LICENSE_NAME = re.compile(r"^(licen[cs]e|copying|notice|copyright|unlicense)([-_.].*)?$", re.IGNORECASE)
MAX_TEXT = 256 * 1024


def metadata(args):
    if args.metadata:
        with open(args.metadata, encoding="utf-8") as f:
            return json.load(f)
    cmd = ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", args.target]
    if args.manifest:
        cmd += ["--manifest-path", args.manifest]
    for extra in (["--offline"], []):
        r = subprocess.run(cmd + extra, capture_output=True, text=True, check=False)
        if r.returncode == 0:
            return json.loads(r.stdout)
    sys.stderr.write(r.stderr)
    raise SystemExit("cargo metadata a échoué")


def shipped(meta):
    """Paquets atteints depuis les membres du workspace par des dépendances normales."""
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    members = set(meta["workspace_members"])
    seen, stack = set(), list(members)
    while stack:
        pid = stack.pop()
        if pid in seen or pid not in nodes:
            continue
        seen.add(pid)
        for dep in nodes[pid].get("deps", []):
            kinds = [k.get("kind") for k in dep.get("dep_kinds", [])]
            if any(k is None for k in kinds):
                stack.append(dep["pkg"])
    return [p for p in meta["packages"] if p["id"] in seen and p["id"] not in members]


def read_text(path):
    try:
        if not os.path.isfile(path) or os.path.islink(path):
            return None
        with open(path, "rb") as f:
            data = f.read(MAX_TEXT)
    except OSError:
        return None
    return data.decode("utf-8", errors="replace").replace("\r\n", "\n").strip("\n")


def license_files(pkg):
    root = os.path.dirname(pkg["manifest_path"])
    found = []
    try:
        entries = sorted(os.listdir(root))
    except OSError:
        entries = []
    for name in entries:
        if LICENSE_NAME.match(name):
            found.append(os.path.join(root, name))
        elif name.upper() == "LICENSES" and os.path.isdir(os.path.join(root, name)):
            sub = os.path.join(root, name)
            found += [os.path.join(sub, n) for n in sorted(os.listdir(sub))]
    if pkg.get("license_file"):
        extra = os.path.normpath(os.path.join(root, pkg["license_file"]))
        if extra not in found:
            found.append(extra)
    texts = []
    for path in found:
        text = read_text(path)
        if text:
            texts.append((os.path.relpath(path, root), text))
    return texts


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--target")
    ap.add_argument("--manifest")
    ap.add_argument("--metadata")
    args = ap.parse_args()
    if not args.metadata and not args.target:
        ap.error("--target ou --metadata requis")
    meta = metadata(args)
    pkgs = sorted(shipped(meta), key=lambda p: (p["name"], p["version"]))
    missing = [f"{p['name']} {p['version']}" for p in pkgs if not (p.get("license") or p.get("license_file"))]
    if missing:
        raise SystemExit("licence non déclarée : " + ", ".join(missing))
    texts = {}
    out = [
        "Bibliothèques Rust tierces incluses dans les binaires d'Osmose",
        "=============================================================",
        "",
        "Chaque bibliothèque est listée avec la licence qu'elle déclare et les fichiers de licence",
        "et d'avis qu'elle fournit (les textes identiques renvoient au même numéro, en fin de fichier).",
        "Une expression « A OR B » laisse le choix entre les licences A et B.",
        "",
        f"{len(pkgs)} bibliothèques.",
        "",
    ]
    for p in pkgs:
        out.append(f"{p['name']} {p['version']}")
        out.append(f"  Licence : {p.get('license') or 'voir ' + p['license_file']}")
        if p.get("repository"):
            out.append(f"  Dépôt : {p['repository']}")
        # Noms des auteurs seulement (pas d'adresses électroniques).
        names = [re.sub(r"\s*<[^>]*>", "", a).strip() for a in p.get("authors") or []]
        if any(names):
            out.append(f"  Auteurs : {', '.join(n for n in names if n)}")
        files = license_files(p)
        if not files:
            out.append(
                "  Fichiers de licence : aucun fourni par la bibliothèque ; textes de référence dans "
                "/usr/share/common-licenses et sur https://spdx.org/licenses/"
            )
        for rel, text in files:
            digest = hashlib.sha256(text.encode()).hexdigest()
            if digest not in texts:
                texts[digest] = (len(texts) + 1, text)
            out.append(f"  {rel} : texte n° {texts[digest][0]}")
        out.append("")
    out.append("")
    out.append("Textes des licences et avis")
    out.append("===========================")
    for number, text in sorted(texts.values()):
        out.append("")
        out.append(f"--- texte n° {number} ---")
        out.append(text)
    sys.stdout.write("\n".join(out) + "\n")


if __name__ == "__main__":
    main()
