#!/usr/bin/env bash
# Construit les paquets Debian d'Osmose dans dist/ :
#   - osmose_<version>_<arch>.deb   : binaires + arborescence packaging/files/
#   - osmose-base_<version>_all.deb : configuration de l'OS (packaging/base/)
#
# Usage : packaging/build-deb.sh <amd64|arm64>
#
# Variables d'environnement :
#   CARGO_TARGET_DIR      répertoire cible cargo (défaut : <dépôt>/target)
#   OSMOSE_DEB_VERSION    version des paquets : X.Y.Z (défaut : version du workspace Cargo) ou
#                         X.Y.Z~rc.N (étiquette vX.Y.Z-rc.N), X.Y.Z étant toujours la version du
#                         workspace Cargo ; « ~ » classe la rc avant la version finale X.Y.Z
#   OSMOSE_DIST_DIR       répertoire de sortie (défaut : <dépôt>/dist)
#   OSMOSE_STRICT=1       échouer si un binaire ne compile pas (défaut : avertissement)
#   OSMOSE_SKIP_CARGO=1   ne pas compiler, utiliser les binaires déjà présents (le paquet est
#                         alors marqué « Osmose-Sources: inconnue », périmé pour test-static)
#   OSMOSE_CARGO_FLAGS    options supplémentaires pour « cargo build » (ex. --locked)
#   OSMOSE_ARM64_SYSROOT  arm64 sur hôte x86-64 : sysroot de scripts/arm64-sysroot.sh
#                         (fontconfig/freetype arm64 pour osmose-shell)
#   SOURCE_DATE_EPOCH     horodatage des fichiers des paquets (défaut : dernier commit)
#
# Les composants Rust sont développés en parallèle : un binaire qui ne compile pas
# est simplement absent du paquet (sauf OSMOSE_STRICT=1). Un binaire n'est jamais
# empaqueté s'il n'a pas été (re)construit avec succès par cette exécution.
set -euo pipefail

log() { printf '[build-deb] %s\n' "$*" >&2; }
die() { printf '[build-deb] ERREUR : %s\n' "$*" >&2; exit 1; }
usage() { echo "Usage : $0 <amd64|arm64>" >&2; exit 2; }

[ $# -eq 1 ] || usage
ARCH=$1
case "$ARCH" in
    amd64) TRIPLE="" ;;
    arm64) TRIPLE="aarch64-unknown-linux-gnu" ;;
    *) usage ;;
esac

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
DEBIAN_DIR="$ROOT/packaging/debian"
DIST=${OSMOSE_DIST_DIR:-$ROOT/dist}
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$ROOT/target}
STRICT=${OSMOSE_STRICT:-0}
SKIP_CARGO=${OSMOSE_SKIP_CARGO:-0}
read -r -a EXTRA_CARGO_FLAGS <<< "${OSMOSE_CARGO_FLAGS:-}"

for tool in dpkg-deb readelf md5sum python3 gzip; do
    command -v "$tool" >/dev/null 2>&1 || die "outil manquant : $tool"
done

workspace_version() {
    # Première clé « version = "x.y.z" » de [workspace.package].
    awk '
        /^\[workspace\.package\]/ { inws = 1; next }
        /^\[/ { inws = 0 }
        inws && $1 == "version" { gsub(/[" ]/, "", $3); print $3; exit }
    ' "$ROOT/Cargo.toml"
}

# Version des paquets : celle du workspace Cargo (X.Y.Z, celle qu'affichent les binaires), ou
# X.Y.Z~rc.N pour une étiquette vX.Y.Z-rc.N : une rc n'a ainsi jamais la version d'une finale
# (scripts/release-sources.sh vérifie la correspondance avec l'étiquette).
CARGO_VERSION_RE='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'
DEB_VERSION_RE='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(~rc\.(0|[1-9][0-9]*))?$'
CARGO_VERSION=$(workspace_version)
[ -n "$CARGO_VERSION" ] || die "version introuvable dans Cargo.toml"
[[ $CARGO_VERSION =~ $CARGO_VERSION_RE ]] ||
    die "version du workspace Cargo invalide : $CARGO_VERSION (X.Y.Z attendu)"
VERSION=${OSMOSE_DEB_VERSION:-$CARGO_VERSION}
[[ $VERSION =~ $DEB_VERSION_RE ]] ||
    die "OSMOSE_DEB_VERSION invalide : $VERSION (X.Y.Z ou X.Y.Z~rc.N attendu)"
[ "${VERSION%%"~"*}" = "$CARGO_VERSION" ] ||
    die "OSMOSE_DEB_VERSION $VERSION ne correspond pas à la version du workspace Cargo ($CARGO_VERSION)"

# Horodatage des fichiers des paquets. Passé à dpkg-deb seulement (pas à cargo) : le script
# de construction d'aws-lc-sys dépend de SOURCE_DATE_EPOCH, une valeur qui change à chaque
# exécution (dépôt sans commit) recompilerait toute la pile TLS.
DEB_EPOCH=${SOURCE_DATE_EPOCH:-$(git -C "$ROOT" log -1 --format=%ct 2>/dev/null || date +%s)}
[[ $DEB_EPOCH =~ ^[0-9]+$ ]] || die "SOURCE_DATE_EPOCH invalide : $DEB_EPOCH"

# binaire:crate cargo:destination dans le paquet
BINARIES=(
    "osmosed:osmosed:usr/bin/osmosed"
    "osm:osm:usr/bin/osm"
    "osmose-shell:osmose-shell:usr/bin/osmose-shell"
    "osmose-mcp:osmose-mcp:usr/bin/osmose-mcp"
    "osmose-winrun:osmose-winrun:usr/bin/osmose-winrun"
    "osmose-broker:osmose-broker:usr/libexec/osmose/osmose-broker"
)

CARGO_ARGS=(build --release)
if [ -n "$TRIPLE" ]; then
    CARGO_ARGS+=(--target "$TRIPLE")
    BIN_DIR="$CARGO_TARGET_DIR/$TRIPLE/release"
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER:-aarch64-linux-gnu-gcc}
    export CC_aarch64_unknown_linux_gnu=${CC_aarch64_unknown_linux_gnu:-aarch64-linux-gnu-gcc}
    export AR_aarch64_unknown_linux_gnu=${AR_aarch64_unknown_linux_gnu:-aarch64-linux-gnu-ar}
    export PKG_CONFIG_ALLOW_CROSS=1
    # pkg-config ne doit jamais renvoyer les bibliothèques de l'hôte (x86-64) pour la
    # cible : seulement les .pc multiarch arm64 (paquets <nom>-dev:arm64).
    export PKG_CONFIG_LIBDIR_aarch64_unknown_linux_gnu=${PKG_CONFIG_LIBDIR_aarch64_unknown_linux_gnu:-/usr/lib/aarch64-linux-gnu/pkgconfig:/usr/share/pkgconfig}
    # osmose-shell (slint) se lie à fontconfig et freetype : il faut leurs versions arm64,
    # soit installées sur l'hôte (multiarch, ou hôte arm64), soit dans un sysroot préparé par
    # scripts/arm64-sysroot.sh (OSMOSE_ARM64_SYSROOT), sans toucher aux paquets de l'hôte.
    LIBDIR_ARM64=/usr/lib/aarch64-linux-gnu
    if [ -n "${OSMOSE_ARM64_SYSROOT:-}" ] && [ "$(uname -m)" != aarch64 ]; then
        SYSROOT=$(cd "$OSMOSE_ARM64_SYSROOT" 2>/dev/null && pwd) || die "OSMOSE_ARM64_SYSROOT introuvable : $OSMOSE_ARM64_SYSROOT"
        [[ $SYSROOT =~ ^/[A-Za-z0-9._/-]+$ ]] || die "OSMOSE_ARM64_SYSROOT : chemin invalide (espaces, caractères spéciaux)"
        LIBDIR_ARM64=$SYSROOT/usr/lib/aarch64-linux-gnu
        export PKG_CONFIG_SYSROOT_DIR_aarch64_unknown_linux_gnu=$SYSROOT
        export PKG_CONFIG_LIBDIR_aarch64_unknown_linux_gnu=$SYSROOT/usr/lib/aarch64-linux-gnu/pkgconfig:$SYSROOT/usr/share/pkgconfig
        # Dépendances indirectes de libfontconfig.so (freetype, expat, png, brotli…).
        export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS:+$CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS }-C link-arg=-Wl,-rpath-link,$LIBDIR_ARM64"
        log "sysroot arm64 : $SYSROOT"
    fi
    for lib in libfontconfig.so libfreetype.so; do
        if [ ! -e "$LIBDIR_ARM64/$lib" ]; then
            log "AVERTISSEMENT : $LIBDIR_ARM64/$lib absent : osmose-shell ne pourra pas être lié."
            log "  Préparez un sysroot : scripts/arm64-sysroot.sh <dossier>, puis OSMOSE_ARM64_SYSROOT=<dossier> ;"
            log "  ou, sur l'hôte : dpkg --add-architecture arm64 puis apt-get install libfontconfig-dev:arm64 libfreetype-dev:arm64"
            break
        fi
    done
else
    BIN_DIR="$CARGO_TARGET_DIR/release"
fi
if [ ${#EXTRA_CARGO_FLAGS[@]} -gt 0 ]; then
    CARGO_ARGS+=("${EXTRA_CARGO_FLAGS[@]}")
fi

declare -A BUILT=()
FAILED=()

# Empreinte des sources Rust compilées (champ « Osmose-Sources » du paquet osmose), prise avant
# la compilation : scripts/test-static.sh signale ainsi un paquet construit avec d'anciennes
# sources. Binaires déjà présents (OSMOSE_SKIP_CARGO=1) : sources inconnues.
if [ "$SKIP_CARGO" = "1" ]; then
    SOURCES_DIGEST=inconnue
else
    SOURCES_DIGEST=$("$ROOT/packaging/sources-digest.sh") || die "empreinte des sources Rust impossible"
fi

if [ "$SKIP_CARGO" = "1" ]; then
    log "compilation ignorée (OSMOSE_SKIP_CARGO=1)"
    for entry in "${BINARIES[@]}"; do
        IFS=: read -r bin crate _ <<< "$entry"
        [ -x "$BIN_DIR/$bin" ] && BUILT[$crate]=1
    done
else
    command -v cargo >/dev/null 2>&1 || die "cargo introuvable"
    all_pkgs=()
    for entry in "${BINARIES[@]}"; do
        IFS=: read -r _ crate _ <<< "$entry"
        all_pkgs+=(-p "$crate")
    done
    log "compilation (release, $ARCH) dans $CARGO_TARGET_DIR"
    if (cd "$ROOT" && cargo "${CARGO_ARGS[@]}" "${all_pkgs[@]}" --bins); then
        for entry in "${BINARIES[@]}"; do
            IFS=: read -r _ crate _ <<< "$entry"
            BUILT[$crate]=1
        done
    else
        log "la compilation groupée a échoué : compilation crate par crate"
        for entry in "${BINARIES[@]}"; do
            IFS=: read -r _ crate _ <<< "$entry"
            [ -n "${BUILT[$crate]:-}" ] && continue
            if (cd "$ROOT" && cargo "${CARGO_ARGS[@]}" -p "$crate" --bins); then
                BUILT[$crate]=1
            else
                FAILED+=("$crate")
            fi
        done
    fi
fi

WORK=$(mktemp -d "${TMPDIR:-/tmp}/osmose-deb.XXXXXX")
trap 'rm -rf "$WORK"' EXIT

# ------------------------------------------------------------------ utilitaires

normalize_tree() {
    # Répertoires 0755, fichiers 0644 ou 0755 (selon le bit x de la source).
    local stage=$1
    find "$stage" -path "$stage/DEBIAN" -prune -o -type d -print0 | xargs -0 -r chmod 0755
    find "$stage" -path "$stage/DEBIAN" -prune -o -type f -print0 |
        while IFS= read -r -d '' f; do
            if [ -x "$f" ]; then chmod 0755 "$f"; else chmod 0644 "$f"; fi
        done
    find "$stage" \( -name .gitkeep -o -name '*~' -o -name '*.orig' -o -name '*.rej' \) -delete
}

copy_tree() {
    local src=$1 dst=$2
    [ -d "$src" ] || return 0
    cp -a --no-preserve=ownership "$src/." "$dst/"
}

install_scripts() {
    local pkg=$1 stage=$2 s
    for s in preinst postinst prerm postrm triggers; do
        if [ -f "$DEBIAN_DIR/$pkg.$s" ]; then
            if [ "$s" = triggers ]; then
                install -m 0644 "$DEBIAN_DIR/$pkg.$s" "$stage/DEBIAN/$s"
            else
                install -m 0755 "$DEBIAN_DIR/$pkg.$s" "$stage/DEBIAN/$s"
            fi
        fi
    done
}

write_conffiles() {
    # Tout fichier régulier sous /etc est un conffile.
    local stage=$1
    if [ -d "$stage/etc" ]; then
        (cd "$stage" && find etc -type f | LC_ALL=C sort | sed 's|^|/|') > "$stage/DEBIAN/conffiles"
        [ -s "$stage/DEBIAN/conffiles" ] || rm -f "$stage/DEBIAN/conffiles"
    fi
}

write_md5sums() {
    local stage=$1
    (cd "$stage" && find . -path ./DEBIAN -prune -o -type f -print0 | LC_ALL=C sort -z |
        xargs -0 -r md5sum | sed 's|  \./|  |') > "$stage/DEBIAN/md5sums"
    [ -s "$stage/DEBIAN/md5sums" ] || rm -f "$stage/DEBIAN/md5sums"
}

installed_size() {
    du -sk --exclude=DEBIAN "$1" | cut -f1
}

render_control() {
    local template=$1 out=$2 size=$3 shlibs=$4
    sed -e "s|@VERSION@|$VERSION|g" \
        -e "s|@ARCH@|$ARCH|g" \
        -e "s|@INSTALLED_SIZE@|$size|g" \
        -e "s|@SHLIBS_DEPENDS@|$shlibs|g" \
        -e "s|@SOURCES_DIGEST@|$SOURCES_DIGEST|g" \
        "$template" > "$out"
}

# Dépendances déduites des bibliothèques liées dynamiquement (NEEDED).
soname_package() {
    case "$1" in
        libc.so.6|libm.so.6|libpthread.so.0|libdl.so.2|librt.so.1|libutil.so.1|ld-linux-*.so.*) echo libc6 ;;
        libgcc_s.so.1) echo libgcc-s1 ;;
        libstdc++.so.6) echo libstdc++6 ;;
        libssl.so.3|libcrypto.so.3) echo libssl3t64 ;;
        libz.so.1) echo zlib1g ;;
        liblzma.so.5) echo liblzma5 ;;
        libzstd.so.1) echo libzstd1 ;;
        libdbus-1.so.3) echo libdbus-1-3 ;;
        libsystemd.so.0) echo libsystemd0 ;;
        libudev.so.1) echo libudev1 ;;
        libxkbcommon.so.0) echo libxkbcommon0 ;;
        libxkbcommon-x11.so.0) echo libxkbcommon-x11-0 ;;
        libfontconfig.so.1) echo libfontconfig1 ;;
        libfreetype.so.6) echo libfreetype6 ;;
        libX11.so.6) echo libx11-6 ;;
        libX11-xcb.so.1) echo libx11-xcb1 ;;
        libxcb.so.1) echo libxcb1 ;;
        libXcursor.so.1) echo libxcursor1 ;;
        libXi.so.6) echo libxi6 ;;
        libXrandr.so.2) echo libxrandr2 ;;
        libpam.so.0) echo libpam0g ;;
        libseccomp.so.2) echo libseccomp2 ;;
        *) return 1 ;;
    esac
}

compute_shlibs() {
    local stage=$1 f lib pkg glibc="2.36" v
    declare -A pkgs=()
    while IFS= read -r -d '' f; do
        readelf -h "$f" >/dev/null 2>&1 || continue
        while read -r lib; do
            if pkg=$(soname_package "$lib"); then
                pkgs[$pkg]=1
            else
                log "AVERTISSEMENT : bibliothèque sans paquet connu : $lib ($(basename "$f"))"
                [ "$STRICT" = "1" ] && die "dépendance inconnue $lib"
            fi
        done < <(readelf -d "$f" 2>/dev/null | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p')
        v=$(readelf -W --dyn-syms "$f" 2>/dev/null | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -V | tail -n1 || true)
        if [ -n "$v" ] && [ "$(printf '%s\n%s\n' "$glibc" "$v" | sort -V | tail -n1)" = "$v" ]; then
            glibc=$v
        fi
    done < <(find "$stage/usr/bin" "$stage/usr/libexec" -type f -print0 2>/dev/null)
    local out="libc6 (>= $glibc)"
    unset 'pkgs[libc6]'
    for pkg in $(printf '%s\n' "${!pkgs[@]}" | LC_ALL=C sort); do
        out="$out, $pkg"
    done
    printf '%s' "$out"
}

# Bibliothèque standard de Rust (core, alloc, std…), liée statiquement dans chaque binaire :
# son avis de copyright et les textes des licences fournis avec la chaîne utilisée (composant
# rustc de rustup, share/doc/rust du sysroot), ajoutés à la fin des avis des bibliothèques.
# Sources et licences de la bibliothèque standard sont les mêmes pour toutes les cibles : la
# chaîne de l'hôte convient aussi à la compilation croisée arm64.
append_std_notices() {
    local out=$1 sysroot doc rustc_version f notice="" texts=()
    sysroot=$(cd "$ROOT" && rustc --print sysroot) || die "rustc --print sysroot a échoué"
    rustc_version=$(cd "$ROOT" && rustc -V) || die "rustc -V a échoué"
    doc=$sysroot/share/doc/rust
    # Avis propre à la bibliothèque standard ; à défaut, celui de toute la chaîne.
    for f in COPYRIGHT-library.html COPYRIGHT.html COPYRIGHT; do
        if [ -f "$doc/$f" ]; then notice=$doc/$f; break; fi
    done
    [ -n "$notice" ] || die "avis de la bibliothèque standard de Rust introuvable dans $doc (chaîne rustup attendue)"
    if [ -d "$doc/licenses" ]; then
        while IFS= read -r -d '' f; do
            texts+=("$f")
        done < <(find "$doc/licenses" -maxdepth 1 -type f -print0 | LC_ALL=C sort -z)
    fi
    for f in LICENSE-APACHE LICENSE-MIT; do
        [ -f "$doc/$f" ] && texts+=("$doc/$f")
    done
    [ ${#texts[@]} -gt 0 ] || die "textes des licences de Rust introuvables dans $doc (chaîne rustup attendue)"
    {
        printf '\n\nBibliothèque standard de Rust\n'
        printf '=============================\n\n'
        printf '%s\n' \
            "La bibliothèque standard de Rust (core, alloc, std et les bibliothèques qu'elle inclut)" \
            "est liée statiquement dans chaque binaire d'Osmose. Elle est distribuée sous licence" \
            "« MIT OR Apache-2.0 », sauf exceptions indiquées dans son avis de copyright, reproduit" \
            "ci-dessous. Suivent les textes des licences fournis avec la chaîne Rust (certains ne" \
            "concernent que le compilateur ou sa documentation)." \
            "Chaîne utilisée : $rustc_version." \
            "Sources : https://github.com/rust-lang/rust (étiquette de la version de rustc)."
        for f in "$notice" "${texts[@]}"; do
            printf '\n--- %s ---\n' "${f#"$sysroot"/}"
            cat "$f"
            # Fin de ligne finale, si le fichier n'en a pas.
            [ -z "$(tail -c 1 "$f")" ] || printf '\n'
        done
    } >> "$out"
}

build_package() {
    local stage=$1 out=$2
    write_conffiles "$stage"
    write_md5sums "$stage"
    SOURCE_DATE_EPOCH=$DEB_EPOCH dpkg-deb --root-owner-group -Zxz -z9 --build "$stage" "$out" >/dev/null
    log "paquet construit : ${out#"$ROOT"/} ($(du -h "$out" | cut -f1))"
}

mkdir -p "$DIST"

# ------------------------------------------------------------------ osmose (binaires)

STAGE="$WORK/osmose"
mkdir -p "$STAGE/DEBIAN"
copy_tree "$ROOT/packaging/files" "$STAGE"
# Fichiers propres à une architecture (ex. amd64 : appels système x86 du broker pour les
# scripts de maintenance des paquets i386 de Wine 32 bits).
copy_tree "$ROOT/packaging/files-$ARCH" "$STAGE"
normalize_tree "$STAGE"

included=()
missing=()
for entry in "${BINARIES[@]}"; do
    IFS=: read -r bin crate dest <<< "$entry"
    if [ -n "${BUILT[$crate]:-}" ] && [ -f "$BIN_DIR/$bin" ]; then
        install -D -m 0755 "$BIN_DIR/$bin" "$STAGE/$dest"
        included+=("$bin")
    else
        missing+=("$bin")
    fi
done

if [ ${#missing[@]} -gt 0 ]; then
    log "AVERTISSEMENT : binaires absents du paquet : ${missing[*]}"
    [ "$STRICT" = "1" ] && die "binaires manquants (OSMOSE_STRICT=1) : ${missing[*]}"
fi
log "binaires inclus : ${included[*]:-aucun}"

# Licences et avis des bibliothèques Rust liées statiquement dans les binaires, bibliothèque
# standard comprise (obligatoires : sans eux, pas de paquet). /usr/share/doc/osmose/copyright
# (sources) y renvoie.
if [ ${#included[@]} -gt 0 ]; then
    command -v cargo >/dev/null 2>&1 || die "cargo introuvable (avis des bibliothèques Rust)"
    notices_target=${TRIPLE:-$(rustc -vV 2>/dev/null | sed -n 's/^host: //p')}
    [ -n "$notices_target" ] || die "cible Rust introuvable (rustc -vV)"
    python3 -I "$ROOT/packaging/third-party-notices.py" --target "$notices_target" \
        --manifest "$ROOT/Cargo.toml" > "$WORK/dependances-rust.txt" ||
        die "avis des bibliothèques Rust impossibles à produire"
    append_std_notices "$WORK/dependances-rust.txt"
    install -d -m 0755 "$STAGE/usr/share/osmose/licences"
    gzip -9n < "$WORK/dependances-rust.txt" > "$STAGE/usr/share/osmose/licences/dependances-rust.txt.gz"
    chmod 0644 "$STAGE/usr/share/osmose/licences/dependances-rust.txt.gz"
    log "avis des bibliothèques Rust : $(sed -n 's/^\([0-9]*\) bibliothèques\.$/\1/p' "$WORK/dependances-rust.txt") bibliothèques"
fi

install_scripts osmose "$STAGE"
SHLIBS=$(compute_shlibs "$STAGE")
render_control "$DEBIAN_DIR/osmose.control.in" "$STAGE/DEBIAN/control" "$(installed_size "$STAGE")" "$SHLIBS"
rm -f "$DIST"/osmose_*_"$ARCH".deb
build_package "$STAGE" "$DIST/osmose_${VERSION}_${ARCH}.deb"

# ------------------------------------------------------------------ osmose-base (configuration)

STAGE="$WORK/osmose-base"
mkdir -p "$STAGE/DEBIAN"
copy_tree "$ROOT/packaging/base" "$STAGE"
# Répertoires vides (non suivis par git). /etc/skel : dossiers de données des nouveaux comptes
# (cloud-init), déclarés dans /etc/skel/.config/user-dirs.dirs (Wine y place les dossiers
# Windows « Bureau », « Téléchargements »…) ; seuls modifiables par les programmes Windows.
mkdir -p "$STAGE/etc/osmose/nftables.d" "$STAGE/var/lib/osmose" \
    "$STAGE/etc/skel/Documents" "$STAGE/etc/skel/Téléchargements" "$STAGE/etc/skel/Bureau" \
    "$STAGE/etc/skel/Images" "$STAGE/etc/skel/Musique" "$STAGE/etc/skel/Vidéos"
normalize_tree "$STAGE"
# Fragments sudo : 0440 (mode attendu par sudo/visudo).
if [ -d "$STAGE/etc/sudoers.d" ]; then
    find "$STAGE/etc/sudoers.d" -type f -exec chmod 0440 {} +
fi
install_scripts osmose-base "$STAGE"
ARCH_SAVED=$ARCH
ARCH=all render_control "$DEBIAN_DIR/osmose-base.control.in" "$STAGE/DEBIAN/control" "$(installed_size "$STAGE")" ""
ARCH=$ARCH_SAVED
rm -f "$DIST"/osmose-base_*_all.deb
build_package "$STAGE" "$DIST/osmose-base_${VERSION}_all.deb"

if [ ${#FAILED[@]} -gt 0 ]; then
    log "crates en échec de compilation : ${FAILED[*]}"
fi
log "terminé : $DIST"
