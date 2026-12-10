#!/usr/bin/env bash
# Auto-test hors ligne des scripts de publication (scripts/release-sources.sh,
# scripts/release_sources.py, scripts/release-publish.sh), sur des données synthétiques :
#   - étiquettes invalides refusées ; union des paquets sources (époque, Built-Using, binNMU,
#     osmose exclu) ; refus d'un paquet config-files, d'un écart liste/manifeste, d'un
#     Built-Using illisible, d'une version différente de l'étiquette ou de Cargo.toml, d'une
#     étiquette finale tant que le Maintainer est en @example.com ;
#   - fetch --git complet avec de faux apt-get, cargo et gh et un faux snapshot.debian.org local
#     (InRelease signé par une clé de test, renvoi d'un horodatage vers la publication précédente ;
#     sans gpg : SKIP) : noms de fichiers hostiles et signature inconnue refusés, publication plus
#     récente essayée après un InRelease de première apparition non reconnu ; commit de main
#     comparé par son empreinte ; archives découpées et reproductibles ;
#   - verify : succès, puis échec sur archive absente, membre altéré, paquet de l'union absent
#     de l'index, fichier en trop, empreinte Osmose-Sources ou nombre de crates différents ;
#   - publish contre un faux gh qui journalise ses appels : aucune écriture si verify échoue ;
#     none → create --draft … upload … edit --draft=false (en dernier) ; published → aucune
#     écriture ; contenu publié différent, plusieurs releases, étiquette déplacée → échec ;
#     brouillon existant du même run : fichiers en trop supprimés ; brouillon aux images d'un
#     autre run ou déjà publié → échec sans écriture ; brouillon publié par un tiers ou remplacé
#     (autre identifiant) pendant les envois → arrêt dès la lecture suivante, avant l'envoi
#     suivant ; délai de GitHub (brouillon absent de la liste juste après sa création, ou d'une
#     liste pendant les envois) → mêmes écritures que sans délai ; brouillon jamais listé, ou
#     supprimé pendant les envois → arrêt après 10 lectures, sans écriture de plus.
# Le dépôt n'est jamais modifié : les scripts sont copiés dans un dépôt git synthétique.
#
# Usage : scripts/release-selftest.sh   (root ou non ; coreutils, tar, xz, python3, git ;
#         gpg et gpgv facultatifs). Lignes PASS / FAIL / SKIP ; code de sortie 1 si un FAIL.
set -uo pipefail

REAL_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
N_FAIL=0
pass() { printf 'PASS  %s\n' "$*"; }
fail() { printf 'FAIL  %s\n' "$*"; N_FAIL=$((N_FAIL + 1)); }
skip() { printf 'SKIP  %s\n' "$*"; }

for tool in python3 git tar xz sha256sum; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        fail "outil manquant : $tool"
        exit 1
    fi
done

# Nom court : gpg-agent refuse un chemin de socket ($TMP/g/S.gpg-agent.browser) de plus de 106 caractères.
# Sans dossier temporaire, arrêt immédiat : les chemins « $TMP/… » (dont $TMP/bin, en tête du
# PATH) désigneraient sinon la racine du système.
if ! TMP=$(mktemp -d "${TMPDIR:-/tmp}/rst.XXXXXX") || [ ! -d "$TMP" ]; then
    fail "dossier temporaire impossible à créer (TMPDIR=${TMPDIR:-/tmp})"
    exit 1
fi
SERVER_PID=""
GPG_HOME=""
# shellcheck disable=SC2317 # appelée par trap
cleanup() {
    if [ -n "$SERVER_PID" ]; then
        kill "$SERVER_PID" 2>/dev/null
        wait "$SERVER_PID" 2>/dev/null
    fi
    if [ -n "$GPG_HOME" ]; then gpgconf --homedir "$GPG_HOME" --kill all >/dev/null 2>&1; fi
    rm -rf -- "$TMP"
}
trap cleanup EXIT

# Environnement isolé : ni configuration git de l'utilisateur, ni proxy pour le serveur local.
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 TZ=UTC
export GIT_AUTHOR_NAME="Osmose test" GIT_AUTHOR_EMAIL=test@example.com
export GIT_COMMITTER_NAME="Osmose test" GIT_COMMITTER_EMAIL=test@example.com
export GIT_AUTHOR_DATE="2026-01-01T00:00:00Z" GIT_COMMITTER_DATE="2026-01-01T00:00:00Z"
unset http_proxy HTTP_PROXY GITHUB_OUTPUT GITHUB_STEP_SUMMARY OSMOSE_SOURCES_PART_MAX OSMOSE_RELEASE_WORK
export no_proxy=127.0.0.1,localhost NO_PROXY=127.0.0.1,localhost
export GITHUB_REPOSITORY=example/osmose GITHUB_SERVER_URL=https://github.com GITHUB_RUN_ID=4242 GH_TOKEN=fake
export OSMOSE_RELEASE_RETRY_SLEEP=0 OSMOSE_RELEASE_LOOKUP_SLEEP=0 OSMOSE_SNAPSHOT_RETRY_SLEEP=0 OSMOSE_RELEASE_MIN_FREE=1
export FAKEGH_DIR="$TMP/gh" FAKE_LOG_DIR="$TMP/logs" FAKE_APT_POOL="$TMP/apt-pool"
mkdir -p "$FAKEGH_DIR/assets" "$FAKE_LOG_DIR" "$TMP/bin" "$TMP/work"
export PATH="$TMP/bin:$PATH"

# ------------------------------------------------------------------ dépôt synthétique

R="$TMP/repo"
mkdir -p "$R/scripts" "$R/packaging/debian" "$R/image/mkosi.sandbox/etc/apt/sources.list.d" "$R/crates/demo/src"
cp "$REAL_ROOT/scripts/release-sources.sh" "$REAL_ROOT/scripts/release_sources.py" \
    "$REAL_ROOT/scripts/release-publish.sh" "$R/scripts/"
cp "$REAL_ROOT/packaging/sources-digest.sh" "$R/packaging/"
cp "$REAL_ROOT/image/mkosi.sandbox/etc/apt/sources.list.d/mkosi.sources" "$R/image/mkosi.sandbox/etc/apt/sources.list.d/"
cat > "$R/Cargo.toml" <<'EOF'
[workspace]
resolver = "3"
members = ["crates/demo"]

[workspace.package]
version = "0.1.0"
edition = "2024"
repository = "https://github.com/example/osmose"
EOF
cat > "$R/Cargo.lock" <<'EOF'
version = 4

[[package]]
name = "demo"
version = "0.1.0"
dependencies = [
 "itoa",
 "ryu",
]

[[package]]
name = "itoa"
version = "1.0.11"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "0000000000000000000000000000000000000000000000000000000000000001"

[[package]]
name = "ryu"
version = "1.0.18"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "0000000000000000000000000000000000000000000000000000000000000002"
EOF
printf '[package]\nname = "demo"\nversion.workspace = true\nedition.workspace = true\n' > "$R/crates/demo/Cargo.toml"
printf 'fn main() {}\n' > "$R/crates/demo/src/main.rs"
for p in osmose osmose-base; do
    printf 'Package: %s\nVersion: @VERSION@\nMaintainer: Osmose contributors <maintainers@example.com>\n' "$p" \
        > "$R/packaging/debian/$p.control.in"
done
if ! { git -C "$R" -c init.defaultBranch=main init -q && git -C "$R" add -A &&
    git -C "$R" commit -q -m "Osmose de test" && git -C "$R" tag -a v0.1.0-rc.1 -m "Osmose 0.1.0-rc.1"; } >/dev/null 2>&1; then
    fail "dépôt git synthétique"
    exit 1
fi
COMMIT=$(git -C "$R" rev-parse HEAD)
TAGOBJ=$(git -C "$R" rev-parse refs/tags/v0.1.0-rc.1)
DIGEST=$(bash "$R/packaging/sources-digest.sh")
RS="$R/scripts/release-sources.sh"
RP="$R/scripts/release-publish.sh"
RSPY="$R/scripts/release_sources.py"
TAG=v0.1.0-rc.1

# ------------------------------------------------------------------ faux outils

cat > "$TMP/bin/apt-get" <<'EOF'
#!/usr/bin/env bash
# Faux apt-get : update vérifie la configuration isolée ; source copie depuis $FAKE_APT_POOL.
set -euo pipefail
printf 'apt-get %s\n' "$*" >> "$FAKE_LOG_DIR/apt.log"
[ -n "${APT_CONFIG:-}" ] && [ -f "$APT_CONFIG" ] || { echo "E: APT_CONFIG absent" >&2; exit 100; }
dir=$(sed -n 's/^Dir "\(.*\)";$/\1/p' "$APT_CONFIG")
list="$dir/etc/apt/sources.list.d/osmose.sources"
case " $* " in
    *" update "*)
        grep -q '^Types: deb-src$' "$list" && ! grep -q '^Types: deb$' "$list" &&
            grep -qxF "Signed-By: $OSMOSE_DEBIAN_KEYRING" "$list" || { echo "E: sources" >&2; exit 100; }
        exit 0 ;;
    *" --download-only --only-source source "*)
        spec=${*: -1}
        [ -d "$FAKE_APT_POOL/$spec" ] || { echo "E: Unable to find a source package for $spec" >&2; exit 100; }
        cp "$FAKE_APT_POOL/$spec"/* .
        exit 0 ;;
esac
echo "E: appel inattendu" >&2
exit 100
EOF

cat > "$TMP/bin/cargo.py" <<'EOF'
# Faux « cargo vendor » : un dossier par entrée « registry » de Cargo.lock.
import os
import sys

if sys.argv[1:] != ["vendor", "--locked", "--versioned-dirs", "vendor"] or not os.environ.get("CARGO_HOME"):
    sys.exit("cargo (faux) : appel inattendu")
if os.environ.get("FAKE_CARGO_FAIL"):
    sys.exit("cargo (faux) : échec demandé")
with open("Cargo.lock", encoding="utf-8") as f:
    blocks = f.read().split("[[package]]")[1:]
for block in blocks:
    fields = dict(line.split(" = ", 1) for line in block.strip().split("\n") if " = " in line)
    if fields.get("source", "").startswith('"registry+'):
        name, ver = fields["name"].strip('"'), fields["version"].strip('"')
        d = os.path.join("vendor", f"{name}-{ver}")
        os.makedirs(os.path.join(d, "src"))
        with open(os.path.join(d, "Cargo.toml"), "w", encoding="utf-8") as f:
            f.write(f'[package]\nname = "{name}"\nversion = "{ver}"\n')
        with open(os.path.join(d, "src", "lib.rs"), "w", encoding="utf-8") as f:
            f.write("// test\n")
print('[source.crates-io]\nreplace-with = "vendored-sources"\n\n[source.vendored-sources]\ndirectory = "vendor"')
EOF
printf '#!/usr/bin/env bash\nexec python3 -I "%s" "$@"\n' "$TMP/bin/cargo.py" > "$TMP/bin/cargo"

cat > "$TMP/bin/gh.py" <<'EOF'
# Faux gh : releases simulées dans $FAKEGH_DIR/state.json, chaque appel journalisé.
import hashlib
import json
import os
import sys

D = os.environ["FAKEGH_DIR"]
ARGS = sys.argv[1:]
with open(os.path.join(D, "log"), "a", encoding="utf-8") as f:
    f.write(" ".join(ARGS) + "\n")
with open(os.path.join(D, "state.json"), encoding="utf-8") as f:
    S = json.load(f)


def save():
    tmp = os.path.join(D, "state.json.tmp")
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(S, f)
    os.replace(tmp, os.path.join(D, "state.json"))


def fail(msg):
    sys.stderr.write(f"gh (faux) : {msg}\n")
    sys.exit(1)


def public_asset(a):
    return {k: a[k] for k in ("id", "name", "size", "digest")}


def public_release(r):
    out = {k: r[k] for k in ("id", "tag_name", "draft", "prerelease", "name")}
    out["published_at"] = r.get("published_at")
    tag = r["tag_name"] if not r["draft"] else f"untagged-{r['id']}"
    out["html_url"] = f"https://github.com/{S['repo']}/releases/tag/{tag}"
    out["assets"] = [public_asset(a) for a in r["assets"]]
    return out


def new_id():
    S["next_id"] += 1
    return S["next_id"]


def by_tag(tag):
    rels = [r for r in S["releases"] if r["tag_name"] == tag]
    if len(rels) != 1:
        fail(f"release introuvable ou ambiguë : {tag}")
    return rels[0]


def by_id(rid):
    for r in S["releases"]:
        if r["id"] == rid:
            return r
    fail("HTTP 404")


def api(argv):
    method, headers, path, i = "GET", [], None, 0
    while i < len(argv):
        a = argv[i]
        if a == "--paginate":
            pass
        elif a in ("-X", "--method"):
            method, i = argv[i + 1], i + 1
        elif a == "-H":
            headers.append(argv[i + 1])
            i += 1
        elif a.startswith("-"):
            fail(f"option inattendue : {a}")
        elif path is None:
            path = a
        else:
            fail("argument en trop")
        i += 1
    prefix = f"repos/{S['repo']}/"
    if path is None or not path.startswith(prefix):
        fail(f"chemin inattendu : {path}")
    p = path[len(prefix):]
    parts = p.split("/")
    if method == "GET" and p == "releases?per_page=100":
        # Délai de GitHub : une release de champ « hidden » = N manque aux N listes suivantes.
        rels = []
        for r in S["releases"]:
            if r.get("hidden", 0) > 0:
                r["hidden"] -= 1
            else:
                rels.append(public_release(r))
        save()
        # Une page par release, concaténées (format de « gh api --paginate » sans fusion).
        sys.stdout.write("".join(json.dumps([r]) for r in rels) if rels else "[]")
    elif method == "GET" and len(parts) == 3 and parts[0] == "releases" and parts[2] == "assets?per_page=100":
        print(json.dumps([public_asset(a) for a in by_id(int(parts[1]))["assets"]]))
    elif len(parts) == 3 and parts[:2] == ["releases", "assets"]:
        for r in S["releases"]:
            for a in r["assets"]:
                if a["id"] != int(parts[2]):
                    continue
                if method == "DELETE":
                    r["assets"].remove(a)
                    save()
                    return
                if method == "GET" and "Accept: application/octet-stream" in headers:
                    with open(os.path.join(D, "assets", str(a["id"])), "rb") as f:
                        sys.stdout.buffer.write(f.read())
                    return
        fail("HTTP 404")
    elif method == "GET" and len(parts) == 2 and parts[0] == "releases":
        print(json.dumps(public_release(by_id(int(parts[1])))))
    elif method == "GET" and p.startswith("git/ref/tags/"):
        obj = S["refs"].get(p[len("git/ref/tags/"):])
        if obj is None:
            fail("HTTP 404")
        print(json.dumps({"ref": "refs/tags/" + p[len("git/ref/tags/"):], "object": obj}))
    elif method == "GET" and p.startswith("git/tags/"):
        obj = S["tagobjs"].get(p[len("git/tags/"):])
        if obj is None:
            fail("HTTP 404")
        print(json.dumps({"object": obj}))
    elif method == "GET" and p == "git/ref/heads/main":
        print(json.dumps({"ref": "refs/heads/main", "object": {"type": "commit", "sha": S["main"]}}))
    elif method == "GET" and p.startswith("compare/"):
        base, _, head = p[len("compare/"):].partition("...")
        # Comparaison par empreintes seulement (un nom de branche peut désigner une étiquette).
        if base != S["main"] or len(head) != 40:
            fail(f"comparaison inattendue : {p}")
        print(json.dumps({"status": S["compare"], "commits": []}))
    else:
        fail(f"appel inattendu : {method} {p}")


def release(argv):
    sub, rest = argv[0], argv[1:]
    opts, positional, files, dd, i = {}, [], [], False, 0
    while i < len(rest):
        a = rest[i]
        if dd:
            files.append(a)
        elif a == "--":
            dd = True
        elif a in ("--repo", "--title", "--notes-file"):
            opts[a[2:]], i = rest[i + 1], i + 1
        elif a.startswith("--") and "=" in a:
            k, v = a[2:].split("=", 1)
            opts[k] = v
        elif a.startswith("--"):
            opts[a[2:]] = True
        else:
            positional.append(a)
        i += 1
    if opts.get("repo") != S["repo"] or not positional:
        fail("--repo ou étiquette attendus")
    tag = positional[0]
    if sub == "create":
        if opts.get("verify-tag") and tag not in S["refs"]:
            fail("étiquette absente")
        with open(opts["notes-file"], encoding="utf-8") as f:
            S["notes"] = f.read()
        S["releases"].append({"id": new_id(), "tag_name": tag, "draft": opts.get("draft") is True,
                              "prerelease": opts.get("prerelease") is True,
                              "name": opts.get("title", tag), "assets": [],
                              "hidden": S.get("hide_created", 0)})
    elif sub == "edit":
        r = by_tag(tag)
        if "draft" in opts:
            r["draft"] = opts["draft"] in (True, "true")
            if not r["draft"] and not r.get("published_at"):
                r["published_at"] = "2026-01-01T00:00:00Z"
        if "prerelease" in opts:
            r["prerelease"] = opts["prerelease"] in (True, "true")
        if "title" in opts:
            r["name"] = opts["title"]
        if "notes-file" in opts:
            with open(opts["notes-file"], encoding="utf-8") as f:
                S["notes"] = f.read()
    elif sub == "upload":
        r = by_tag(tag)
        if S.get("fail_uploads", 0) > 0:
            S["fail_uploads"] -= 1
            save()
            fail("HTTP 502 (simulé)")
        for path in positional[1:] + files:
            name = os.path.basename(path)
            old = [a for a in r["assets"] if a["name"] == name]
            if old and opts.get("clobber") is not True:
                fail(f"{name} existe déjà")
            for a in old:
                r["assets"].remove(a)
            with open(path, "rb") as f:
                data = f.read()
            aid = new_id()
            with open(os.path.join(D, "assets", str(aid)), "wb") as f:
                f.write(data)
            r["assets"].append({"id": aid, "name": name, "size": len(data),
                                "digest": "sha256:" + hashlib.sha256(data).hexdigest()})
        # Publication par un tiers (à la main) après N envois.
        if S.get("publish_after_uploads"):
            S["publish_after_uploads"] -= 1
            if S["publish_after_uploads"] == 0:
                r["draft"], r["published_at"] = False, "2026-01-01T00:00:00Z"
        # Brouillon supprimé puis recréé par un tiers (autre identifiant) après N envois.
        if S.get("replace_after_uploads"):
            S["replace_after_uploads"] -= 1
            if S["replace_after_uploads"] == 0:
                r["id"], r["assets"] = new_id(), []
        # Après N envois, brouillon absent des « hide_lists » listes suivantes (délai de GitHub ;
        # suppression si elles sont plus nombreuses que les lectures du script).
        if S.get("hide_after_uploads"):
            S["hide_after_uploads"] -= 1
            if S["hide_after_uploads"] == 0:
                r["hidden"] = S.get("hide_lists", 1)
    else:
        fail(f"sous-commande inattendue : {sub}")
    save()


if ARGS[:1] == ["api"]:
    api(ARGS[1:])
elif ARGS[:1] == ["release"] and len(ARGS) >= 2:
    release(ARGS[1:])
else:
    fail("appel inattendu")
EOF
printf '#!/usr/bin/env bash\nexec python3 -I "%s" "$@"\n' "$TMP/bin/gh.py" > "$TMP/bin/gh"
chmod +x "$TMP/bin/apt-get" "$TMP/bin/cargo" "$TMP/bin/gh"

# État du faux GitHub : étiquette annotée $TAG → $COMMIT, aucune release.
gh_reset() {
    python3 -I - "$FAKEGH_DIR/state.json" "$TAG" "$TAGOBJ" "$COMMIT" "${1:-identical}" <<'EOF'
import json, sys
path, tag, tagobj, commit, compare = sys.argv[1:]
state = {"repo": "example/osmose", "next_id": 100, "releases": [], "compare": compare, "main": commit,
         "refs": {tag: {"type": "tag", "sha": tagobj}},
         "tagobjs": {tagobj: {"type": "commit", "sha": commit}}}
json.dump(state, open(path, "w"))
EOF
    : > "$FAKEGH_DIR/log"
}
gh_state() {  # code Python appliqué à l'état (variable S)
    python3 -I - "$FAKEGH_DIR/state.json" "$1" <<'EOF'
import json, sys
path, code = sys.argv[1:]
S = json.load(open(path))
exec(code)
json.dump(S, open(path, "w"))
EOF
}
GH_WRITE_RE='^(release (create|upload|edit|delete|delete-asset)( |$)|api .*(-X|--method) (POST|PATCH|PUT|DELETE))'
gh_writes() { grep -E "$GH_WRITE_RE" "$FAKEGH_DIR/log"; }
# Écritures, chemin du fichier de notes (dossier temporaire du script) masqué.
gh_seq() { gh_writes | sed 's/ --notes-file [^ ]*\( \|$\)/ --notes-file -\1/'; }
# Nombre de lectures de la liste des releases après la dernière écriture.
gh_lists_after_writes() {
    local last
    last=$(grep -nE "$GH_WRITE_RE" "$FAKEGH_DIR/log" | tail -n 1 | cut -d: -f1)
    tail -n +"$((${last:-0} + 1))" "$FAKEGH_DIR/log" | grep -cxF 'api --paginate repos/example/osmose/releases?per_page=100'
}
gh_reset

# ------------------------------------------------------------------ données synthétiques

cat > "$TMP/gen.py" <<'EOF'
# Images, listes, manifestes, paquets sources et faux snapshot.debian.org.
import hashlib
import json
import lzma
import os
import sys

tmp, digest, snapshot = sys.argv[1], sys.argv[2], sys.argv[3] == "1"
TS, TS2, TS3 = "20240101T000000Z", "20240202T000000Z", "20240303T000000Z"


def blob(name, size):
    out, i = b"", 0
    while len(out) < size:
        out += hashlib.sha256(f"{name}:{i}".encode()).digest()
        i += 1
    return out[:size]


def write(path, data):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data if isinstance(data, bytes) else data.encode())


def source_files(src, ver):
    nv = ver.split(":", 1)[-1]
    files = {}
    if "-" in nv:
        up = nv.rsplit("-", 1)[0]
        files[f"{src}_{up}.orig.tar.gz"] = blob(f"{src}_{up}.orig", 30000 if src == "linux" else 2000)
        files[f"{src}_{nv}.debian.tar.xz"] = blob(f"{src}_{nv}.debian", 1500)
    else:
        files[f"{src}_{nv}.tar.xz"] = blob(f"{src}_{nv}.native", 2500)
    lines = [f"Format: 3.0 ({'quilt' if '-' in nv else 'native'})", f"Source: {src}", f"Binary: {src}-bin",
             "Architecture: any", f"Version: {ver}", "Maintainer: Test <test@example.com>", "Checksums-Sha256:"]
    lines += [f" {hashlib.sha256(d).hexdigest()} {len(d)} {n}" for n, d in sorted(files.items())]
    lines += ["Files:"] + [f" {hashlib.md5(d).hexdigest()} {len(d)} {n}" for n, d in sorted(files.items())]
    body = "\n".join(lines) + "\n"
    if src in ("foo", "linux"):
        body = ("-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA512\n\n" + body
                + "\n-----BEGIN PGP SIGNATURE-----\n\niQEzBAEBCgAd\n-----END PGP SIGNATURE-----\n")
    files[f"{src}_{nv}.dsc"] = body.encode()
    return files


def rows(arch, v):
    out = [("osmose", arch, v, "osmose", v, "", digest),
           ("osmose-base", "all", v, "osmose", v, "", ""),
           ("bar", "all", "1.0-1", "bar", "1.0-1", "", "")]
    if arch == "amd64":
        out += [("libfoo1", "amd64", "1:2.0-3", "foo", "1:2.0-3", "", ""),
                ("foo-tools", "amd64", "1:2.0-3+b1", "foo", "1:2.0-3", "", ""),
                ("linux-image-6.1.0-1-cloud-amd64", "amd64", "6.1.0-1+1", "linux-signed-amd64", "6.1.0+1",
                 "linux (= 6.1.0-1), lzo2 (= 2.10-3)", ""),
                ("oldpkg", "amd64", "0.9-1", "oldsrc", "0.9-1", "", "")]
    else:
        out += [("libfoo1", "arm64", "1:2.0-4", "foo", "1:2.0-4", "", ""),
                ("linux-image-6.1.0-1-cloud-arm64", "arm64", "6.1.0-1+1", "linux-signed-arm64", "6.1.0+1",
                 "linux (= 6.1.0-1)", ""),
                ("baz", "arm64", "2.0-1", "baz", "2.0-1", "foo (= 1:2.0-3)", "")]
    return out


def make_rel(path, v):
    for arch, march in (("amd64", "x86-64"), ("arm64", "arm64")):
        img = blob(f"qcow2-{arch}", 4096)
        write(f"{path}/osmose-vps-{arch}.qcow2", img)
        write(f"{path}/osmose-vps-{arch}.qcow2.sha256", f"{hashlib.sha256(img).hexdigest()}  osmose-vps-{arch}.qcow2\n")
        rs = rows(arch, v)
        write(f"{path}/osmose-vps-{arch}.sources.tsv", "".join("installed\t" + "\t".join(r) + "\n" for r in rs))
        manifest = {"manifest_version": 1,
                    "config": {"name": "osmose-vps", "distribution": "debian", "architecture": march, "release": "trixie"},
                    "packages": [{"type": "deb", "name": r[0], "version": r[2], "architecture": r[1]} for r in sorted(rs)]}
        write(f"{path}/osmose-vps-{arch}.manifest.json", json.dumps(manifest, indent=2))


make_rel(f"{tmp}/rel", "0.1.0~rc.1")
make_rel(f"{tmp}/rel-final", "0.1.0")
make_rel(f"{tmp}/rel-020", "0.2.0~rc.1")
make_rel(f"{tmp}/rel-rc2", "0.1.0~rc.2")
UNION = [("bar", "1.0-1"), ("baz", "2.0-1"), ("foo", "1:2.0-3"), ("foo", "1:2.0-4"), ("linux", "6.1.0-1"),
         ("linux-signed-amd64", "6.1.0+1"), ("linux-signed-arm64", "6.1.0+1"), ("lzo2", "2.10-3"), ("oldsrc", "0.9-1")]
write(f"{tmp}/expected-union.txt", "".join(f"{s}\t{v}\n" for s, v in UNION))
for src, ver in UNION:
    if snapshot and src == "oldsrc":
        continue
    for name, data in source_files(src, ver).items():
        write(f"{tmp}/apt-pool/{src}={ver}/{name}", data)

if snapshot:
    www = f"{tmp}/www"

    def stanza(src, ver, files, directory):
        lines = [f"Package: {src}", f"Binary: {src}", f"Version: {ver}", f"Directory: {directory}", "Checksums-Sha256:"]
        lines += [f" {hashlib.sha256(d).hexdigest()} {len(d)} {n}" for n, d in sorted(files.items())]
        return "\n".join(lines) + "\n"

    def srcfiles(src, ver, files, ts, path):
        info = {}
        for n, d in files.items():
            info[hashlib.sha1(d).hexdigest()] = [{"archive_name": "debian", "first_seen": ts, "name": n,
                                                  "path": path, "size": len(d)}]
        write(f"{www}/mr/package/{src}/{ver}/srcfiles",
              json.dumps({"package": src, "version": ver, "result": [{"hash": h} for h in info], "fileinfo": info}))

    def dist(ts, suite, text):
        xz = lzma.compress(text.encode(), format=lzma.FORMAT_XZ)
        base = f"{www}/archive/debian/{ts}/dists/{suite}"
        write(f"{base}/main/source/Sources.xz", xz)
        write(f"{base}/Release", f"Origin: Debian\nSuite: {suite}\nCodename: {suite}\nSHA256:\n"
                                 f" {hashlib.sha256(xz).hexdigest()} {len(xz)} main/source/Sources.xz\n")

    old = source_files("oldsrc", "0.9-1")
    for n, d in old.items():
        write(f"{www}/archive/debian/{TS}/pool/main/o/oldsrc/{n}", d)
    srcfiles("oldsrc", "0.9-1", old, TS, "/pool/main/o/oldsrc")
    evil = source_files("evil", "1.0-1")
    srcfiles("evil", "1.0-1", evil, TS, "/pool/main/e/evil")
    forged = source_files("forged", "1.0-1")
    for n, d in forged.items():
        write(f"{www}/archive/debian/{TS2}/pool/main/f/forged/{n}", d)
    srcfiles("forged", "1.0-1", forged, TS2, "/pool/main/f/forged")
    # late : vu d'abord dans une publication (TS2) dont l'InRelease n'est pas signé par le trousseau
    # (clé plus ancienne), puis dans la dernière publication (TS3), signée.
    late = source_files("late", "1.0-1")
    for n, d in late.items():
        write(f"{www}/archive/debian/{TS3}/pool/main/l/late/{n}", d)
    srcfiles("late", "1.0-1", late, TS2, "/pool/main/l/late")
    # trixie (TS) ne contient pas oldsrc, trixie-updates n'existe pas : repli sur sid.
    dist(TS, "trixie", stanza("unrelated", "1.0-1", {"unrelated_1.0-1.dsc": b"x"}, "pool/main/u/unrelated"))
    dist(TS, "sid", stanza("oldsrc", "0.9-1", old, "pool/main/o/oldsrc") + "\n"
         + stanza("evil", "1.0-1", dict(evil, **{"../x": b"x"}), "pool/main/e/evil"))
    dist(TS2, "trixie", stanza("forged", "1.0-1", forged, "pool/main/f/forged") + "\n"
         + stanza("late", "1.0-1", late, "pool/main/l/late"))
    dist(TS3, "trixie", stanza("late", "1.0-1", late, "pool/main/l/late"))
    write(f"{tmp}/to-sign.txt", f"archive {www}/archive/debian/{TS}/dists/trixie\n"
                                f"archive {www}/archive/debian/{TS}/dists/sid\n"
                                f"untrusted {www}/archive/debian/{TS2}/dists/trixie\n"
                                f"archive {www}/archive/debian/{TS3}/dists/trixie\n")
EOF

cat > "$TMP/mutate.py" <<'EOF'
# Variantes des listes et manifestes : set DIR ARCH PAQUET COLONNE VALEUR | drop-col DIR ARCH PAQUET |
# drop-manifest DIR ARCH PAQUET | add DIR ARCH PAQUET VERSION SOURCE VERSION_SOURCE
import json
import sys

op, d, arch = sys.argv[1:4]
tsv, man = f"{d}/osmose-vps-{arch}.sources.tsv", f"{d}/osmose-vps-{arch}.manifest.json"
rows = [line.split("\t") for line in open(tsv, encoding="utf-8").read().split("\n")[:-1]]
manifest = json.load(open(man, encoding="utf-8"))
if op == "set":
    pkg, col, value = sys.argv[4], int(sys.argv[5]), sys.argv[6]
    for r in rows:
        if r[1] == pkg:
            r[col] = value
elif op == "drop-col":
    for r in rows:
        if r[1] == sys.argv[4]:
            r.pop()
elif op == "drop-manifest":
    manifest["packages"] = [p for p in manifest["packages"] if p["name"] != sys.argv[4]]
elif op == "add":
    pkg, ver, src, srcver = sys.argv[4:8]
    rows.append(["installed", pkg, arch, ver, src, srcver, "", ""])
    manifest["packages"].append({"type": "deb", "name": pkg, "version": ver, "architecture": arch})
open(tsv, "w", encoding="utf-8").write("".join("\t".join(r) + "\n" for r in rows))
json.dump(manifest, open(man, "w", encoding="utf-8"))
EOF

cat > "$TMP/tarmut.py" <<'EOF'
# Archives altérées : tamper TAR SUFFIXE | drop TAR PRÉFIXE_DU_NOM | add TAR NOM |
# xz-drop TAR.XZ SOUS-CHAÎNE
import io
import os
import sys
import tarfile

op, path, arg = sys.argv[1:4]
mode = "xz" if op == "xz-drop" else ""
members = []
with tarfile.open(path, "r:" + mode) as tf:
    for m in tf.getmembers():
        data = tf.extractfile(m).read() if m.isreg() else None
        if op == "tamper" and m.isreg() and m.name.endswith("/" + arg):
            data = bytes([data[0] ^ 1]) + data[1:]
        if op == "drop" and os.path.basename(m.name).startswith(arg):
            continue
        if op == "xz-drop" and arg in m.name:
            continue
        members.append((m, data))
if op == "add":
    extra = tarfile.TarInfo(os.path.dirname(members[0][0].name) + "/" + arg)
    extra.size, extra.mode = 4, 0o644
    members.append((extra, b"test"))
with tarfile.open(path, "w:" + mode, format=tarfile.GNU_FORMAT) as tf:
    for m, data in members:
        tf.addfile(m, io.BytesIO(data) if data is not None else None)
EOF

# ------------------------------------------------------------------ gpg et faux snapshot.debian.org

SNAPSHOT=0
KEYRING="$TMP/keyring.gpg"
SNAP_URL="http://127.0.0.1:9"
if [ $(( ${#TMP} + 22 )) -gt 106 ]; then
    skip "chemin de TMPDIR trop long pour les sockets de gpg-agent : repli snapshot.debian.org non testé"
elif command -v gpg >/dev/null 2>&1 && command -v gpgv >/dev/null 2>&1 && command -v gpgconf >/dev/null 2>&1; then
    GPG_HOME="$TMP/g"
    mkdir -m 700 "$GPG_HOME"
    if gpg --homedir "$GPG_HOME" --batch --quiet --passphrase '' \
        --quick-gen-key 'Archive test <archive@example.com>' ed25519 sign never >/dev/null 2>&1 &&
        gpg --homedir "$GPG_HOME" --batch --quiet --passphrase '' \
            --quick-gen-key 'Untrusted test <untrusted@example.com>' ed25519 sign never >/dev/null 2>&1 &&
        gpg --homedir "$GPG_HOME" --batch --export archive@example.com > "$KEYRING" 2>/dev/null &&
        [ -s "$KEYRING" ]; then
        SNAPSHOT=1
    else
        skip "gpg inutilisable ici (agent, chemin trop long ?) : repli snapshot.debian.org non testé"
    fi
else
    skip "gpg/gpgv absents : repli snapshot.debian.org non testé"
fi
[ "$SNAPSHOT" = 1 ] || : > "$KEYRING"
export OSMOSE_DEBIAN_KEYRING="$KEYRING"

if ! python3 -I "$TMP/gen.py" "$TMP" "$DIGEST" "$SNAPSHOT"; then
    fail "génération des données synthétiques"
    exit 1
fi

if [ "$SNAPSHOT" = 1 ]; then
    while read -r who d; do
        gpg --homedir "$GPG_HOME" --batch --yes --quiet --local-user "$who@example.com" \
            --clearsign --output "$d/InRelease" "$d/Release" 2>/dev/null || SNAPSHOT=0
    done < "$TMP/to-sign.txt"
    cat > "$TMP/serve.py" <<'EOF'
import functools
import http.server
import os
import re
import sys

root, portfile = sys.argv[1:]
RUN = re.compile(r"/archive/([a-z-]+)/([0-9]{8}T[0-9]{6}Z)(/.*)")


class Handler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        # Comme snapshot.debian.org : un horodatage sans publication renvoie vers la précédente.
        m = RUN.fullmatch(self.path.split("?", 1)[0])
        runs = os.path.join(root, "archive", m[1]) if m else ""
        if m and os.path.isdir(runs) and not os.path.isdir(os.path.join(runs, m[2])):
            before = sorted(d for d in os.listdir(runs) if d <= m[2])
            if before:
                self.send_response(301)
                self.send_header("Location", f"/archive/{m[1]}/{before[-1]}{m[3]}")
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
        super().do_GET()


srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(Handler, directory=root))
with open(portfile + ".tmp", "w") as f:
    f.write(str(srv.server_address[1]))
os.rename(portfile + ".tmp", portfile)
srv.serve_forever()
EOF
    python3 -I "$TMP/serve.py" "$TMP/www" "$TMP/port" &
    SERVER_PID=$!
    for _ in $(seq 1 100); do
        [ -s "$TMP/port" ] && break
        sleep 0.1
    done
    if [ -s "$TMP/port" ] && [ "$SNAPSHOT" = 1 ]; then
        SNAP_URL="http://127.0.0.1:$(cat "$TMP/port")"
    else
        SNAPSHOT=0
        skip "faux snapshot.debian.org indisponible : repli non testé"
    fi
fi
if [ "$SNAPSHOT" = 0 ] && [ ! -d "$FAKE_APT_POOL/oldsrc=0.9-1" ]; then
    # Sans snapshot, oldsrc est pris par le faux APT.
    python3 -I "$TMP/gen.py" "$TMP" "$DIGEST" 0
fi
export OSMOSE_SNAPSHOT_URL="$SNAP_URL"

# ------------------------------------------------------------------ utilitaires

expect_ok() {
    local label=$1
    shift
    if "$@" > "$TMP/out" 2>&1; then
        pass "$label"
    else
        fail "$label : $(tail -n 3 "$TMP/out" | tr '\n' ' ')"
    fi
}
expect_fail() {
    local label=$1 pattern=$2
    shift 2
    if "$@" > "$TMP/out" 2>&1; then
        fail "$label : succès inattendu"
    elif ! grep -qE -- "$pattern" "$TMP/out"; then
        fail "$label : message inattendu : $(tail -n 3 "$TMP/out" | tr '\n' ' ')"
    else
        pass "$label"
    fi
}
copy() { rm -rf -- "$2" && cp -a -- "$1" "$2"; }
names() { find "$1" -mindepth 1 -maxdepth 1 -printf '%f ' | LC_ALL=C sort; }
resum() {
    (cd "$1" && sed 's/^[0-9a-f]\{64\}  //' SHA256SUMS | xargs -d '\n' sha256sum --) > "$TMP/sums" &&
        mv "$TMP/sums" "$1/SHA256SUMS"
}
mutate() { python3 -I "$TMP/mutate.py" "$@"; }
tarmut() { python3 -I "$TMP/tarmut.py" "$@"; }
fetch() {
    env OSMOSE_RELEASE_WORK="$TMP/work" OSMOSE_SOURCES_PART_MAX="${PART_MAX:-60000}" GITHUB_SHA="$COMMIT" \
        FAKE_CARGO_FAIL="${CARGO_FAIL:-}" "$RS" fetch "$@"
}

# ------------------------------------------------------------------ étiquettes

bad_tags=(v1.2 v01.2.3 v1.02.3 1.2.3 V1.2.3 v1.2.3-rc1 v1.2.3-rc.01 v1.2.3-rc. v1.2.3-beta.1
    v1.2.3-rc.1-rc.2 'v1.2.3 ' $'v1.2.3\n' 'v1.2.3;id' 'v1.2.3/../x' '' -v1.2.3)
tag_errs=()
for t in "${bad_tags[@]}"; do
    out=$("$RS" check "$TMP/rel" "$t" 2>&1) && tag_errs+=("check:${t@Q}")
    grep -q 'étiquette invalide' <<< "$out" || tag_errs+=("check-msg:${t@Q}")
    out=$("$RP" state "$TMP/rel" "$t" 2>&1) && tag_errs+=("state:${t@Q}")
    grep -q 'étiquette invalide' <<< "$out" || tag_errs+=("state-msg:${t@Q}")
    python3 -I "$RSPY" layout "$TMP/rel" "$t" >/dev/null 2>&1 && tag_errs+=("py:${t@Q}")
done
if [ ${#tag_errs[@]} -eq 0 ]; then
    pass "étiquettes invalides refusées (${#bad_tags[@]} cas, check, state, release_sources.py)"
else
    fail "étiquettes invalides acceptées : ${tag_errs[*]}"
fi

# ------------------------------------------------------------------ check et union

expect_ok "check : $TAG, images et listes cohérentes" "$RS" check "$TMP/rel" "$TAG"
if grep -q '9 paquets sources' "$TMP/out"; then
    pass "check : 9 paquets sources annoncés"
else
    fail "check : nombre de paquets sources : $(grep 'paquets sources' "$TMP/out")"
fi
if python3 -I "$RSPY" union "$TMP/rel" > "$TMP/union.txt" 2>"$TMP/out" && cmp -s "$TMP/union.txt" "$TMP/expected-union.txt"; then
    pass "union : époque, Built-Using (deux éléments, époque), binNMU, osmose exclu"
else
    fail "union : $(diff "$TMP/expected-union.txt" "$TMP/union.txt" | tr '\n' ' ')"
fi
if python3 -I -B - "$R/scripts" <<'EOF' > "$TMP/out" 2>&1
import sys
sys.path.insert(0, sys.argv[1])
import release_sources as r
for bad in ("../x", "a/b", ".hidden", "", "x" * 256, "a b", "a\nb", "-x", "a:b"):
    assert not r.safe_file_name(bad), bad
for good in ("linux_6.12.118.orig.tar.xz", "foo_1.0-1.dsc", "a+b~c_1", "x" * 255):
    assert r.safe_file_name(good), good
EOF
then
    pass "noms de fichiers des paquets sources : '../x', 'a/b' et autres refusés"
else
    fail "noms de fichiers : $(tail -n 2 "$TMP/out" | tr '\n' ' ')"
fi

copy "$TMP/rel" "$TMP/v"
mutate set "$TMP/v" amd64 bar 0 config-files
expect_fail "check : paquet config-files refusé" 'config-files' "$RS" check "$TMP/v" "$TAG"
copy "$TMP/rel" "$TMP/v"
mutate drop-manifest "$TMP/v" arm64 bar
expect_fail "check : liste ≠ manifeste refusé" 'diffèrent' "$RS" check "$TMP/v" "$TAG"
copy "$TMP/rel" "$TMP/v"
mutate set "$TMP/v" amd64 linux-image-6.1.0-1-cloud-amd64 6 'linux (>= 6.1.0-1)'
expect_fail "check : Built-Using illisible refusé" 'Built-Using illisible' "$RS" check "$TMP/v" "$TAG"
copy "$TMP/rel" "$TMP/v"
mutate drop-col "$TMP/v" arm64 baz
expect_fail "check : ligne à 7 colonnes refusée" '7 colonne' "$RS" check "$TMP/v" "$TAG"
copy "$TMP/rel" "$TMP/v"
mutate set "$TMP/v" arm64 osmose 7 inconnue
expect_fail "check : Osmose-Sources inconnu refusé" 'Osmose-Sources' "$RS" check "$TMP/v" "$TAG"
copy "$TMP/rel" "$TMP/v"
printf 'x' > "$TMP/v/osmose-vps-amd64.qcow2"
expect_fail "check : image altérée refusée" 'empreinte SHA-256' "$RS" check "$TMP/v" "$TAG"
copy "$TMP/rel" "$TMP/v"
: > "$TMP/v/osmose-vps-amd64.raw"
expect_fail "check : autre fichier osmose-vps-* refusé" 'fichier inattendu' "$RS" check "$TMP/v" "$TAG"
copy "$TMP/rel" "$TMP/v"
python3 -I -c 'import json,sys; p=sys.argv[1]; d=json.load(open(p)); d["config"]["architecture"]="arm64"; json.dump(d,open(p,"w"))' \
    "$TMP/v/osmose-vps-amd64.manifest.json"
expect_fail "check : architecture du manifeste vérifiée" 'architecture' "$RS" check "$TMP/v" "$TAG"
expect_fail "check : version d'osmose ≠ étiquette refusée" '0.1.0~rc.2' "$RS" check "$TMP/rel" v0.1.0-rc.2
expect_fail "check : version de Cargo.toml ≠ étiquette refusée" 'Cargo.toml' "$RS" check "$TMP/rel-020" v0.2.0-rc.1
expect_fail "check : étiquette finale refusée avec un Maintainer @example.com" 'conformite-ia' \
    "$RS" check "$TMP/rel-final" v0.1.0
copy "$R" "$TMP/repo-final"
sed -i 's/@example\.com/@osmose.invalid/' "$TMP/repo-final/packaging/debian/"*.control.in
expect_ok "check : étiquette finale acceptée avec un vrai Maintainer" \
    "$TMP/repo-final/scripts/release-sources.sh" check "$TMP/rel-final" v0.1.0

# ------------------------------------------------------------------ fetch

copy "$TMP/rel" "$TMP/a"
how="faux APT, faux cargo"
if [ "$SNAPSHOT" = 1 ]; then how="$how, faux snapshot.debian.org"; fi
expect_ok "fetch --git : sources réunies ($how)" fetch --git "$TMP/a" "$TAG"
if grep -qxF "api repos/example/osmose/git/ref/heads/main" "$FAKEGH_DIR/log" &&
    grep -qxF "api repos/example/osmose/compare/$COMMIT...$COMMIT" "$FAKEGH_DIR/log"; then
    pass "fetch --git : commit de main lu, puis comparé par empreinte (jamais par le nom « main »)"
else
    fail "fetch --git : comparaison avec main : $(tr '\n' ';' < "$FAKEGH_DIR/log")"
fi
IDX="$TMP/a/osmose-$TAG-debian-sources.tsv"
nparts=$(find "$TMP/a" -maxdepth 1 -name "osmose-$TAG-debian-sources-*.tar" | wc -l)
if [ "$nparts" -ge 2 ] && [ -f "$TMP/a/osmose-$TAG-sources.tar.xz" ] && [ -f "$TMP/a/SOURCES.md" ] &&
    [ "$(wc -l < "$TMP/a/SHA256SUMS")" -eq $((11 + nparts)) ] && [ -f "$IDX" ]; then
    pass "fetch : $((12 + nparts)) fichiers dont $nparts archives de sources Debian (OSMOSE_SOURCES_PART_MAX)"
else
    fail "fetch : fichiers produits : $(names "$TMP/a")"
fi
if [ -z "$(names "$TMP/work")" ]; then
    pass "fetch : dossier de travail nettoyé"
else
    fail "fetch : dossier de travail non nettoyé : $(names "$TMP/work")"
fi
if [ "$(grep -c $'^foo\t' "$IDX")" -eq 6 ] && grep -q $'^foo\t1:2.0-4\tfoo_2.0.orig.tar.gz\t' "$IDX" &&
    [ "$(cut -f3,6 "$IDX" | grep -c $'^foo_2.0.orig.tar.gz\t1$')" -eq 2 ] &&
    [ "$(tar -tf "$TMP/a/osmose-$TAG-debian-sources-1.tar" | grep -c '/foo_2.0.orig.tar.gz$')" -eq 1 ] &&
    grep -q $'^lzo2\t2.10-3\tlzo2_2.10-3.dsc\t' "$IDX"; then
    pass "index : époque, .orig partagé par deux versions (archivé une fois), source de Built-Using"
else
    fail "index : $(head -n 5 "$IDX" | tr '\n' ' ')"
fi
if grep -q 'cargo --config cargo-vendor.toml build --offline --locked' "$TMP/a/SOURCES.md" &&
    grep -q "dpkg-source -x linux_6.1.0-1.dsc" "$TMP/a/SOURCES.md" &&
    grep -q "SOURCE_DATE_EPOCH=$(git -C "$R" log -1 --format=%ct)" "$TMP/a/SOURCES.md" &&
    grep -q 'actions/runs/4242' "$TMP/a/SOURCES.md" && grep -q "$DIGEST" "$TMP/a/SOURCES.md"; then
    pass "SOURCES.md : décompression, dpkg-source, construction hors ligne, SOURCE_DATE_EPOCH, run"
else
    fail "SOURCES.md incomplet"
fi
if tar -xJf "$TMP/a/osmose-$TAG-sources.tar.xz" -C "$TMP" "osmose-0.1.0-rc.1/cargo-vendor.toml" 2>/dev/null &&
    grep -qx 'directory = "osmose-0.1.0-rc.1/vendor"' "$TMP/osmose-0.1.0-rc.1/cargo-vendor.toml" &&
    [ ! -e "$TMP/osmose-0.1.0-rc.1/.cargo" ]; then
    pass "sources d'Osmose : cargo-vendor.toml à la racine (pas de .cargo/), vendor désigné depuis le parent"
else
    fail "sources d'Osmose : cargo-vendor.toml"
fi
if [ "$SNAPSHOT" = 1 ]; then
    if grep -q $'^oldsrc\t0.9-1\toldsrc_0.9-1.dsc\t.*\tsnapshot.debian.org$' "$IDX" &&
        [ "$(grep -c 'snapshot.debian.org$' "$IDX")" -eq 3 ]; then
        pass "snapshot : InRelease archivé (gpgv) → Sources.xz → fichiers, repli de suite (trixie → sid)"
    else
        fail "snapshot : origine des fichiers d'oldsrc"
    fi
    copy "$TMP/rel" "$TMP/v"
    mutate add "$TMP/v" amd64 evilbin 1.0-1 evil 1.0-1
    expect_fail "snapshot : nom de fichier « ../x » refusé" 'nom de fichier refusé' fetch "$TMP/v" "$TAG"
    copy "$TMP/rel" "$TMP/v"
    mutate add "$TMP/v" amd64 forgedbin 1.0-1 forged 1.0-1
    expect_fail "snapshot : InRelease signé par une clé inconnue refusé" 'signature non reconnue' fetch "$TMP/v" "$TAG"
    copy "$TMP/rel" "$TMP/v"
    mutate add "$TMP/v" amd64 latebin 1.0-1 late 1.0-1
    if fetch "$TMP/v" "$TAG" > "$TMP/out" 2>&1 && grep -q 'signature non reconnue' "$TMP/out" &&
        grep -q $'^late\t1.0-1\tlate_1.0-1.dsc\t.*\tsnapshot.debian.org$' "$TMP/v/osmose-$TAG-debian-sources.tsv"; then
        pass "snapshot : InRelease de première apparition non reconnu, publication récente signée retenue"
    else
        fail "snapshot : publication récente après un InRelease non reconnu : $(tail -n 3 "$TMP/out" | tr '\n' ' ')"
    fi
else
    skip "snapshot : repli, noms hostiles, signature inconnue (gpg)"
fi

copy "$TMP/rel" "$TMP/b"
fetch --git "$TMP/b" "$TAG" > "$TMP/out" 2>&1
if cmp -s "$TMP/a/SHA256SUMS" "$TMP/b/SHA256SUMS"; then
    pass "fetch : archives reproductibles (deux exécutions, SHA256SUMS identiques)"
else
    fail "fetch : archives non reproductibles : $(diff "$TMP/a/SHA256SUMS" "$TMP/b/SHA256SUMS" | tr '\n' ' ')"
fi
copy "$TMP/rel" "$TMP/c"
if PART_MAX=1887436800 fetch "$TMP/c" "$TAG" > "$TMP/out" 2>&1 && [ -f "$TMP/c/osmose-$TAG-debian-sources-1.tar" ] &&
    [ ! -e "$TMP/c/osmose-$TAG-debian-sources-2.tar" ] && "$RS" verify "$TMP/c" "$TAG" > "$TMP/out" 2>&1; then
    pass "fetch sans --git, taille par défaut : une archive, verify OK"
else
    fail "fetch sans --git : $(tail -n 3 "$TMP/out" | tr '\n' ' ')"
fi
expect_fail "fetch : dossier déjà rempli refusé" 'dossier neuf' fetch "$TMP/a" "$TAG"
copy "$TMP/rel" "$TMP/v"
CARGO_FAIL=1 expect_fail "fetch : échec de cargo vendor" 'cargo vendor a échoué' fetch "$TMP/v" "$TAG"
if [ "$(find "$TMP/v" -mindepth 1 -maxdepth 1 | wc -l)" -eq 8 ] && [ -z "$(names "$TMP/work")" ]; then
    pass "fetch en échec : archives déjà écrites supprimées, dossier de travail nettoyé"
else
    fail "fetch en échec : fichiers laissés : $(names "$TMP/v") / $(names "$TMP/work")"
fi

gh_reset diverged
copy "$TMP/rel" "$TMP/v"
expect_fail "fetch --git : commit hors de main refusé" "n'est pas sur main" fetch --git "$TMP/v" "$TAG"
gh_reset
expect_fail "fetch --git : HEAD ≠ GITHUB_SHA refusé" 'GITHUB_SHA' \
    env GITHUB_SHA=0123456789abcdef0123456789abcdef01234567 OSMOSE_RELEASE_WORK="$TMP/work" "$RS" fetch --git "$TMP/v" "$TAG"
echo "// modifié" >> "$R/crates/demo/src/main.rs"
expect_fail "fetch --git : arbre de travail modifié refusé" 'arbre de travail modifié' fetch --git "$TMP/v" "$TAG"
git -C "$R" checkout -q -- crates/demo/src/main.rs
copy "$TMP/rel-rc2" "$TMP/v"
expect_fail "fetch --git : étiquette absente refusée" 'ne pointe pas sur HEAD' fetch --git "$TMP/v" v0.1.0-rc.2

# ------------------------------------------------------------------ verify

expect_ok "verify : release complète" "$RS" verify "$TMP/a" "$TAG"
copy "$TMP/a" "$TMP/v"
rm "$TMP/v/osmose-$TAG-debian-sources-2.tar"
expect_fail "verify : archive de sources absente" 'manquants' "$RS" verify "$TMP/v" "$TAG"
copy "$TMP/a" "$TMP/v"
: > "$TMP/v/notes.txt"
expect_fail "verify : fichier en trop" 'en trop' "$RS" verify "$TMP/v" "$TAG"
copy "$TMP/a" "$TMP/v"
tarmut tamper "$TMP/v/osmose-$TAG-debian-sources-1.tar" bar_1.0-1.debian.tar.xz
expect_fail "verify : membre altéré (SHA256SUMS d'origine)" 'SHA256SUMS' "$RS" verify "$TMP/v" "$TAG"
resum "$TMP/v"
expect_fail "verify : membre altéré (SHA256SUMS recalculé)" "différent de l'index" "$RS" verify "$TMP/v" "$TAG"
copy "$TMP/a" "$TMP/v"
grep -v $'^lzo2\t' "$TMP/v/osmose-$TAG-debian-sources.tsv" > "$TMP/idx" && mv "$TMP/idx" "$TMP/v/osmose-$TAG-debian-sources.tsv"
for f in "$TMP/v/osmose-$TAG-debian-sources-"*.tar; do tarmut drop "$f" lzo2_; done
resum "$TMP/v"
expect_fail "verify : paquet de l'union absent de l'index et des archives" 'absents de l.index.*lzo2' "$RS" verify "$TMP/v" "$TAG"
copy "$TMP/a" "$TMP/v"
tarmut add "$TMP/v/osmose-$TAG-debian-sources-1.tar" extra_1.0.tar.gz
resum "$TMP/v"
expect_fail "verify : membre hors de l'index refusé" "hors de l'index" "$RS" verify "$TMP/v" "$TAG"
copy "$TMP/a" "$TMP/v"
for arch in amd64 arm64; do mutate set "$TMP/v" "$arch" osmose 7 "sha256:$(printf '0%.0s' $(seq 64))"; done
resum "$TMP/v"
expect_fail "verify : empreinte Osmose-Sources différente" 'empreinte' "$RS" verify "$TMP/v" "$TAG"
copy "$TMP/a" "$TMP/v"
tarmut xz-drop "$TMP/v/osmose-$TAG-sources.tar.xz" vendor/ryu-1.0.18
resum "$TMP/v"
expect_fail "verify : crates vendues ≠ Cargo.lock" 'crates' "$RS" verify "$TMP/v" "$TAG"

# ------------------------------------------------------------------ publish (faux gh)

export GITHUB_SHA="$COMMIT"
copy "$TMP/a" "$TMP/v"
tarmut tamper "$TMP/v/osmose-$TAG-debian-sources-1.tar" bar_1.0-1.debian.tar.xz
resum "$TMP/v"
gh_reset
expect_fail "publish : verify en échec → échec" 'rien n.est publié' "$RP" publish "$TMP/v" "$TAG"
if [ ! -s "$FAKEGH_DIR/log" ]; then
    pass "publish : verify en échec → aucun appel à gh (aucune écriture)"
else
    fail "publish : appels à gh malgré verify en échec : $(tr '\n' ';' < "$FAKEGH_DIR/log")"
fi

gh_reset
export GITHUB_OUTPUT="$TMP/github-output" GITHUB_STEP_SUMMARY="$TMP/step-summary"
: > "$GITHUB_OUTPUT"
: > "$GITHUB_STEP_SUMMARY"
if [ "$("$RP" state "$TMP/a" "$TAG" 2>"$TMP/out")" = none ] && grep -qx 'state=none' "$GITHUB_OUTPUT" && [ -z "$(gh_writes)" ]; then
    pass "state : none (sortie et GITHUB_OUTPUT), aucune écriture"
else
    fail "state none : $(tail -n 2 "$TMP/out" | tr '\n' ' ')"
fi
gh_reset
gh_state 'S["fail_uploads"] = 1'
expect_ok "publish : état none → publiée (un envoi échoué puis repris)" "$RP" publish "$TMP/a" "$TAG"
gh_writes > "$TMP/writes"
nfiles=$(( $(wc -l < "$TMP/a/SHA256SUMS") + 1 ))
if head -n 1 "$TMP/writes" | grep -qE "^release create $TAG --repo example/osmose --verify-tag --draft --title Osmose $TAG --notes-file .* --prerelease$" &&
    tail -n 1 "$TMP/writes" | grep -qx "release edit $TAG --repo example/osmose --draft=false" &&
    [ "$(grep -c '^release upload ' "$TMP/writes")" -eq $((nfiles + 1)) ] &&
    [ "$(wc -l < "$TMP/writes")" -eq $((nfiles + 3)) ] &&
    [ "$(sed -n '2,$p' "$TMP/writes" | sed '$d' | grep -vc '^release upload ')" -eq 0 ]; then
    pass "publish : create --draft --prerelease, puis $nfiles envois (--clobber), edit --draft=false en dernier"
else
    fail "publish : séquence d'écritures : $(tr '\n' ';' < "$TMP/writes")"
fi
if python3 -I - "$FAKEGH_DIR/state.json" "$TMP/a" "$TAG" "$COMMIT" <<'EOF'
import hashlib, json, os, sys
state, d, tag, commit = sys.argv[1:]
S = json.load(open(state))
(r,) = S["releases"]
assert r["draft"] is False and r["prerelease"] is True and r["name"] == f"Osmose {tag}", r
files = sorted(os.listdir(d))
assert sorted(a["name"] for a in r["assets"]) == files, [a["name"] for a in r["assets"]]
for a in r["assets"]:
    assert a["digest"] == "sha256:" + hashlib.sha256(open(os.path.join(d, a["name"]), "rb").read()).hexdigest()
n = S["notes"]
for s in ("--cert-identity https://github.com/example/osmose/.github/workflows/build.yml@refs/tags/" + tag,
          "--source-digest " + commit, "--deny-self-hosted-runners", "sha256sum -c --ignore-missing SHA256SUMS", "SOURCES.md", "actions/runs/4242", "Pre-release",
          "If you redistribute an image"):
    assert s in n, s
EOF
then
    pass "publish : release publiée (pre-release), fichiers et empreintes exacts, notes de version (attestation : étiquette et commit)"
else
    fail "publish : état de la release publiée"
fi
if grep -q 'Release publiée : https://github.com/example/osmose/releases/tag/' "$GITHUB_STEP_SUMMARY"; then
    pass "publish : adresse de la release dans GITHUB_STEP_SUMMARY"
else
    fail "publish : GITHUB_STEP_SUMMARY"
fi
: > "$FAKEGH_DIR/log"
: > "$GITHUB_OUTPUT"
if [ "$("$RP" state "$TMP/a" "$TAG" 2>"$TMP/out")" = published ] && grep -qx 'state=published' "$GITHUB_OUTPUT" &&
    "$RP" publish "$TMP/a" "$TAG" > "$TMP/out" 2>&1 && grep -q 'rien à faire' "$TMP/out" && [ -z "$(gh_writes)" ]; then
    pass "state : published (même contenu) ; publish relancé : aucune écriture"
else
    fail "state published : $(tail -n 2 "$TMP/out" | tr '\n' ' ') $(gh_writes | tr '\n' ';')"
fi
copy "$TMP/a" "$TMP/v"
printf 'autre image' > "$TMP/v/osmose-vps-arm64.qcow2"
expect_fail "state : release publiée avec une autre image → échec" 'nouvelle étiquette' "$RP" state "$TMP/v" "$TAG"
cp "$FAKEGH_DIR/state.json" "$TMP/state-published.json"
gh_state 'S["releases"][0]["assets"][0]["digest"] = "sha256:" + "0" * 64'
expect_fail "state : empreinte publiée différente de SHA256SUMS → échec" 'nouvelle étiquette' "$RP" state "$TMP/a" "$TAG"
cp "$TMP/state-published.json" "$FAKEGH_DIR/state.json"
gh_state 'S["releases"].append(dict(S["releases"][0], id=999, draft=True, assets=[]))'
expect_fail "state : deux releases pour l'étiquette → échec" 'plusieurs releases' "$RP" state "$TMP/a" "$TAG"
if [ -z "$(gh_writes)" ]; then
    pass "state : aucune écriture dans les cas d'échec"
else
    fail "state : écritures : $(gh_writes | tr '\n' ';')"
fi

# Brouillon existant (relance du même run) : fichier en trop supprimé, fichiers déjà envoyés
# (dont une image identique) remplacés.
AMD64_SHA=$(sha256sum < "$TMP/a/osmose-vps-amd64.qcow2" | cut -d' ' -f1)
gh_reset
gh_state 'S["releases"].append({"id": 7, "tag_name": "'"$TAG"'", "draft": True, "prerelease": False, "name": "x", "assets": [
    {"id": 8, "name": "junk.bin", "size": 1, "digest": "sha256:" + "1" * 64},
    {"id": 9, "name": "SOURCES.md", "size": 1, "digest": "sha256:" + "2" * 64},
    {"id": 10, "name": "osmose-vps-amd64.qcow2", "size": 4096, "digest": "sha256:'"$AMD64_SHA"'"}]})'
printf 'x' > "$FAKEGH_DIR/assets/8"
printf 'y' > "$FAKEGH_DIR/assets/9"
cp "$TMP/a/osmose-vps-amd64.qcow2" "$FAKEGH_DIR/assets/10"
expect_ok "publish : brouillon existant du même run repris" "$RP" publish "$TMP/a" "$TAG"
if ! grep -q '^release create' "$FAKEGH_DIR/log" && grep -q "^release edit $TAG --repo example/osmose --title" "$FAKEGH_DIR/log" &&
    grep -qx "api -X DELETE repos/example/osmose/releases/assets/8" "$FAKEGH_DIR/log" &&
    ! grep -q 'assets/9$' "$FAKEGH_DIR/log" &&
    [ "$(gh_writes | tail -n 1)" = "release edit $TAG --repo example/osmose --draft=false" ] &&
    [ "$("$RP" state "$TMP/a" "$TAG" 2>/dev/null)" = published ]; then
    pass "publish : brouillon : notes mises à jour, fichier en trop supprimé, publié en dernier"
else
    fail "publish : brouillon existant : $(gh_writes | tr '\n' ';')"
fi

# Brouillon qui ne peut pas être repris : images d'un autre run (release publiée puis remise en
# brouillon, brouillon d'un run précédent), ou release déjà publiée (published_at).
gh_reset
gh_state 'S["releases"].append({"id": 7, "tag_name": "'"$TAG"'", "draft": True, "prerelease": True, "name": "Osmose '"$TAG"'", "assets": [
    {"id": 8, "name": "osmose-vps-arm64.qcow2", "size": 4096, "digest": "sha256:" + "3" * 64}]})'
expect_fail "state : brouillon aux images d'un autre run → échec" 'non repris' "$RP" state "$TMP/a" "$TAG"
expect_fail "publish : brouillon aux images d'un autre run → échec" 'non repris' "$RP" publish "$TMP/a" "$TAG"
writes=$(gh_writes)
gh_reset
gh_state 'S["releases"].append({"id": 7, "tag_name": "'"$TAG"'", "draft": True, "prerelease": True, "name": "Osmose '"$TAG"'",
    "published_at": "2026-01-01T00:00:00Z", "assets": []})'
expect_fail "publish : release publiée puis remise en brouillon → échec" 'remise en brouillon' "$RP" publish "$TMP/a" "$TAG"
if [ -z "$writes$(gh_writes)" ]; then
    pass "publish : brouillon non repris : aucune écriture"
else
    fail "publish : brouillon non repris : écritures : $writes $(gh_writes | tr '\n' ';')"
fi

# Brouillon publié à la main, ou remplacé par un autre brouillon (autre identifiant), pendant les
# envois : arrêt dès la première lecture qui le voit (pas de relecture), plus aucune écriture.
gh_reset
gh_state 'S["publish_after_uploads"] = 3'
expect_fail "publish : brouillon publié par un tiers pendant les envois → arrêt" 'a changé' "$RP" publish "$TMP/a" "$TAG"
if [ "$(grep -c '^release upload ' "$FAKEGH_DIR/log")" -eq 3 ] && [ "$(gh_writes | grep -vc '^release upload ')" -eq 1 ] &&
    [ "$(gh_lists_after_writes)" -eq 1 ]; then
    pass "publish : publié par un tiers : arrêt dès la première lecture, aucune écriture après la publication"
else
    fail "publish : publié par un tiers : $(gh_lists_after_writes) lectures après $(gh_writes | tr '\n' ';')"
fi
gh_reset
gh_state 'S["replace_after_uploads"] = 3'
expect_fail "publish : brouillon remplacé (autre identifiant) pendant les envois → arrêt" 'a changé' "$RP" publish "$TMP/a" "$TAG"
if [ "$(grep -c '^release upload ' "$FAKEGH_DIR/log")" -eq 3 ] && [ "$(gh_writes | grep -vc '^release upload ')" -eq 1 ] &&
    [ "$(gh_lists_after_writes)" -eq 1 ]; then
    pass "publish : brouillon remplacé : arrêt dès la première lecture, aucune écriture après"
else
    fail "publish : brouillon remplacé : $(gh_lists_after_writes) lectures après $(gh_writes | tr '\n' ';')"
fi

# Délai de GitHub entre une écriture et la liste des releases : séquence de référence (sans
# délai ni échec), puis brouillon créé absent des 2 premières listes, puis absent d'une liste
# pendant les envois : publié avec les mêmes écritures (un seul create).
gh_reset
expect_ok "publish : état none → publiée (référence, sans délai)" "$RP" publish "$TMP/a" "$TAG"
gh_seq > "$TMP/writes-ref"
gh_reset
gh_state 'S["hide_created"] = 2'
expect_ok "publish : brouillon créé absent des 2 premières listes (délai de GitHub) → publiée" "$RP" publish "$TMP/a" "$TAG"
if [ "$(grep -c '^release create ' "$FAKEGH_DIR/log")" -eq 1 ] && gh_seq | cmp -s - "$TMP/writes-ref" &&
    [ "$(grep -c 'absente de la liste' "$TMP/out")" -eq 2 ] && [ "$("$RP" state "$TMP/a" "$TAG" 2>/dev/null)" = published ]; then
    pass "publish : délai après la création : un seul create, mêmes écritures que sans délai, 2 attentes journalisées"
else
    fail "publish : délai après la création : $(gh_seq | tr '\n' ';')"
fi
gh_reset
gh_state 'S["hide_after_uploads"], S["hide_lists"] = 3, 1'
expect_ok "publish : brouillon absent d'une liste pendant les envois (délai de GitHub) → publiée" "$RP" publish "$TMP/a" "$TAG"
if gh_seq | cmp -s - "$TMP/writes-ref" && [ "$(grep -c 'absente de la liste' "$TMP/out")" -eq 1 ] &&
    [ "$("$RP" state "$TMP/a" "$TAG" 2>/dev/null)" = published ]; then
    pass "publish : délai pendant les envois : mêmes écritures que sans délai"
else
    fail "publish : délai pendant les envois : $(gh_seq | tr '\n' ';')"
fi

# Brouillon jamais listé après sa création, ou supprimé pendant les envois : 10 lectures, puis
# arrêt sans autre écriture.
gh_reset
gh_state 'S["hide_created"] = 1000'
expect_fail "publish : brouillon créé jamais listé → échec" 'brouillon introuvable après sa création' "$RP" publish "$TMP/a" "$TAG"
if [ "$(gh_writes | wc -l)" -eq 1 ] && gh_writes | grep -q '^release create ' && [ "$(gh_lists_after_writes)" -eq 10 ]; then
    pass "publish : brouillon jamais listé : 10 lectures, aucune écriture après le create"
else
    fail "publish : brouillon jamais listé : $(gh_lists_after_writes) lectures après $(gh_writes | tr '\n' ';')"
fi
gh_reset
gh_state 'S["hide_after_uploads"], S["hide_lists"] = 3, 1000'
expect_fail "publish : brouillon supprimé pendant les envois → arrêt" 'a changé' "$RP" publish "$TMP/a" "$TAG"
if [ "$(grep -c '^release upload ' "$FAKEGH_DIR/log")" -eq 3 ] && [ "$(gh_writes | grep -vc '^release upload ')" -eq 1 ] &&
    [ "$(gh_lists_after_writes)" -eq 10 ]; then
    pass "publish : brouillon supprimé : 10 lectures, aucune écriture après"
else
    fail "publish : brouillon supprimé : $(gh_lists_after_writes) lectures après $(gh_writes | tr '\n' ';')"
fi

gh_reset
gh_state 'S["tagobjs"]["'"$TAGOBJ"'"]["sha"] = "f" * 40'
expect_fail "publish : étiquette distante déplacée → pas de publication" 'pointe sur f{40}' "$RP" publish "$TMP/a" "$TAG"
if ! grep -q -- '--draft=false' "$FAKEGH_DIR/log" && grep -q '^release create' "$FAKEGH_DIR/log"; then
    pass "publish : étiquette déplacée : brouillon laissé, jamais publié"
else
    fail "publish : étiquette déplacée : $(gh_writes | tr '\n' ';')"
fi
unset GITHUB_OUTPUT GITHUB_STEP_SUMMARY

if [ "$N_FAIL" -gt 0 ]; then
    exit 1
fi
exit 0
