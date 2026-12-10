#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Outils de scripts/release-sources.sh et scripts/release-publish.sh.

Bibliothèque standard seulement, toujours lancé avec « python3 -I ». Tout ce qui est lu ici
(listes de paquets, index, archives, réponses de snapshot.debian.org et de l'API GitHub) est
traité comme non fiable : noms validés, archives relues sans extraction (sauf les fichiers de
l'empreinte Osmose-Sources, écrits en O_EXCL dans un dossier neuf), tailles plafonnées.

Sous-commandes (DIR : dossier de la release, TAG : étiquette vX.Y.Z[-rc.N]) :
  check DIR VERSION_DEB      listes .sources.tsv et manifestes des deux images
  union DIR                  paquets sources de l'union (Source + Built-Using) : « src<TAB>version »
  index DIR TAG APT SNAP POOL LISTES MAX
                             vérifie les paquets sources téléchargés (APT/, SNAP/<src>=<version>/),
                             les range dans POOL/osmose-TAG-debian-sources/, écrit l'index dans DIR
                             et la liste des membres de chaque archive (LISTES/part-N.list) ;
                             affiche le nombre d'archives
  snapshot TROUSSEAU MKOSI_SOURCES MANQUANTS SORTIE GNUPGHOME
                             repli sur snapshot.debian.org (OSMOSE_SNAPSHOT_URL) : InRelease archivé
                             vérifié par gpgv, puis Sources.xz, puis chaque fichier ; publication de
                             première apparition du .dsc, puis celles des 48 dernières heures (suites
                             de la construction) ; un InRelease non reconnu est ignoré
  layout DIR TAG             ensemble exact des fichiers de la release et format de SHA256SUMS
  verify DIR TAG             archives des sources Debian relues membre par membre contre l'index,
                             union = index, .dsc et leurs fichiers
  osmose-tar ARCHIVE PRÉFIXE SORTIE
                             archive des sources d'Osmose : membres, crates vendues = entrées
                             « registry » de Cargo.lock ; extrait les entrées de l'empreinte
                             (packaging/sources-digest.sh) dans SORTIE ; affiche le nombre de crates
  osmose-digest DIR          valeur Osmose-Sources des listes (identique pour amd64 et arm64)
  sources-md DIR TAG EPOCH COMMIT DÉPÔT CRATES
                             SOURCES.md (anglais) sur la sortie standard
  notes DIR TAG DÉPÔT SERVEUR RUN COMMIT
                             notes de version (anglais) sur la sortie standard
  gh-releases TAG | gh-asset-id NOM | gh-leftovers DIR | gh-draft DIR | gh-assets-check DIR |
  gh-published DIR SHA256SUMS_DISTANT | gh-object | gh-compare | gh-release TAG
                             lecture des réponses de « gh api » (entrée standard)
"""

import hashlib
import http.client
import json
import lzma
import os
import re
import stat
import subprocess
import sys
import tarfile
import time
import urllib.error
import urllib.parse
import urllib.request

PREFIX = "[release-sources]"

ARCHES = {"amd64": "x86-64", "arm64": "arm64"}
IMAGE_SUFFIXES = (".qcow2", ".qcow2.sha256", ".manifest.json", ".sources.tsv")
OSMOSE_PACKAGES = ("osmose", "osmose-base")
TAG_RE = re.compile(r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-rc\.(0|[1-9][0-9]*))?")
# Noms de fichiers des paquets sources (téléchargés, index, archives).
FILE_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9.+~_-]*")
# Noms des fichiers de la release (SHA256SUMS, fichiers publiés).
ASSET_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*")
PKG_RE = re.compile(r"[a-z0-9][a-z0-9+.-]+")
VER_RE = re.compile(r"(?:[0-9]+:)?[A-Za-z0-9][A-Za-z0-9.+~-]*")
ARCH_RE = re.compile(r"[a-z0-9][a-z0-9-]*")
BUILT_USING_RE = re.compile(r"(\S+) \(= (\S+)\)")
SHA256_RE = re.compile(r"[0-9a-f]{64}")
DIGEST_RE = re.compile(r"sha256:[0-9a-f]{64}")
SUMS_LINE_RE = re.compile(r"([0-9a-f]{64})  ([A-Za-z0-9][A-Za-z0-9._-]*)")
TIMESTAMP_RE = re.compile(r"[0-9]{8}T[0-9]{6}Z")
# Repli snapshot.debian.org : publications de l'archive essayées après celle de première apparition
# (il y a 0, 6… 48 heures ; snapshot.debian.org renvoie vers la publication précédente la plus
# proche, et en importe une toutes les 6 heures environ).
SNAPSHOT_RECENT_HOURS = range(0, 49, 6)
SUITE_RE = re.compile(r"[a-z][a-z0-9-]*")
DIRECTORY_RE = re.compile(r"pool(/[A-Za-z0-9][A-Za-z0-9.+_-]*)+")
INDEX_HEADER = ("source", "version", "file", "size", "sha256", "part", "origin")
ORIGIN_APT = "deb.debian.org"
ORIGIN_SNAPSHOT = "snapshot.debian.org"
CHUNK = 1 << 20
MAX_LIST = 64 << 20
MAX_DSC = 1 << 20
MAX_JSON = 64 << 20
MAX_INRELEASE = 16 << 20
MAX_SOURCES_XZ = 512 << 20
MAX_SOURCES = 2 << 30
MAX_SOURCE_FILE = 4 << 30
# Archive tar GNU : fin d'archive et remplissage du dernier bloc, puis, par membre, en-tête,
# éventuel nom long (en-tête + bloc) et remplissage à 512 octets.
TAR_FIXED = 10240 + 1024
TAR_MEMBER = 1536
DIGEST_INPUTS = ("Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml", ".cargo", "crates")


class NotFound(Exception):
    pass


def q(value):
    """Valeur non fiable affichable dans un message."""
    text = str(value)
    return "".join(c if c.isprintable() else "?" for c in text[:200])


def die(msg):
    sys.stderr.write(f"{PREFIX} ERREUR : {msg}\n")
    raise SystemExit(1)


def log(msg):
    sys.stderr.write(f"{PREFIX} {msg}\n")


def tag_info(tag):
    m = TAG_RE.fullmatch(tag)
    if not m:
        die(f"étiquette invalide : « {q(tag)} » (attendu : vX.Y.Z ou vX.Y.Z-rc.N)")
    base = ".".join(m.group(1, 2, 3))
    rc = m.group(5)
    return {
        "tag": tag,
        "base": base,
        "deb": base if rc is None else f"{base}~rc.{rc}",
        "final": rc is None,
        "prerelease": m.group(1) == "0" or rc is not None,
        "prefix": "osmose-" + tag[1:],
        "debian_dir": f"osmose-{tag}-debian-sources",
        "index": f"osmose-{tag}-debian-sources.tsv",
        "osmose_tar": f"osmose-{tag}-sources.tar.xz",
    }


def image_files():
    return [f"osmose-vps-{arch}{suffix}" for arch in ARCHES for suffix in IMAGE_SUFFIXES]


def part_name(tag, n):
    return f"osmose-{tag}-debian-sources-{n}.tar"


def strip_epoch(version):
    return version.split(":", 1)[1] if ":" in version else version


def dsc_name(src, version):
    return f"{src}_{strip_epoch(version)}.dsc"


def safe_file_name(name):
    return isinstance(name, str) and len(name) <= 255 and FILE_RE.fullmatch(name) is not None


# ------------------------------------------------------------------ fichiers


def open_regular(path):
    """Ouvre un fichier ordinaire en lecture, sans suivre de lien symbolique."""
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
    except OSError as e:
        die(f"{q(os.path.basename(path))} illisible : {e.strerror}")
    f = os.fdopen(fd, "rb")
    if not stat.S_ISREG(os.fstat(f.fileno()).st_mode):
        f.close()
        die(f"{q(os.path.basename(path))} n'est pas un fichier ordinaire")
    return f


def read_bytes(path, limit):
    with open_regular(path) as f:
        data = f.read(limit + 1)
    if len(data) > limit:
        die(f"{q(os.path.basename(path))} : plus de {limit} octets")
    return data


def read_text(path, limit):
    try:
        return read_bytes(path, limit).decode("utf-8")
    except UnicodeDecodeError:
        die(f"{q(os.path.basename(path))} : encodage UTF-8 invalide")


def hash_file(path):
    h = hashlib.sha256()
    size = 0
    with open_regular(path) as f:
        while True:
            block = f.read(CHUNK)
            if not block:
                break
            size += len(block)
            h.update(block)
    return size, h.hexdigest()


def create_excl(path):
    """Crée un fichier neuf (jamais un fichier ou un lien déjà présent)."""
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC
    return os.open(path, flags, 0o644)


def write_excl(path, data):
    fd = create_excl(path)
    with os.fdopen(fd, "wb") as f:
        f.write(data)


# ------------------------------------------------------------------ listes des images


class Row:
    __slots__ = ("status", "package", "arch", "version", "source", "source_version", "built_using",
                 "osmose_sources")

    def __init__(self, cols):
        (self.status, self.package, self.arch, self.version, self.source, self.source_version,
         self.built_using, self.osmose_sources) = cols


def read_tsv(path):
    name = os.path.basename(path)
    text = read_text(path, MAX_LIST)
    if not text:
        die(f"{name} : liste vide")
    if not text.endswith("\n"):
        die(f"{name} : dernière ligne incomplète")
    rows = []
    for n, line in enumerate(text[:-1].split("\n"), 1):
        cols = line.split("\t")
        if len(cols) != 8:
            die(f"{name}, ligne {n} : {len(cols)} colonne(s) au lieu de 8")
        r = Row(cols)
        if r.status != "installed":
            die(f"{name}, ligne {n} : paquet {q(r.package)} dans l'état « {q(r.status)} » "
                "(installed attendu)")
        checks = ((r.package, PKG_RE, "nom de paquet"), (r.arch, ARCH_RE, "architecture"),
                  (r.version, VER_RE, "version"), (r.source, PKG_RE, "paquet source"),
                  (r.source_version, VER_RE, "version du paquet source"))
        for value, regex, what in checks:
            if not regex.fullmatch(value):
                die(f"{name}, ligne {n} : {what} invalide : « {q(value)} »")
        rows.append(r)
    return rows


def read_manifest(path, arch):
    name = os.path.basename(path)
    try:
        data = json.loads(read_bytes(path, MAX_JSON))
    except ValueError:
        die(f"{name} : JSON invalide")
    if not isinstance(data, dict) or not isinstance(data.get("config"), dict):
        die(f"{name} : manifeste mkosi inattendu")
    got = data["config"].get("architecture")
    if got != ARCHES[arch]:
        die(f"{name} : architecture « {q(got)} » ({ARCHES[arch]} attendue)")
    packages = data.get("packages")
    if not isinstance(packages, list) or not packages:
        die(f"{name} : liste de paquets absente")
    out = []
    for p in packages:
        if not isinstance(p, dict) or p.get("type") != "deb":
            die(f"{name} : entrée de paquet inattendue")
        t = (p.get("name"), p.get("architecture"), p.get("version"))
        if not all(isinstance(x, str) for x in t):
            die(f"{name} : entrée de paquet incomplète")
        out.append(t)
    return out


def built_using(row):
    out = []
    if not row.built_using:
        return out
    for item in row.built_using.split(","):
        item = item.strip()
        m = BUILT_USING_RE.fullmatch(item)
        if not m:
            die(f"Built-Using illisible pour {q(row.package)} : « {q(item)} »")
        src, ver = m.groups()
        if not PKG_RE.fullmatch(src) or not VER_RE.fullmatch(ver):
            die(f"Built-Using invalide pour {q(row.package)} : « {q(item)} »")
        out.append((src, ver))
    return out


def compute_union(rows):
    """Paquets sources des images : Source (sauf osmose et osmose-base) + Built-Using."""
    union = set()
    for r in rows:
        if r.package not in OSMOSE_PACKAGES:
            union.add((r.source, r.source_version))
        union.update(built_using(r))
    for src, _ in union:
        if src == "osmose":
            die("paquet source osmose dans l'union (paquet d'Osmose inattendu)")
    return sorted(union)


def fmt_pkgs(items):
    shown = ", ".join(" ".join(q(x) for x in t) for t in items[:5])
    return shown + (" …" if len(items) > 5 else "") if items else "rien"


def load_lists(directory, deb_version=None):
    """Lit et vérifie les listes et manifestes des deux images ; renvoie (lignes, empreinte)."""
    digests = set()
    all_rows = []
    for arch in ARCHES:
        rows = read_tsv(os.path.join(directory, f"osmose-vps-{arch}.sources.tsv"))
        manifest = read_manifest(os.path.join(directory, f"osmose-vps-{arch}.manifest.json"), arch)
        listed = [(r.package, r.arch, r.version) for r in rows]
        if len(set(listed)) != len(listed):
            die(f"osmose-vps-{arch}.sources.tsv : paquet en double")
        if len(set(manifest)) != len(manifest):
            die(f"osmose-vps-{arch}.manifest.json : paquet en double")
        only_list = sorted(set(listed) - set(manifest))
        only_manifest = sorted(set(manifest) - set(listed))
        if only_list or only_manifest:
            die(f"osmose-vps-{arch} : la liste des sources et le manifeste diffèrent "
                f"(liste seule : {fmt_pkgs(only_list)} ; manifeste seul : {fmt_pkgs(only_manifest)})")
        for pkg in OSMOSE_PACKAGES:
            found = [r for r in rows if r.package == pkg]
            if len(found) != 1:
                die(f"osmose-vps-{arch} : paquet {pkg} absent ou en double")
            if deb_version is not None and found[0].version != deb_version:
                die(f"osmose-vps-{arch} : {pkg} {q(found[0].version)} au lieu de {deb_version} "
                    "(version déduite de l'étiquette)")
        for r in rows:
            if r.package == "osmose":
                if not DIGEST_RE.fullmatch(r.osmose_sources):
                    die(f"osmose-vps-{arch} : champ Osmose-Sources du paquet osmose invalide "
                        f"(« {q(r.osmose_sources)} ») : paquet construit sans empreinte des sources")
                digests.add(r.osmose_sources)
            elif r.osmose_sources:
                die(f"osmose-vps-{arch} : champ Osmose-Sources inattendu pour {q(r.package)}")
        all_rows += rows
    if len(digests) != 1:
        die("empreintes Osmose-Sources différentes entre amd64 et arm64 (images de commits différents)")
    return all_rows, digests.pop()


def cmd_check(directory, deb_version):
    rows, _ = load_lists(directory, deb_version)
    union = compute_union(rows)
    print(f"{len(union)} paquets sources (Source + Built-Using) pour {len(rows)} paquets installés")


def cmd_union(directory):
    rows, _ = load_lists(directory)
    for src, ver in compute_union(rows):
        print(f"{src}\t{ver}")


def cmd_osmose_digest(directory):
    _, digest = load_lists(directory)
    print(digest)


# ------------------------------------------------------------------ deb822 (.dsc, Sources, Release)


def clearsigned_body(text, what):
    """Texte d'un message signé en clair (la signature est vérifiée ailleurs, ou pas du tout)."""
    lines = text.split("\n")
    if not lines or lines[0].rstrip("\r") != "-----BEGIN PGP SIGNED MESSAGE-----":
        return lines
    i = 1
    while i < len(lines) and lines[i].strip():
        i += 1
    body = []
    for line in lines[i + 1:]:
        if line.rstrip("\r") == "-----BEGIN PGP SIGNATURE-----":
            return body
        body.append(line[2:] if line.startswith("- ") else line)
    die(f"{q(what)} : signature PGP incomplète")


def paragraphs(lines, what):
    """Paragraphes deb822 : liste de dictionnaires (noms de champs en minuscules)."""
    out, cur, key = [], {}, None
    for raw in lines:
        line = raw.rstrip("\r")
        if not line.strip():
            if cur:
                out.append(cur)
            cur, key = {}, None
            continue
        if line[0] in " \t":
            if key is None:
                die(f"{q(what)} : ligne de continuation inattendue")
            cur[key] += "\n" + line.strip()
            continue
        name, sep, value = line.partition(":")
        if not sep or not name or " " in name:
            die(f"{q(what)} : ligne invalide « {q(line)} »")
        key = name.lower()
        if key in cur:
            die(f"{q(what)} : champ {q(name)} en double")
        cur[key] = value.strip()
    if cur:
        out.append(cur)
    return out


def checksums(fields, what):
    value = fields.get("checksums-sha256")
    if value is None:
        die(f"{q(what)} : champ Checksums-Sha256 absent")
    out, seen = [], set()
    for line in value.split("\n"):
        line = line.strip()
        if not line:
            continue
        parts = line.split()
        if len(parts) != 3 or not SHA256_RE.fullmatch(parts[0]) or not parts[1].isdigit():
            die(f"{q(what)} : ligne Checksums-Sha256 invalide « {q(line)} »")
        sha, size, name = parts
        if not safe_file_name(name):
            die(f"{q(what)} : nom de fichier refusé « {q(name)} »")
        if name in seen:
            die(f"{q(what)} : fichier {q(name)} cité deux fois")
        seen.add(name)
        out.append((name, int(size), sha))
    if not out:
        die(f"{q(what)} : Checksums-Sha256 vide")
    return out


def dsc_files(data, src, ver, what):
    """Fichiers cités par un .dsc dont Source et Version doivent correspondre."""
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError:
        die(f"{q(what)} : encodage UTF-8 invalide")
    paras = paragraphs(clearsigned_body(text, what), what)
    if len(paras) != 1:
        die(f"{q(what)} : un seul paragraphe attendu")
    fields = paras[0]
    if fields.get("source") != src or fields.get("version") != ver:
        die(f"{q(what)} : Source/Version « {q(fields.get('source'))} {q(fields.get('version'))} » "
            f"au lieu de « {src} {ver} »")
    files = checksums(fields, what)
    if any(name == dsc_name(src, ver) for name, _, _ in files):
        die(f"{q(what)} : le .dsc se cite lui-même")
    return files


# ------------------------------------------------------------------ index et archives


def find_download(src, ver, apt_dir, snap_dir):
    key = f"{src}={ver}"
    for base, origin in ((apt_dir, ORIGIN_APT), (snap_dir, ORIGIN_SNAPSHOT)):
        path = os.path.join(base, key)
        try:
            st = os.lstat(path)
        except FileNotFoundError:
            continue
        if not stat.S_ISDIR(st.st_mode):
            die(f"{q(key)} : dossier de téléchargement invalide")
        return path, origin
    die(f"sources introuvables : {src} {ver}")


def cmd_index(directory, tag, apt_dir, snap_dir, pool, listdir, part_max):
    t = tag_info(tag)
    try:
        part_max = int(part_max)
    except ValueError:
        die("taille maximale d'archive invalide")
    rows, _ = load_lists(directory)
    union = compute_union(rows)
    os.mkdir(pool, 0o755)
    flat = os.path.join(pool, t["debian_dir"])
    os.mkdir(flat, 0o755)
    known = {}
    entries = []
    for src, ver in union:
        path, origin = find_download(src, ver, apt_dir, snap_dir)
        names = sorted(os.listdir(path))
        for name in names:
            if not safe_file_name(name):
                die(f"{src} {ver} : nom de fichier refusé « {q(name)} »")
        dsc = dsc_name(src, ver)
        if dsc not in names:
            die(f"{src} {ver} : {dsc} absent")
        dsc_data = read_bytes(os.path.join(path, dsc), MAX_DSC)
        listed = dsc_files(dsc_data, src, ver, dsc)
        expected = {dsc} | {name for name, _, _ in listed}
        if set(names) != expected:
            die(f"{src} {ver} : fichiers en trop ({', '.join(sorted(set(names) - expected)) or 'aucun'}) "
                f"ou manquants ({', '.join(sorted(expected - set(names))) or 'aucun'})")
        files = [(dsc, len(dsc_data), hashlib.sha256(dsc_data).hexdigest())]
        for name, size, sha in listed:
            if hash_file(os.path.join(path, name)) != (size, sha):
                die(f"{src} {ver} : {name} ne correspond pas à {dsc} (taille ou SHA-256)")
            files.append((name, size, sha))
        for name, size, sha in files:
            here = os.path.join(path, name)
            if name in known:
                if known[name] != (size, sha):
                    die(f"{name} : deux contenus différents sous le même nom")
                os.unlink(here)
            else:
                os.rename(here, os.path.join(flat, name))
                known[name] = (size, sha)
        os.rmdir(path)
        entries.append((src, ver, origin, sorted(files)))

    # Archives d'au plus part_max octets, découpées entre paquets sources (ordre de l'union).
    part, used, assigned = 1, TAR_FIXED, {}
    for src, ver, _, files in entries:
        new = [(name, size) for name, size, _ in files if name not in assigned]
        need = sum(TAR_MEMBER + (size + 511) // 512 * 512 for _, size in new)
        if TAR_FIXED + need > part_max:
            die(f"{src} {ver} : {need} octets, trop pour une archive (maximum {part_max})")
        if used + need > part_max and used > TAR_FIXED:
            part, used = part + 1, TAR_FIXED
        for name, _ in new:
            assigned[name] = part
        used += need

    out = []
    for src, ver, origin, files in entries:
        for name, size, sha in files:
            out.append((src, ver, name, str(size), sha, str(assigned[name]), origin))
    out.sort()
    text = "\t".join(INDEX_HEADER) + "\n" + "".join("\t".join(r) + "\n" for r in out)
    write_excl(os.path.join(directory, t["index"]), text.encode("utf-8"))
    for n in range(1, part + 1):
        members = sorted(f"{t['debian_dir']}/{name}" for name, p in assigned.items() if p == n)
        write_excl(os.path.join(listdir, f"part-{n}.list"), ("\n".join(members) + "\n").encode("utf-8"))
    total = sum(size for size, _ in known.values())
    n_snap = sum(1 for e in entries if e[2] == ORIGIN_SNAPSHOT)
    log(f"index : {len(entries)} paquets sources ({n_snap} de snapshot.debian.org), "
        f"{len(known)} fichiers, {total} octets, {part} archive(s)")
    print(part)


def read_index(directory, t):
    path = os.path.join(directory, t["index"])
    text = read_text(path, MAX_LIST)
    lines = text.split("\n")
    if not text.endswith("\n") or lines[0] != "\t".join(INDEX_HEADER):
        die(f"{t['index']} : en-tête ou dernière ligne invalide")
    rows = []
    for n, line in enumerate(lines[1:-1], 2):
        cols = line.split("\t")
        if len(cols) != len(INDEX_HEADER):
            die(f"{t['index']}, ligne {n} : {len(cols)} colonne(s) au lieu de {len(INDEX_HEADER)}")
        src, ver, name, size, sha, part, origin = cols
        if (not PKG_RE.fullmatch(src) or not VER_RE.fullmatch(ver) or not safe_file_name(name)
                or not size.isdigit() or not SHA256_RE.fullmatch(sha) or not part.isdigit()
                or int(part) < 1 or origin not in (ORIGIN_APT, ORIGIN_SNAPSHOT)):
            die(f"{t['index']}, ligne {n} : entrée invalide")
        rows.append((src, ver, name, int(size), sha, int(part), origin))
    if not rows:
        die(f"{t['index']} : index vide")
    if len(set((r[0], r[1], r[2]) for r in rows)) != len(rows):
        die(f"{t['index']} : entrée en double")
    files = {}
    for src, ver, name, size, sha, part, _ in rows:
        if files.setdefault(name, (size, sha, part)) != (size, sha, part):
            die(f"{t['index']} : {name} décrit de deux façons")
    parts = sorted(set(r[5] for r in rows))
    if parts != list(range(1, len(parts) + 1)):
        die(f"{t['index']} : numéros d'archives non consécutifs")
    return rows, files, len(parts)


def cmd_layout(directory, tag):
    t = tag_info(tag)
    _, _, nparts = read_index(directory, t)
    expected = set(image_files()) | {t["osmose_tar"], t["index"], "SOURCES.md", "SHA256SUMS"}
    expected |= {part_name(tag, n) for n in range(1, nparts + 1)}
    actual = set(os.listdir(directory))
    extra = sorted(actual - expected)
    missing = sorted(expected - actual)
    if extra or missing:
        die(f"fichiers de la release : en trop {[q(x) for x in extra] or 'aucun'}, "
            f"manquants {missing or 'aucun'}")
    for name in sorted(actual):
        if not stat.S_ISREG(os.lstat(os.path.join(directory, name)).st_mode):
            die(f"{q(name)} n'est pas un fichier ordinaire")
    listed = parse_sums(read_text(os.path.join(directory, "SHA256SUMS"), MAX_LIST), "SHA256SUMS")
    if set(listed) != expected - {"SHA256SUMS"}:
        die("SHA256SUMS ne couvre pas exactement les fichiers de la release")


def parse_sums(text, what):
    if not text.endswith("\n"):
        die(f"{what} : dernière ligne incomplète")
    out = {}
    for line in text[:-1].split("\n"):
        m = SUMS_LINE_RE.fullmatch(line)
        if not m:
            die(f"{what} : ligne invalide « {q(line)} »")
        sha, name = m.groups()
        if name in out or name == "SHA256SUMS":
            die(f"{what} : {q(name)} inattendu ou en double")
        out[name] = sha
    if not out:
        die(f"{what} : vide")
    return out


def cmd_verify(directory, tag):
    t = tag_info(tag)
    lists, _ = load_lists(directory)
    union = compute_union(lists)
    rows, files, nparts = read_index(directory, t)
    in_index = sorted(set((r[0], r[1]) for r in rows))
    if in_index != union:
        missing = sorted(set(union) - set(in_index))
        extra = sorted(set(in_index) - set(union))
        die(f"index ≠ union des images : absents de l'index {fmt_pkgs(missing)} ; "
            f"en trop {fmt_pkgs(extra)}")
    dscs = {}
    prefix = t["debian_dir"] + "/"
    for n in range(1, nparts + 1):
        name_tar = part_name(tag, n)
        expected = {name for name, (_, _, p) in files.items() if p == n}
        seen = set()
        try:
            with open_regular(os.path.join(directory, name_tar)) as raw, \
                    tarfile.open(fileobj=raw, mode="r|") as tf:
                for m in tf:
                    if not m.isreg() or not m.name.startswith(prefix):
                        die(f"{name_tar} : membre inattendu « {q(m.name)} »")
                    name = m.name[len(prefix):]
                    if not safe_file_name(name) or name not in expected or name in seen:
                        die(f"{name_tar} : membre hors de l'index ou en double « {q(m.name)} »")
                    h = hashlib.sha256()
                    size = 0
                    keep = name.endswith(".dsc")
                    kept = []
                    src = tf.extractfile(m)
                    while True:
                        block = src.read(CHUNK)
                        if not block:
                            break
                        size += len(block)
                        h.update(block)
                        if keep:
                            kept.append(block)
                    want_size, want_sha, _ = files[name]
                    if (size, h.hexdigest()) != (want_size, want_sha):
                        die(f"{name_tar} : {name} différent de l'index (taille ou SHA-256)")
                    if keep:
                        if size > MAX_DSC:
                            die(f"{name} : .dsc trop gros")
                        dscs[name] = b"".join(kept)
                    seen.add(name)
        except tarfile.TarError as e:
            die(f"{name_tar} : archive illisible ({q(e)})")
        if seen != expected:
            die(f"{name_tar} : fichiers de l'index absents : {', '.join(sorted(expected - seen)[:5])}")
    for src, ver in union:
        dsc = dsc_name(src, ver)
        own = {r[2] for r in rows if (r[0], r[1]) == (src, ver)}
        if dsc not in own:
            die(f"{src} {ver} : {dsc} absent de l'index")
        listed = dsc_files(dscs[dsc], src, ver, dsc)
        if own != {dsc} | {name for name, _, _ in listed}:
            die(f"{src} {ver} : les fichiers de l'index ne sont pas ceux de {dsc}")
        for name, size, sha in listed:
            if files[name][:2] != (size, sha):
                die(f"{src} {ver} : {name} ne correspond pas à {dsc}")
    n_snap = len(set((r[0], r[1]) for r in rows if r[6] == ORIGIN_SNAPSHOT))
    print(f"{len(union)} paquets sources vérifiés ({len(files)} fichiers, {nparts} archive(s), "
          f"{n_snap} de snapshot.debian.org)")


# ------------------------------------------------------------------ sources d'Osmose


def safe_rel(rel):
    parts = rel.split("/")
    if (not rel or rel.startswith("/") or any(p in ("", ".", "..") for p in parts)
            or any(not c.isprintable() for c in rel)):
        return None
    return parts


def extract_member(root, parts, src):
    d = root
    for comp in parts[:-1]:
        d = os.path.join(d, comp)
        try:
            os.mkdir(d, 0o755)
        except FileExistsError:
            if not stat.S_ISDIR(os.lstat(d).st_mode):
                die(f"chemin inattendu dans l'archive : {q('/'.join(parts))}")
    fd = create_excl(os.path.join(d, parts[-1]))
    with os.fdopen(fd, "wb") as out:
        while True:
            block = src.read(CHUNK)
            if not block:
                break
            out.write(block)


def cmd_osmose_tar(path, prefix, outdir):
    if not re.fullmatch(r"osmose-[0-9][A-Za-z0-9.-]*", prefix):
        die(f"préfixe invalide : {q(prefix)}")
    if os.listdir(outdir):
        die("dossier d'extraction non vide")
    root = os.path.join(outdir, prefix)
    os.mkdir(root, 0o755)
    lock = None
    vendored = set()
    seen = set()
    has_vendor_config = False
    name_tar = os.path.basename(path)
    try:
        with open_regular(path) as raw, tarfile.open(fileobj=raw, mode="r|xz") as tf:
            for m in tf:
                if m.name == prefix and m.isdir():
                    continue
                if not m.name.startswith(prefix + "/"):
                    die(f"{name_tar} : membre hors de {prefix}/ : « {q(m.name)} »")
                rel = m.name[len(prefix) + 1:]
                parts = safe_rel(rel)
                if parts is None:
                    die(f"{name_tar} : chemin refusé « {q(m.name)} »")
                if rel in seen:
                    die(f"{name_tar} : membre en double « {q(m.name)} »")
                seen.add(rel)
                if not (m.isreg() or m.isdir() or m.issym()):
                    die(f"{name_tar} : type de membre refusé « {q(m.name)} »")
                if not m.isreg():
                    continue
                if len(parts) == 3 and parts[0] == "vendor" and parts[2] == "Cargo.toml":
                    vendored.add(parts[1])
                if rel == "cargo-vendor.toml":
                    has_vendor_config = True
                if rel == "Cargo.lock":
                    data = tf.extractfile(m).read(MAX_LIST + 1)
                    if len(data) > MAX_LIST:
                        die("Cargo.lock trop gros")
                    lock = data.decode("utf-8", errors="replace")
                    write_excl(os.path.join(root, "Cargo.lock"), data)
                elif parts[0] in DIGEST_INPUTS:
                    extract_member(root, parts, tf.extractfile(m))
    except (tarfile.TarError, lzma.LZMAError, EOFError) as e:
        die(f"{name_tar} : archive illisible ({q(e)})")
    if lock is None:
        die(f"{name_tar} : Cargo.lock absent")
    registry = sum(1 for line in lock.split("\n") if line.startswith('source = "registry+'))
    if len(vendored) != registry:
        die(f"{name_tar} : {len(vendored)} crates dans vendor/ pour {registry} entrées « registry » "
            "dans Cargo.lock")
    if registry and not has_vendor_config:
        die(f"{name_tar} : cargo-vendor.toml absent")
    print(registry)


# ------------------------------------------------------------------ snapshot.debian.org


class SameOriginRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        old = urllib.parse.urlsplit(req.full_url)
        new = urllib.parse.urlsplit(newurl)
        if (new.scheme, new.netloc) != (old.scheme, old.netloc):
            die(f"redirection refusée vers {q(new.scheme)}://{q(new.netloc)}")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


class Snapshot:
    def __init__(self, keyring, gnupghome, workdir):
        base = os.environ.get("OSMOSE_SNAPSHOT_URL", "https://snapshot.debian.org").rstrip("/")
        u = urllib.parse.urlsplit(base)
        local = u.hostname in ("127.0.0.1", "localhost", "::1")
        if (u.scheme != "https" and not (u.scheme == "http" and local)) or u.query or u.fragment \
                or u.username or u.password or not u.hostname:
            die(f"OSMOSE_SNAPSHOT_URL invalide : {q(base)} (https:// attendu)")
        self.base = base
        self.keyring = keyring
        self.gnupghome = gnupghome
        self.workdir = workdir
        self.opener = urllib.request.build_opener(SameOriginRedirect)
        try:
            self.pause = float(os.environ.get("OSMOSE_SNAPSHOT_RETRY_SLEEP", "5"))
        except ValueError:
            die("OSMOSE_SNAPSHOT_RETRY_SLEEP invalide")
        self.cache = {}
        # Même InRelease (plusieurs horodatages renvoient vers la même publication) : résultat réutilisé.
        self.by_digest = {}
        # Index dont l'InRelease n'est pas signé par le trousseau : (archive, horodatage, suite, composant).
        self.rejected = set()
        # Mêmes horodatages pour tous les paquets (cache) : maintenant, puis 6 h plus tôt, etc.
        now = time.time()
        self.recent = [time.strftime("%Y%m%dT%H%M%SZ", time.gmtime(now - hours * 3600))
                       for hours in SNAPSHOT_RECENT_HOURS]
        self.counter = 0

    def get(self, path, limit, fd=None, exact=None):
        """GET base+path : octets (≤ limit), ou écrits dans fd ; 4 essais pour les erreurs passagères."""
        url = self.base + path
        attempts = 4
        for attempt in range(1, attempts + 1):
            try:
                req = urllib.request.Request(url, headers={"User-Agent": "osmose-release-sources"})
                with self.opener.open(req, timeout=120) as r:
                    if fd is not None:
                        os.ftruncate(fd, 0)
                        os.lseek(fd, 0, os.SEEK_SET)
                    chunks, size = [], 0
                    while True:
                        block = r.read(CHUNK)
                        if not block:
                            break
                        size += len(block)
                        if size > limit:
                            die(f"{q(path)} : réponse trop grande (plus de {limit} octets)")
                        if fd is None:
                            chunks.append(block)
                        else:
                            os.write(fd, block)
                if exact is not None and size != exact:
                    raise ConnectionError(f"taille {size} au lieu de {exact}")
                return b"".join(chunks) if fd is None else None
            except urllib.error.HTTPError as e:
                if e.code == 404:
                    raise NotFound(path) from None
                if e.code not in (408, 429, 500, 502, 503, 504) or attempt == attempts:
                    die(f"{q(path)} : HTTP {e.code}")
                err = f"HTTP {e.code}"
            except (urllib.error.URLError, http.client.HTTPException, OSError) as e:
                if attempt == attempts:
                    die(f"{q(path)} : {q(e)}")
                err = q(e)
            log(f"{q(path)} : {err}, nouvel essai ({attempt}/{attempts - 1})")
            time.sleep(self.pause * 2 ** (attempt - 1))
        raise AssertionError("inaccessible")

    def tmp(self, label):
        self.counter += 1
        return os.path.join(self.workdir, f"{self.counter}-{label}")

    def gpgv(self, data, what):
        """Texte signé d'un InRelease, si au moins une signature vient du trousseau et aucune n'est
        mauvaise ; None sinon (l'index est ignoré, jamais utilisé)."""
        inp, out = self.tmp("InRelease"), self.tmp("InRelease.txt")
        write_excl(inp, data)
        r = subprocess.run(["gpgv", "--homedir", self.gnupghome, "--keyring", self.keyring,
                            "--status-fd", "1", "--output", out, inp],
                           stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                           check=False)
        blocks = []
        for line in r.stdout.decode("utf-8", errors="replace").splitlines():
            words = line.split()
            if len(words) < 2 or words[0] != "[GNUPG:]":
                continue
            if words[1] == "NEWSIG":
                blocks.append(set())
            elif blocks:
                blocks[-1].add(words[1])
        good = sum(1 for b in blocks if {"GOODSIG", "VALIDSIG"} <= b)
        bad = any("BADSIG" in b for b in blocks)
        if bad or good == 0:
            log(f"{q(what)} : signature non reconnue par le trousseau de l'archive Debian, index ignoré")
            return None
        return read_text(out, MAX_INRELEASE)

    def sources(self, archive, timestamp, suite, component):
        """Paquets sources (texte de Sources) d'une suite archivée, authentifiés ; None si absente
        ou si son InRelease n'est pas signé par le trousseau (clé ajoutée à self.rejected)."""
        key = (archive, timestamp, suite, component)
        if key in self.cache:
            return self.cache[key]
        root = f"/archive/{archive}/{timestamp}/dists/{suite}"
        what = f"{archive}/{timestamp}/{suite}/InRelease"
        try:
            inrelease = self.get(root + "/InRelease", MAX_INRELEASE)
        except NotFound:
            self.cache[key] = None
            return None
        dkey = (archive, hashlib.sha256(inrelease).hexdigest(), suite, component)
        if dkey not in self.by_digest:
            self.by_digest[dkey] = self.signed_sources(self.gpgv(inrelease, what), root, what, component)
        result = self.by_digest[dkey]
        if result is False:
            self.rejected.add(key)
            result = None
        self.cache[key] = result
        return result

    def signed_sources(self, signed, root, what, component):
        """Sources.xz désigné par un InRelease authentifié : texte, None si absent ; False pour un
        InRelease non signé par le trousseau (signed est alors None)."""
        if signed is None:
            return False
        fields = paragraphs(signed.split("\n"), what)
        if not fields:
            die(f"{q(what)} : vide")
        wanted = f"{component}/source/Sources.xz"
        entry = None
        for line in fields[0].get("sha256", "").split("\n"):
            parts = line.split()
            if len(parts) == 3 and parts[2] == wanted:
                entry = parts
        if entry is None:
            return None
        sha, size = entry[0], entry[1]
        if not SHA256_RE.fullmatch(sha) or not size.isdigit() or int(size) > MAX_SOURCES_XZ:
            die(f"{q(what)} : entrée {wanted} invalide")
        data = self.get(f"{root}/{wanted}", int(size), exact=int(size))
        if hashlib.sha256(data).hexdigest() != sha:
            die(f"{q(root)}/{wanted} : SHA-256 différent de l'InRelease")
        dec = lzma.LZMADecompressor()
        try:
            text = dec.decompress(data, MAX_SOURCES)
        except lzma.LZMAError:
            die(f"{wanted} : xz invalide")
        if not dec.eof:
            die(f"{wanted} : trop gros ou tronqué")
        return text.decode("utf-8", errors="replace")

    @staticmethod
    def stanza(text, src, ver):
        pkg_re = re.compile(rf"^Package: {re.escape(src)}$", re.MULTILINE)
        for m in pkg_re.finditer(text):
            start = text.rfind("\n\n", 0, m.start())
            start = 0 if start < 0 else start + 2
            end = text.find("\n\n", m.end())
            end = len(text) if end < 0 else end
            para = paragraphs(text[start:end].split("\n"), f"Sources ({src})")
            if len(para) == 1 and para[0].get("package") == src and para[0].get("version") == ver:
                return para[0]
        return None

    def fetch(self, src, ver, outdir, archives):
        dsc = dsc_name(src, ver)
        path = (f"/mr/package/{urllib.parse.quote(src, safe='')}/{urllib.parse.quote(ver, safe='')}"
                "/srcfiles?fileinfo=1")
        try:
            info = json.loads(self.get(path, MAX_JSON))
        except NotFound:
            die(f"{src} {ver} : inconnu de snapshot.debian.org")
        except ValueError:
            die(f"{src} {ver} : réponse JSON invalide de snapshot.debian.org")
        fileinfo = info.get("fileinfo") if isinstance(info, dict) else None
        if not isinstance(fileinfo, dict):
            die(f"{src} {ver} : réponse inattendue de snapshot.debian.org")
        places, seen = set(), set()
        for entries in fileinfo.values():
            for e in entries if isinstance(entries, list) else []:
                if isinstance(e, dict) and e.get("name") == dsc:
                    archive, ts = e.get("archive_name"), e.get("first_seen")
                    if archive in archives and isinstance(ts, str) and TIMESTAMP_RE.fullmatch(ts):
                        places.add((ts, archive))
                        seen.add(archive)
        # Publication de première apparition (toutes les suites), puis publications récentes (suites
        # de la construction) : l'image a été construite il y a quelques heures avec cette version,
        # alors que l'InRelease de première apparition peut être signé par une clé plus ancienne
        # que celles du trousseau.
        candidates = [(ts, archive, archives[archive][0]) for ts, archive in sorted(places)]
        candidates += [(ts, archive, archives[archive][2]) for archive in sorted(seen) for ts in self.recent]
        found, tried = None, []
        for ts, archive, suites in candidates:
            for suite in suites:
                for component in archives[archive][1]:
                    tried.append((archive, ts, suite, component))
                    text = self.sources(archive, ts, suite, component)
                    para = self.stanza(text, src, ver) if text else None
                    if para is not None:
                        found = (archive, ts, para)
                        break
                if found:
                    break
            if found:
                break
        if found is None:
            rejected = [f"{k[0]}/{k[1]}/{k[2]}" for k in tried if k in self.rejected]
            die(f"{src} {ver} : aucun index Sources signé par le trousseau (InRelease archivé) ne le "
                "contient sur snapshot.debian.org"
                + (f" ; signature non reconnue pour {len(rejected)} InRelease, dont "
                   f"{', '.join(q(r) for r in rejected[:3])}" if rejected else ""))
        archive, ts, para = found
        directory = para.get("directory", "")
        if not DIRECTORY_RE.fullmatch(directory) or "/../" in directory + "/":
            die(f"{src} {ver} : champ Directory invalide « {q(directory)} »")
        listed = checksums(para, f"Sources ({src} {ver})")
        if dsc not in {name for name, _, _ in listed}:
            die(f"{src} {ver} : {dsc} absent de l'index Sources")
        pkgdir = os.path.join(outdir, f"{src}={ver}")
        os.mkdir(pkgdir, 0o755)
        for name, size, sha in listed:
            if size > MAX_SOURCE_FILE:
                die(f"{name} : trop gros ({size} octets)")
            fd = create_excl(os.path.join(pkgdir, name))
            try:
                self.get(f"/archive/{archive}/{ts}/{directory}/{urllib.parse.quote(name)}", size,
                         fd=fd, exact=size)
            finally:
                os.close(fd)
            if hash_file(os.path.join(pkgdir, name)) != (size, sha):
                die(f"{name} : SHA-256 différent de l'index Sources signé")
        print(f"::warning::{src} {ver} : sources prises sur snapshot.debian.org "
              f"({archive} {ts}, index signé vérifié)", file=sys.stderr)


def comment_lines(text):
    return [line for line in text.split("\n") if not line.lstrip().startswith("#")]


def cmd_snapshot(keyring, mkosi_sources, missing, outdir, gnupghome):
    archives = parse_mkosi_sources(read_text(mkosi_sources, MAX_LIST), os.path.basename(mkosi_sources))
    pkgs = []
    for line in read_text(missing, MAX_LIST).split("\n"):
        if not line:
            continue
        src, sep, ver = line.partition("\t")
        if not sep or not PKG_RE.fullmatch(src) or not VER_RE.fullmatch(ver):
            die(f"liste des sources manquantes invalide : « {q(line)} »")
        pkgs.append((src, ver))
    os.mkdir(outdir, 0o755)
    work = outdir + ".tmp"
    os.mkdir(work, 0o700)
    snap = Snapshot(keyring, gnupghome, work)
    for src, ver in pkgs:
        snap.fetch(src, ver, outdir, archives)


def parse_mkosi_sources(text, what):
    """Archives Debian de la construction (commentaires « # » ignorés) :
    {nom : (suites à essayer, composants, suites de la construction)}."""
    out = {}
    for para in paragraphs(comment_lines(text), what):
        uri = para.get("uris", "")
        u = urllib.parse.urlsplit(uri)
        archive = u.path.rstrip("/").rsplit("/", 1)[-1]
        suites = para.get("suites", "").split()
        components = para.get("components", "").split()
        if (not re.fullmatch(r"debian(-security)?", archive) or not suites or not components
                or not all(SUITE_RE.fullmatch(s) for s in suites + components)):
            die(f"{what} : entrée inattendue ({q(uri)})")
        known, comps, build = out.setdefault(archive, ([], [], []))
        known.extend(s for s in suites if s not in known)
        build.extend(s for s in suites if s not in build)
        comps.extend(c for c in components if c not in comps)
    if "debian" not in out:
        die(f"{what} : archive debian absente")
    # Une version entre dans l'archive par unstable, ou par les mises à jour de la version stable.
    codename = next((s for s in out["debian"][0] if "-" not in s), None)
    extra = ["sid"] + ([f"{codename}-proposed-updates"] if codename else [])
    out["debian"][0].extend(s for s in extra if s not in out["debian"][0])
    return out


# ------------------------------------------------------------------ textes publiés (anglais)


def human(size):
    for unit in ("B", "KiB", "MiB", "GiB"):
        if size < 1024 or unit == "GiB":
            return f"{size} B" if unit == "B" else f"{size:.1f} {unit}"
        size /= 1024
    return f"{size:.1f} GiB"


def release_sizes(directory, names):
    return {name: os.lstat(os.path.join(directory, name)).st_size for name in names}


def cmd_sources_md(directory, tag, epoch, commit, repo_url, crates):
    t = tag_info(tag)
    if not epoch.isdigit() or not re.fullmatch(r"[0-9a-f]{40}", commit) or not crates.isdigit():
        die("paramètres de SOURCES.md invalides")
    if not re.fullmatch(r"https://[A-Za-z0-9.-]+/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo_url):
        die(f"adresse du dépôt invalide : {q(repo_url)}")
    rows, files, nparts = read_index(directory, t)
    _, digest = load_lists(directory)
    pkgs = sorted(set((r[0], r[1]) for r in rows))
    n_snap = len(set((r[0], r[1]) for r in rows if r[6] == ORIGIN_SNAPSHOT))
    total = sum(size for size, _, _ in files.values())
    parts = [part_name(tag, n) for n in range(1, nparts + 1)]
    sizes = release_sizes(directory, parts + [t["osmose_tar"]])
    dscs = sorted(r[2] for r in rows if r[2].endswith(".dsc"))
    example = next((d for d in dscs if d.startswith("linux_")), dscs[0])
    example_part = files[example][2]
    run = ""
    server = os.environ.get("GITHUB_SERVER_URL", "")
    run_id = os.environ.get("GITHUB_RUN_ID", "")
    if re.fullmatch(r"https://[A-Za-z0-9.-]+", server) and run_id.isdigit():
        run = f" by workflow run {repo_url}/actions/runs/{run_id}"
    lines = [
        f"# Osmose {tag}: corresponding source code",
        "",
        "This release publishes the Osmose VPS images (`osmose-vps-amd64.qcow2`, "
        "`osmose-vps-arm64.qcow2`) together with the complete corresponding source code of "
        "the software they contain, in the same place. Most of that software is licensed under "
        "the GNU GPL or the GNU LGPL, which require the source code to accompany the binaries.",
        "",
        "## Contents",
        "",
        "| File | Size | Contents |",
        "|---|---|---|",
        f"| `{t['osmose_tar']}` | {human(sizes[t['osmose_tar']])} | Osmose source code at tag "
        f"`{tag}` (commit `{commit}`): Rust workspace, packaging and image build scripts, mkosi "
        f"configuration, and the {crates} Rust crates it depends on (`vendor/`) |",
    ]
    for n, name in enumerate(parts, 1):
        lines.append(f"| `{name}` | {human(sizes[name])} | Debian source packages, part {n} of {nparts} |")
    lines += [
        f"| `{t['index']}` | | Index of the Debian source files: source package, version, file, "
        "size, SHA-256, part number, origin |",
        "| `osmose-vps-<arch>.sources.tsv` | | Every package installed in the image: dpkg status, "
        "package, architecture, version, source package, source version, `Built-Using`, "
        "`Osmose-Sources` |",
        "| `osmose-vps-<arch>.manifest.json` | | Package manifest written by mkosi |",
        "| `SHA256SUMS` | | SHA-256 of every other file of the release |",
        "",
        "## Debian source packages",
        "",
        f"{len(pkgs)} source packages, {len(files)} files, {human(total)}. They are the source "
        "packages of every package installed in the two images, at the exact installed version "
        "(dpkg `Source` field), plus the source packages named in `Built-Using` fields: for "
        "example the Linux kernel binary is built by `linux-signed-<arch>` from the `linux` "
        "source package. `Static-Built-Using` is informational and not included.",
        "",
        f"- {len(pkgs) - n_snap} were downloaded from deb.debian.org by APT, which checks every "
        "file against the `Sources` index of the signed `InRelease` (Debian archive keyring).",
        f"- {n_snap} were no longer on deb.debian.org and were downloaded from "
        "snapshot.debian.org, after checking the archived `InRelease` with the same keyring, "
        "then the `Sources` index, then every file.",
        "",
        "The origin of each file is in the index. To unpack a source package (needs `dpkg-dev`):",
        "",
        "```sh",
    ]
    lines += [f"tar -xf {name}" for name in parts]
    lines += [
        f"cd {t['debian_dir']}",
        f"dpkg-source -x {example}    # in part {example_part}",
        "```",
        "",
        "## Building Osmose from source",
        "",
        "```sh",
        f"tar -xJf {t['osmose_tar']}",
        f"cd {t['prefix']}",
        f"export SOURCE_DATE_EPOCH={epoch}    # commit time of {tag}",
        "cargo --config cargo-vendor.toml build --offline --locked --release",
        "```",
        "",
        f"`cargo-vendor.toml` points Cargo to the vendored crates as `{t['prefix']}/vendor`, "
        "relative to the parent directory: keep the directory name. The Rust toolchain version is "
        "given by `RUST_TOOLCHAIN` in `.github/workflows/build.yml`. The Debian packages and the "
        "images are then built with `packaging/build-deb.sh <arch>` and `scripts/build.sh <arch>` "
        "(see `README.md` and `image/README.md`).",
        "",
        "The `Osmose-Sources` field of the `osmose` package, also in `osmose-vps-<arch>.sources.tsv`, "
        "is the SHA-256 digest of the Rust sources computed by `packaging/sources-digest.sh`. Run "
        f"on this tree, it gives `{digest}`.",
        "",
        "## Provenance",
        "",
        f"Built from commit `{commit}`{run}. Check the files with `sha256sum -c SHA256SUMS`; see "
        "the release notes for the provenance attestation.",
        "",
        "## Redistribution",
        "",
        "If you redistribute an Osmose image, you must also provide these sources with it, for "
        "example by keeping all the files of this release together. A link to this release alone "
        "may not be enough once it is no longer the place where you distribute the image.",
        "",
        "## Contact",
        "",
        f"Questions about the source code: {repo_url}/issues",
        "",
    ]
    sys.stdout.write("\n".join(lines))


def cmd_notes(directory, tag, repo, server, run_id, commit):
    t = tag_info(tag)
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo) \
            or not re.fullmatch(r"https://[A-Za-z0-9.-]+", server) \
            or not run_id.isdigit() or not re.fullmatch(r"[0-9a-f]{40}", commit):
        die("paramètres des notes de version invalides")
    sums = parse_sums(read_text(os.path.join(directory, "SHA256SUMS"), MAX_LIST), "SHA256SUMS")
    names = sorted(sums) + ["SHA256SUMS"]
    sizes = release_sizes(directory, names)
    identity = f"{server}/{repo}/.github/workflows/build.yml@refs/tags/{tag}"
    lines = [f"# Osmose {tag}", ""]
    if t["prerelease"]:
        lines += [
            "> [!WARNING]",
            "> Pre-release: Osmose is not stable yet. Do not use it for important data.",
            "",
        ]
    lines += [
        "VPS images for amd64 and arm64, built and tested (image build and quick end-to-end "
        f"tests on both architectures) by workflow run {server}/{repo}/actions/runs/{run_id}, "
        f"from commit `{commit}`.",
        "",
        "## Files",
        "",
        "| File | Size |",
        "|---|---|",
    ]
    lines += [f"| `{name}` | {human(sizes[name])} |" for name in names]
    lines += [
        "",
        "## Verify",
        "",
        "```sh",
        "sha256sum -c osmose-vps-amd64.qcow2.sha256",
        "sha256sum -c --ignore-missing SHA256SUMS",
        f"gh attestation verify osmose-vps-amd64.qcow2 --repo {repo} \\",
        f"  --cert-identity {identity} \\",
        f"  --source-digest {commit} \\",
        "  --deny-self-hosted-runners",
        "```",
        "",
        "The provenance attestation covers every file listed in `SHA256SUMS`. `--cert-identity` "
        "checks the workflow and the tag, `--source-digest` the commit they were built from.",
        "",
        "## Source code",
        "",
        "The images contain free software, much of it under the GNU GPL and LGPL. The complete "
        "corresponding source code (Debian source packages at the installed versions, and the "
        "Osmose source code with its Rust dependencies) is published in this release: see "
        "`SOURCES.md`.",
        "",
        "**If you redistribute an image, provide these sources with it.**",
        "",
    ]
    sys.stdout.write("\n".join(lines))


# ------------------------------------------------------------------ réponses de l'API GitHub


def json_items(text, what):
    """Valeurs JSON successives (pages de « gh api --paginate ») ; les tableaux sont aplatis."""
    dec = json.JSONDecoder()
    i, n, out = 0, len(text), []
    while True:
        while i < n and text[i] in " \t\r\n":
            i += 1
        if i >= n:
            return out
        try:
            value, i = dec.raw_decode(text, i)
        except ValueError:
            die(f"{what} : JSON invalide")
        if isinstance(value, list):
            out.extend(value)
        else:
            out.append(value)


def stdin_json(what):
    data = sys.stdin.buffer.read(MAX_JSON + 1)
    if len(data) > MAX_JSON:
        die(f"{what} : réponse trop grande")
    return json_items(data.decode("utf-8", errors="replace"), what)


def assets_from_stdin():
    out = []
    for a in stdin_json("fichiers de la release"):
        if not isinstance(a, dict) or not isinstance(a.get("id"), int) or not isinstance(a.get("name"), str) \
                or not isinstance(a.get("size"), int):
            die("fichiers de la release : entrée inattendue")
        digest = a.get("digest")
        out.append({"id": a["id"], "name": a["name"], "size": a["size"],
                    "digest": digest if isinstance(digest, str) else None})
    names = [a["name"] for a in out]
    if len(set(names)) != len(names):
        die("fichiers de la release : nom en double")
    return out


def cmd_gh_releases(tag):
    tag_info(tag)
    for r in stdin_json("releases"):
        if not isinstance(r, dict):
            die("releases : entrée inattendue")
        if r.get("tag_name") != tag:
            continue
        published = r.get("published_at")
        if not isinstance(r.get("id"), int) or not isinstance(r.get("draft"), bool) \
                or not (published is None or isinstance(published, str)):
            die("releases : entrée inattendue")
        # published_at d'un brouillon : release déjà publiée puis remise en brouillon (si GitHub
        # garde cette date).
        print(f"{r['id']}\t{'true' if r['draft'] else 'false'}\t{'true' if published else 'false'}")


def cmd_gh_asset_id(name):
    found = [a for a in assets_from_stdin() if a["name"] == name]
    if len(found) != 1:
        die(f"{q(name)} absent de la release")
    print(found[0]["id"])


def local_sums(directory):
    return parse_sums(read_text(os.path.join(directory, "SHA256SUMS"), MAX_LIST), "SHA256SUMS")


def cmd_gh_leftovers(directory):
    expected = set(local_sums(directory)) | {"SHA256SUMS"}
    for a in assets_from_stdin():
        if a["name"] not in expected:
            log(f"fichier en trop dans le brouillon : {q(a['name'])}")
            print(a["id"])


def cmd_gh_draft(directory):
    """Brouillon existant : repris seulement si ses fichiers d'image (osmose-vps-*) sont ceux de ce
    run (même nom dans SHA256SUMS, même empreinte), c'est-à-dire une relance du même run. Sinon
    (release publiée puis remise en brouillon, brouillon d'un autre run), rien n'est écrasé."""
    sums = local_sums(directory)
    other = sorted(a["name"] for a in assets_from_stdin() if a["name"].startswith("osmose-vps-")
                   and a["digest"] != f"sha256:{sums.get(a['name'])}")
    if other:
        die(f"le brouillon contient d'autres fichiers d'image que ceux de ce run : "
            f"{', '.join(q(n) for n in other[:4])}{' …' if len(other) > 4 else ''}")
    print("draft")


def cmd_gh_assets_check(directory):
    sums = local_sums(directory)
    _, sums_sha = hash_file(os.path.join(directory, "SHA256SUMS"))
    want = dict(sums, SHA256SUMS=sums_sha)
    assets = {a["name"]: a for a in assets_from_stdin()}
    if set(assets) != set(want):
        die(f"fichiers de la release : en trop {sorted(q(x) for x in set(assets) - set(want)) or 'aucun'}, "
            f"manquants {sorted(set(want) - set(assets)) or 'aucun'}")
    for name, sha in sorted(want.items()):
        a = assets[name]
        if a["digest"] != f"sha256:{sha}":
            die(f"{name} : empreinte publiée {q(a['digest'])} différente de sha256:{sha}")
        if a["size"] != os.lstat(os.path.join(directory, name)).st_size:
            die(f"{name} : taille publiée différente du fichier local")
    print(f"{len(want)} fichiers publiés, noms et empreintes vérifiés")


def cmd_gh_published(directory, remote_sums):
    assets = {a["name"]: a for a in assets_from_stdin()}
    if "SHA256SUMS" not in assets:
        die("release publiée sans SHA256SUMS")
    data = read_bytes(remote_sums, MAX_LIST)
    if assets["SHA256SUMS"]["digest"] != "sha256:" + hashlib.sha256(data).hexdigest():
        die("SHA256SUMS téléchargé différent de son empreinte publiée")
    try:
        sums = parse_sums(data.decode("utf-8"), "SHA256SUMS publié")
    except UnicodeDecodeError:
        die("SHA256SUMS publié : encodage invalide")
    if set(assets) != set(sums) | {"SHA256SUMS"}:
        die("les fichiers publiés ne sont pas exactement ceux de SHA256SUMS")
    for name, sha in sums.items():
        if assets[name]["digest"] != f"sha256:{sha}":
            die(f"{q(name)} : empreinte publiée différente de SHA256SUMS")
    for name in image_files():
        if name not in sums:
            die(f"{name} absent de la release publiée")
        if hash_file(os.path.join(directory, name))[1] != sums[name]:
            die(f"{name} : la release publiée contient une autre image que celle de ce run")
    print("published")


def cmd_gh_object():
    items = stdin_json("référence git")
    obj = items[0].get("object") if len(items) == 1 and isinstance(items[0], dict) else None
    if not isinstance(obj, dict) or obj.get("type") not in ("commit", "tag") \
            or not isinstance(obj.get("sha"), str) or not re.fullmatch(r"[0-9a-f]{40}", obj["sha"]):
        die("référence git : réponse inattendue")
    print(f"{obj['type']} {obj['sha']}")


def cmd_gh_compare():
    items = stdin_json("comparaison")
    status = items[0].get("status") if len(items) == 1 and isinstance(items[0], dict) else None
    if not isinstance(status, str) or not re.fullmatch(r"[a-z]+", status):
        die("comparaison : réponse inattendue")
    print(status)


def cmd_gh_release(tag):
    items = stdin_json("release")
    r = items[0] if len(items) == 1 and isinstance(items[0], dict) else {}
    url = r.get("html_url")
    if r.get("tag_name") != tag or not isinstance(r.get("draft"), bool) or not isinstance(url, str) \
            or not re.fullmatch(r"https://[A-Za-z0-9./_~%+-]+", url):
        die("release : réponse inattendue")
    print(f"{'true' if r['draft'] else 'false'} {url}")


# ------------------------------------------------------------------ point d'entrée


COMMANDS = {
    "check": (cmd_check, 2),
    "union": (cmd_union, 1),
    "osmose-digest": (cmd_osmose_digest, 1),
    "index": (cmd_index, 7),
    "snapshot": (cmd_snapshot, 5),
    "layout": (cmd_layout, 2),
    "verify": (cmd_verify, 2),
    "osmose-tar": (cmd_osmose_tar, 3),
    "sources-md": (cmd_sources_md, 6),
    "notes": (cmd_notes, 6),
    "gh-releases": (cmd_gh_releases, 1),
    "gh-asset-id": (cmd_gh_asset_id, 1),
    "gh-leftovers": (cmd_gh_leftovers, 1),
    "gh-draft": (cmd_gh_draft, 1),
    "gh-assets-check": (cmd_gh_assets_check, 1),
    "gh-published": (cmd_gh_published, 2),
    "gh-object": (cmd_gh_object, 0),
    "gh-compare": (cmd_gh_compare, 0),
    "gh-release": (cmd_gh_release, 1),
}


def main(argv):
    global PREFIX
    if len(argv) < 2 or argv[1] not in COMMANDS or len(argv) - 2 != COMMANDS[argv[1]][1]:
        sys.stderr.write(__doc__)
        return 2
    if argv[1].startswith("gh-") or argv[1] == "notes":
        PREFIX = "[release-publish]"
    COMMANDS[argv[1]][0](*argv[2:])
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
