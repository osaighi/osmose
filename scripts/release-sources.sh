#!/usr/bin/env bash
# Sources correspondantes des images publiées dans la release d'une étiquette v*.
#
# Usage :
#   scripts/release-sources.sh check <dossier> <étiquette>
#   scripts/release-sources.sh fetch [--git] <dossier> <étiquette>
#   scripts/release-sources.sh verify <dossier> <étiquette>
#
# <dossier> contient au départ les 8 fichiers des images, pour amd64 et arm64 :
# osmose-vps-<arch>.{qcow2,qcow2.sha256,manifest.json,sources.tsv}. <étiquette> : vX.Y.Z ou
# vX.Y.Z-rc.N ; les paquets osmose et osmose-base ont alors la version X.Y.Z ou X.Y.Z~rc.N, et
# X.Y.Z est la version de [workspace.package] dans Cargo.toml.
#
#   check   fichiers seulement (ni git ni réseau) : les 8 fichiers des images et aucun autre
#           osmose-vps-*, empreintes des .qcow2, architecture des manifestes, chaque paquet de
#           la liste .sources.tsv « installed » et liste = manifeste, versions d'osmose et
#           d'osmose-base, version de Cargo.toml. Étiquette finale (sans -rc) refusée tant que
#           packaging/debian/*.control.in contient une adresse @example.com.
#   fetch   check, puis ajoute à <dossier> les sources correspondantes :
#             osmose-<étiquette>-debian-sources-<N>.tar  paquets sources Debian (Source +
#                                                        Built-Using), archives tar reproductibles
#             osmose-<étiquette>-debian-sources.tsv      index (source, version, fichier, taille,
#                                                        sha256, archive, origine)
#             osmose-<étiquette>-sources.tar.xz          sources d'Osmose (git archive HEAD) et
#                                                        crates vendues (cargo vendor)
#             SOURCES.md, SHA256SUMS
#           Paquets Debian : APT isolé (sources de image/mkosi.sandbox/…/mkosi.sources en deb-src,
#           trousseau épinglé), qui vérifie InRelease → Sources → fichiers ; à défaut,
#           snapshot.debian.org (InRelease archivé vérifié par gpgv : publication de première
#           apparition, puis celles des 48 dernières heures). Une source manquante ou non vérifiée
#           fait échouer la commande.
#           --git (CI) : HEAD = $GITHUB_SHA = commit de l'étiquette, arbre propre, et le commit est
#           sur main (API GitHub : commit de la branche main, puis comparaison de ce commit avec
#           $GITHUB_SHA, identical ou behind ; gh et GH_TOKEN nécessaires).
#   verify  hors ligne, barrière de publication : ensemble exact des fichiers, SHA256SUMS, check,
#           chaque membre des archives comparé à l'index, union des images = index, chaque .dsc et
#           ses fichiers, xz -t, crates vendues = entrées « registry » de Cargo.lock, et
#           packaging/sources-digest.sh sur l'arbre archivé = champ Osmose-Sources des listes.
#
# Variables d'environnement :
#   OSMOSE_RELEASE_WORK       dossier de travail (défaut : mktemp -d) ; hors du dépôt et de <dossier>
#   OSMOSE_DEBIAN_KEYRING     trousseau de l'archive Debian (défaut :
#                             /usr/share/keyrings/debian-archive-keyring.gpg)
#   OSMOSE_SOURCES_PART_MAX   taille maximale d'une archive de sources Debian (défaut : 1887436800)
#   OSMOSE_SNAPSHOT_URL       défaut : https://snapshot.debian.org (http://127.0.0.1 pour les tests)
#   OSMOSE_RELEASE_MIN_FREE   espace libre exigé par fetch, en octets (défaut : 6 Gio)
#   GITHUB_SHA, GITHUB_REPOSITORY, GH_TOKEN   (fetch --git)
#   GITHUB_SERVER_URL, GITHUB_RUN_ID          (SOURCES.md : run de construction)
set -euo pipefail

log() { printf '[release-sources] %s\n' "$*" >&2; }
die() { printf '[release-sources] ERREUR : %s\n' "$*" >&2; exit 1; }
usage() {
    echo "Usage : $0 check <dossier> <étiquette> | fetch [--git] <dossier> <étiquette> | verify <dossier> <étiquette>" >&2
    exit 2
}

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
PY=(python3 -I "$ROOT/scripts/release_sources.py")
TAG_RE='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-rc\.(0|[1-9][0-9]*))?$'
ARCHES=(amd64 arm64)
IMAGE_SUFFIXES=(.qcow2 .qcow2.sha256 .manifest.json .sources.tsv)
KEYRING=${OSMOSE_DEBIAN_KEYRING:-/usr/share/keyrings/debian-archive-keyring.gpg}
PART_MAX=${OSMOSE_SOURCES_PART_MAX:-1887436800}
MIN_FREE=${OSMOSE_RELEASE_MIN_FREE:-6442450944}
MKOSI_SOURCES="$ROOT/image/mkosi.sandbox/etc/apt/sources.list.d/mkosi.sources"

# safe.directory : le script peut tourner en root sur un dépôt qui appartient à un autre utilisateur.
git_() { git -c safe.directory="$ROOT" -C "$ROOT" "$@"; }

parse_tag() {
    [[ $1 =~ $TAG_RE ]] || die "étiquette invalide : « ${1//[^A-Za-z0-9._-]/?} » (attendu : vX.Y.Z ou vX.Y.Z-rc.N)"
    TAG=$1
    BASE_VERSION="${BASH_REMATCH[1]}.${BASH_REMATCH[2]}.${BASH_REMATCH[3]}"
    if [ -n "${BASH_REMATCH[4]}" ]; then
        DEB_VERSION="$BASE_VERSION~rc.${BASH_REMATCH[5]}"
        FINAL=0
    else
        DEB_VERSION=$BASE_VERSION
        FINAL=1
    fi
    PREFIX="osmose-${TAG#v}"
}

parse_dir() {
    if [ ! -d "$1" ] || [ -L "$1" ]; then die "dossier introuvable : $1"; fi
    DIR=$(cd "$1" && pwd -P)
}

image_names() {
    local a s
    for a in "${ARCHES[@]}"; do
        for s in "${IMAGE_SUFFIXES[@]}"; do
            printf '%s\n' "osmose-vps-$a$s"
        done
    done
}

workspace_version() {
    # Première clé « version = "x.y.z" » de [workspace.package] (comme packaging/build-deb.sh).
    awk '
        /^\[workspace\.package\]/ { inws = 1; next }
        /^\[/ { inws = 0 }
        inws && $1 == "version" { gsub(/[" ]/, "", $3); print $3; exit }
    ' "$ROOT/Cargo.toml"
}

repo_url() {
    if [ -n "${GITHUB_SERVER_URL:-}" ] && [ -n "${GITHUB_REPOSITORY:-}" ]; then
        printf '%s/%s\n' "$GITHUB_SERVER_URL" "$GITHUB_REPOSITORY"
    else
        awk '
            /^\[workspace\.package\]/ { inws = 1; next }
            /^\[/ { inws = 0 }
            inws && $1 == "repository" { gsub(/[" ]/, "", $3); print $3; exit }
        ' "$ROOT/Cargo.toml"
    fi
}

# ------------------------------------------------------------------ dossier de travail

RUN=""
CLEAN_BASE=""
CREATED=()
on_exit() {
    local rc=$?
    if [ "$rc" -ne 0 ] && [ ${#CREATED[@]} -gt 0 ]; then
        rm -f -- "${CREATED[@]}"
    fi
    if [ -n "$RUN" ]; then rm -rf -- "$RUN"; fi
    if [ -n "$CLEAN_BASE" ]; then rm -rf -- "$CLEAN_BASE"; fi
    return "$rc"
}
trap on_exit EXIT

setup_work() {
    local base=${OSMOSE_RELEASE_WORK:-}
    if [ -n "$base" ]; then
        [[ $base == /* ]] || die "OSMOSE_RELEASE_WORK doit être un chemin absolu"
        mkdir -p -- "$base"
    else
        base=$(mktemp -d "${TMPDIR:-/tmp}/osmose-release.XXXXXX")
        CLEAN_BASE=$base
    fi
    base=$(cd "$base" && pwd -P)
    case "$base/" in
        "$ROOT"/* | "$DIR"/*) die "dossier de travail dans le dépôt ou dans $DIR : $base" ;;
    esac
    RUN=$(mktemp -d "$base/run.XXXXXX")
    # Chemin écrit dans la configuration d'APT : pas d'espace ni de guillemet.
    [[ $RUN =~ ^/[A-Za-z0-9._/+-]+$ ]] || die "chemin du dossier de travail non pris en charge : $RUN"
}

# ------------------------------------------------------------------ check

do_check() {
    local name f re content ctl
    while IFS= read -r name; do
        f="$DIR/$name"
        if [ ! -f "$f" ] || [ -L "$f" ]; then die "fichier manquant : $name"; fi
    done < <(image_names)
    shopt -s nullglob dotglob
    for f in "$DIR"/osmose-vps-*; do
        name=${f##*/}
        image_names | grep -xF -- "$name" >/dev/null || die "fichier inattendu : ${name//[^A-Za-z0-9._-]/?}"
    done
    shopt -u nullglob dotglob

    for a in "${ARCHES[@]}"; do
        f="$DIR/osmose-vps-$a.qcow2.sha256"
        re="^[0-9a-f]{64} [ *]osmose-vps-$a\\.qcow2\$"
        content=$(cat -- "$f")
        if ! [[ $content =~ $re ]] || [ "$(wc -l < "$f")" -ne 1 ]; then
            die "osmose-vps-$a.qcow2.sha256 : une ligne « <sha256>  osmose-vps-$a.qcow2 » attendue"
        fi
        (cd "$DIR" && sha256sum --strict --quiet -c -- "osmose-vps-$a.qcow2.sha256") ||
            die "osmose-vps-$a.qcow2 : empreinte SHA-256 incorrecte"
    done

    "${PY[@]}" check "$DIR" "$DEB_VERSION" >&2

    local cargo_version
    cargo_version=$(workspace_version)
    [ "$cargo_version" = "$BASE_VERSION" ] ||
        die "version ${cargo_version:-absente} de Cargo.toml ([workspace.package]) différente de celle de l'étiquette $TAG ($BASE_VERSION)"

    if [ "$FINAL" = 1 ]; then
        shopt -s nullglob
        ctl=("$ROOT"/packaging/debian/*.control.in)
        shopt -u nullglob
        [ ${#ctl[@]} -gt 0 ] || die "packaging/debian/*.control.in introuvables"
        if grep -qF -e '@example.com' -- "${ctl[@]}"; then
            die "étiquette finale $TAG refusée : le champ Maintainer de packaging/debian/*.control.in contient encore une adresse @example.com (action 10 de docs/conformite-ia.md). Une étiquette rc (${TAG}-rc.N) reste possible."
        fi
    fi
    log "check : $TAG ($DEB_VERSION), images et listes cohérentes"
}

# ------------------------------------------------------------------ fetch

check_free_space() {
    local p avail
    [[ $MIN_FREE =~ ^[0-9]+$ ]] || die "OSMOSE_RELEASE_MIN_FREE invalide"
    for p in "$RUN" "$DIR"; do
        avail=$(df -B1 --output=avail -- "$p" | tail -n 1 | tr -d ' ')
        [[ $avail =~ ^[0-9]+$ ]] || die "espace libre illisible : $p"
        [ "$avail" -ge "$MIN_FREE" ] ||
            die "espace libre insuffisant dans $p : $avail octets ($MIN_FREE exigés, OSMOSE_RELEASE_MIN_FREE)"
    done
}

git_checks() {
    local tag_commit status main_ref main_type main_sha
    COMMIT=$(git_ rev-parse --verify --quiet 'HEAD^{commit}') || die "HEAD introuvable dans $ROOT"
    tag_commit=$(git_ rev-parse --verify --quiet "refs/tags/$TAG^{commit}") || tag_commit=""
    if [ "$GIT_MODE" = 1 ]; then
        [[ ${GITHUB_SHA:-} =~ ^[0-9a-f]{40}$ ]] || die "GITHUB_SHA absent ou invalide"
        [[ ${GITHUB_REPOSITORY:-} =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || die "GITHUB_REPOSITORY absent ou invalide"
        [ "$COMMIT" = "$GITHUB_SHA" ] || die "HEAD ($COMMIT) différent de GITHUB_SHA ($GITHUB_SHA)"
        [ "$tag_commit" = "$COMMIT" ] || die "l'étiquette $TAG ne pointe pas sur HEAD ($COMMIT)"
        [ -z "$(git_ status --porcelain --untracked-files=no)" ] || die "arbre de travail modifié : sources différentes de l'étiquette"
        command -v gh >/dev/null 2>&1 || die "gh introuvable"
        # Commit de la branche main d'abord, puis comparaison de deux empreintes : « main » seul
        # pourrait désigner une étiquette du même nom.
        main_ref=$(gh api "repos/$GITHUB_REPOSITORY/git/ref/heads/main" | "${PY[@]}" gh-object) ||
            die "branche main introuvable sur GitHub"
        read -r main_type main_sha <<< "$main_ref"
        [ "$main_type" = commit ] || die "branche main : objet inattendu ($main_type)"
        status=$(gh api "repos/$GITHUB_REPOSITORY/compare/$main_sha...$GITHUB_SHA" | "${PY[@]}" gh-compare) ||
            die "comparaison avec main impossible"
        case "$status" in
            identical | behind) log "commit $COMMIT sur main ($status)" ;;
            *) die "le commit $COMMIT de l'étiquette n'est pas sur main (comparaison : $status)" ;;
        esac
    else
        [ "$tag_commit" = "$COMMIT" ] ||
            log "AVERTISSEMENT : l'étiquette $TAG ne pointe pas sur HEAD : sources d'Osmose prises à HEAD ($COMMIT)"
        [ -z "$(git_ status --porcelain --untracked-files=no)" ] ||
            log "AVERTISSEMENT : arbre de travail modifié : les sources d'Osmose sont celles de HEAD"
    fi
    EPOCH=$(git_ log -1 --format=%ct "$COMMIT")
    [[ $EPOCH =~ ^[0-9]+$ ]] || die "date du commit illisible"
}

apt_setup() {
    local A=$RUN/apt
    [[ $KEYRING =~ ^/[A-Za-z0-9._/+-]+$ ]] || die "OSMOSE_DEBIAN_KEYRING : chemin absolu sans espace attendu"
    if [ ! -f "$KEYRING" ] || [ ! -r "$KEYRING" ]; then die "trousseau de l'archive Debian introuvable : $KEYRING"; fi
    [ -f "$MKOSI_SOURCES" ] || die "sources APT de la construction introuvables : $MKOSI_SOURCES"
    mkdir -p "$A/etc/apt/sources.list.d" "$A/etc/apt/apt.conf.d" "$A/etc/apt/preferences.d" \
        "$A/etc/apt/trusted.gpg.d" "$A/var/lib/apt/lists/partial" "$A/var/cache/apt/archives/partial" \
        "$A/var/log/apt"
    : > "$A/status"
    # APT_CONFIG est lu avant Dir::Etc::parts : la configuration de l'hôte est ignorée.
    {
        printf 'Dir "%s/";\n' "$A"
        printf 'Dir::State::status "%s/status";\n' "$A"
        printf 'Acquire::Languages "none";\n'
        printf 'Acquire::Retries "5";\n'
        # En root, les dossiers de $RUN (0700) ne sont pas accessibles à l'utilisateur _apt.
        if [ "$(id -u)" -eq 0 ]; then printf 'APT::Sandbox::User "root";\n'; fi
    } > "$A/apt.conf"
    # Mêmes dépôts que la construction, en deb-src, signés par le trousseau épinglé.
    sed -e 's/^Types: deb$/Types: deb-src/' -e "s|^Signed-By: .*|Signed-By: $KEYRING|" \
        "$MKOSI_SOURCES" > "$A/etc/apt/sources.list.d/osmose.sources"
    local n_types n_src n_signed
    n_types=$(grep -c '^Types:' "$A/etc/apt/sources.list.d/osmose.sources" || true)
    n_src=$(grep -c '^Types: deb-src$' "$A/etc/apt/sources.list.d/osmose.sources" || true)
    n_signed=$(grep -cxF "Signed-By: $KEYRING" "$A/etc/apt/sources.list.d/osmose.sources" || true)
    if [ "$n_types" -lt 1 ] || [ "$n_types" != "$n_src" ] || [ "$n_types" != "$n_signed" ]; then
        die "mkosi.sources : chaque entrée doit avoir « Types: deb » et « Signed-By: »"
    fi
    export APT_CONFIG="$A/apt.conf"
}

fetch_debian() {
    local line src ver d n_ok=0 n_missing=0
    apt_setup
    log "APT : index des sources (deb-src)"
    apt-get -q update --error-on=any >&2 || die "apt-get update a échoué"
    mkdir "$RUN/apt-src"
    : > "$RUN/missing.tsv"
    while IFS= read -r line; do
        src=${line%%$'\t'*}
        ver=${line#*$'\t'}
        d="$RUN/apt-src/$src=$ver"
        mkdir "$d"
        if (cd "$d" && apt-get -q --download-only --only-source source "$src=$ver") < /dev/null > "$RUN/apt-source.log" 2>&1; then
            n_ok=$((n_ok + 1))
        else
            log "absent des dépôts Debian actuels : $src $ver"
            sed 's/^/    /' "$RUN/apt-source.log" | tail -n 5 >&2
            rm -rf -- "$d"
            printf '%s\t%s\n' "$src" "$ver" >> "$RUN/missing.tsv"
            n_missing=$((n_missing + 1))
        fi
    done < "$RUN/union.tsv"
    log "APT : $n_ok paquets sources téléchargés, $n_missing absents"
    if [ "$n_missing" -gt 0 ]; then
        command -v gpgv >/dev/null 2>&1 || die "gpgv introuvable (repli sur snapshot.debian.org)"
        mkdir -m 700 "$RUN/gnupg"
        "${PY[@]}" snapshot "$KEYRING" "$MKOSI_SOURCES" "$RUN/missing.tsv" "$RUN/snapshot" "$RUN/gnupg"
    else
        mkdir "$RUN/snapshot"
    fi
}

pack_debian() {
    local nparts n out size
    mkdir "$RUN/lists"
    CREATED+=("$DIR/osmose-$TAG-debian-sources.tsv")
    nparts=$("${PY[@]}" index "$DIR" "$TAG" "$RUN/apt-src" "$RUN/snapshot" "$RUN/pool" "$RUN/lists" "$PART_MAX")
    [[ $nparts =~ ^[1-9][0-9]*$ ]] || die "nombre d'archives invalide"
    rm -rf -- "$RUN/apt-src" "$RUN/snapshot" "$RUN/snapshot.tmp"
    for n in $(seq 1 "$nparts"); do
        out="$DIR/osmose-$TAG-debian-sources-$n.tar"
        CREATED+=("$out")
        tar --create --file="$out" --format=gnu --owner=0 --group=0 --numeric-owner \
            --mtime="@$EPOCH" --mode='a=r,u+w' --no-recursion -C "$RUN/pool" \
            --verbatim-files-from --files-from="$RUN/lists/part-$n.list"
        size=$(stat -c %s -- "$out")
        [ "$size" -le "$PART_MAX" ] || die "${out##*/} : $size octets, plus que $PART_MAX"
        # Fichiers archivés supprimés aussitôt (place sur le disque).
        (cd "$RUN/pool" && xargs -r -d '\n' rm -f -- < "$RUN/lists/part-$n.list")
        log "${out##*/} : $size octets"
    done
    rm -rf -- "$RUN/pool"
}

pack_osmose() {
    local src=$RUN/osmose-src out="$DIR/osmose-$TAG-sources.tar.xz" registry
    mkdir "$src"
    git_ archive --format=tar --prefix="$PREFIX/" "$COMMIT" | tar -x -C "$src" --no-same-owner
    registry=$(grep -c '^source = "registry+' "$src/$PREFIX/Cargo.lock" || true)
    CRATES=$registry
    if [ "$registry" -gt 0 ]; then
        command -v cargo >/dev/null 2>&1 || die "cargo introuvable (cargo vendor)"
        log "cargo vendor : $registry crates"
        (cd "$src/$PREFIX" && CARGO_HOME="$RUN/cargo-home" cargo vendor --locked --versioned-dirs vendor) \
            > "$RUN/cargo-vendor.out" || die "cargo vendor a échoué"
        rm -rf -- "$RUN/cargo-home"
        # Hors de .cargo/ (compté dans l'empreinte Osmose-Sources). Avec « cargo --config <fichier> »,
        # un chemin relatif part du dossier parent de celui du fichier : vendor est donc désigné
        # par <préfixe>/vendor.
        [ "$(grep -cxF 'directory = "vendor"' "$RUN/cargo-vendor.out" || true)" -eq 1 ] ||
            die "configuration inattendue produite par cargo vendor"
        {
            echo "# Vendored crates (cargo vendor --locked --versioned-dirs vendor)."
            echo "# Offline build from this directory, without renaming it:"
            echo "#   cargo --config cargo-vendor.toml build --offline --locked --release"
            echo "# Cargo resolves this relative path from the parent directory: see SOURCES.md."
            sed "s|^directory = \"vendor\"\$|directory = \"$PREFIX/vendor\"|" "$RUN/cargo-vendor.out"
        } > "$src/$PREFIX/cargo-vendor.toml"
    fi
    CREATED+=("$out")
    tar --create --file=- --sort=name --format=gnu --owner=0 --group=0 --numeric-owner \
        --mtime="@$EPOCH" --mode='u+rw,go-w' --hard-dereference -C "$src" "$PREFIX" |
        xz -T0 -6 > "$out"
    rm -rf -- "$src"
    log "${out##*/} : $(stat -c %s -- "$out") octets"
}

do_fetch() {
    local name f url
    do_check
    # Dossier neuf : les 8 fichiers des images seulement.
    shopt -s nullglob dotglob
    for f in "$DIR"/*; do
        name=${f##*/}
        image_names | grep -xF -- "$name" >/dev/null || die "$DIR contient déjà ${name//[^A-Za-z0-9._-]/?} : dossier neuf attendu (8 fichiers des images)"
    done
    shopt -u nullglob dotglob
    for name in tar xz sha256sum apt-get df; do
        command -v "$name" >/dev/null 2>&1 || die "outil manquant : $name"
    done
    [[ $PART_MAX =~ ^[1-9][0-9]*$ ]] || die "OSMOSE_SOURCES_PART_MAX invalide"
    url=$(repo_url)
    [[ $url =~ ^https://[A-Za-z0-9.-]+/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || die "adresse du dépôt introuvable"
    setup_work
    check_free_space
    git_checks

    "${PY[@]}" union "$DIR" > "$RUN/union.tsv"
    log "$(wc -l < "$RUN/union.tsv") paquets sources à réunir"
    fetch_debian
    pack_debian
    pack_osmose

    CREATED+=("$DIR/SOURCES.md")
    "${PY[@]}" sources-md "$DIR" "$TAG" "$EPOCH" "$COMMIT" "$url" "$CRATES" > "$DIR/SOURCES.md"
    CREATED+=("$DIR/SHA256SUMS")
    (cd "$DIR" && find . -maxdepth 1 -type f ! -name SHA256SUMS -printf '%f\n' | LC_ALL=C sort |
        xargs -d '\n' sha256sum --) > "$RUN/SHA256SUMS"
    mv -- "$RUN/SHA256SUMS" "$DIR/SHA256SUMS"
    "${PY[@]}" layout "$DIR" "$TAG"
    CREATED=()
    log "fetch : sources réunies dans $DIR ($(wc -l < "$DIR/SHA256SUMS") fichiers dans SHA256SUMS)"
}

# ------------------------------------------------------------------ verify

do_verify() {
    local got want crates
    "${PY[@]}" layout "$DIR" "$TAG"
    (cd "$DIR" && sha256sum --strict --quiet -c SHA256SUMS) || die "SHA256SUMS : empreinte incorrecte"
    do_check
    setup_work
    "${PY[@]}" verify "$DIR" "$TAG" >&2
    xz -t -- "$DIR/osmose-$TAG-sources.tar.xz" || die "osmose-$TAG-sources.tar.xz : archive xz invalide"
    mkdir "$RUN/digest"
    crates=$("${PY[@]}" osmose-tar "$DIR/osmose-$TAG-sources.tar.xz" "$PREFIX" "$RUN/digest")
    # Empreinte calculée par le script du dépôt (jamais par celui de l'archive vérifiée), sur les
    # seules entrées qu'il lit.
    mkdir -p "$RUN/digest/$PREFIX/packaging"
    cp -- "$ROOT/packaging/sources-digest.sh" "$RUN/digest/$PREFIX/packaging/sources-digest.sh"
    got=$(bash "$RUN/digest/$PREFIX/packaging/sources-digest.sh") || die "empreinte des sources d'Osmose impossible"
    want=$("${PY[@]}" osmose-digest "$DIR")
    [ "$got" = "$want" ] ||
        die "sources d'Osmose : empreinte $got différente du champ Osmose-Sources des images ($want)"
    log "verify : $TAG prêt à publier ($crates crates vendues, Osmose-Sources $got)"
}

# ------------------------------------------------------------------ point d'entrée

[ $# -ge 1 ] || usage
CMD=$1
shift
GIT_MODE=0
if [ "$CMD" = fetch ] && [ "${1:-}" = --git ]; then
    GIT_MODE=1
    shift
fi
[ $# -eq 2 ] || usage
command -v python3 >/dev/null 2>&1 || die "python3 introuvable"
parse_tag "$2"
parse_dir "$1"
case "$CMD" in
    check) do_check ;;
    fetch) do_fetch ;;
    verify) do_verify ;;
    *) usage ;;
esac
