#!/usr/bin/env bash
# Prépare une racine Debian 13 arm64 minimale (« sysroot ») pour la compilation croisée
# d'osmose-shell depuis un hôte x86-64 : slint se lie à fontconfig (et donc à freetype,
# expat, libpng, zlib, bzip2, brotli), dont il faut les versions arm64.
#
# Usage : scripts/arm64-sysroot.sh <dossier>
#   puis : OSMOSE_ARM64_SYSROOT=<dossier> scripts/build.sh arm64
#
# Les paquets -dev de fontconfig et freetype et leurs dépendances sont seulement
# DÉPAQUETÉS (mmdebstrap --variant=extract) : rien n'est exécuté, rien n'est installé
# sur l'hôte, ses sources APT ne sont pas modifiées. Environ 60 Mio.
#
# Variables :
#   OSMOSE_DEBIAN_KEYRING   trousseau de l'archive Debian (défaut :
#                           /usr/share/keyrings/debian-archive-keyring.gpg)
#   OSMOSE_DEBIAN_MIRROR    miroir (défaut : https://deb.debian.org/debian)
#   OSMOSE_SYSROOT_CAINFO   fichier d'AC pour apt (mandataire HTTPS qui intercepte TLS)
#   https_proxy / HTTPS_PROXY : mandataire, transmis à apt s'il est défini.
#
# Inutile sur un hôte arm64 (CI : exécuteur ARM natif, paquets -dev installés normalement).
set -euo pipefail

log() { printf '[sysroot] %s\n' "$*" >&2; }
die() { printf '[sysroot] ERREUR : %s\n' "$*" >&2; exit 1; }

[ $# -eq 1 ] || { echo "Usage : $0 <dossier>" >&2; exit 2; }
DEST=$1
case "$DEST" in
    "" | / | /usr | /usr/* | /etc | /etc/*) die "dossier refusé : $DEST" ;;
esac
command -v mmdebstrap >/dev/null 2>&1 || die "mmdebstrap introuvable (apt-get install mmdebstrap)"

KEYRING=${OSMOSE_DEBIAN_KEYRING:-/usr/share/keyrings/debian-archive-keyring.gpg}
[ -r "$KEYRING" ] || die "trousseau Debian introuvable : $KEYRING (paquet debian-archive-keyring récent, ou OSMOSE_DEBIAN_KEYRING)"
MIRROR=${OSMOSE_DEBIAN_MIRROR:-https://deb.debian.org/debian}
[[ $MIRROR =~ ^https://[A-Za-z0-9.-]+(/[A-Za-z0-9._/-]*)?$ ]] || die "miroir invalide (HTTPS attendu) : $MIRROR"

aptopts=(--aptopt='APT::Install-Recommends "false"')
proxy=${https_proxy:-${HTTPS_PROXY:-}}
if [ -n "$proxy" ]; then
    [[ $proxy =~ ^https?://[A-Za-z0-9.-]+(:[0-9]+)?/?$ ]] || die "mandataire invalide : $proxy"
    aptopts+=(--aptopt="Acquire::https::Proxy \"$proxy\"")
fi
if [ -n "${OSMOSE_SYSROOT_CAINFO:-}" ]; then
    [ -r "$OSMOSE_SYSROOT_CAINFO" ] || die "OSMOSE_SYSROOT_CAINFO illisible"
    [[ $OSMOSE_SYSROOT_CAINFO =~ ^/[A-Za-z0-9._/-]+$ ]] || die "OSMOSE_SYSROOT_CAINFO : chemin invalide"
    aptopts+=(--aptopt="Acquire::https::CAInfo \"$OSMOSE_SYSROOT_CAINFO\"")
fi

PACKAGES=libfontconfig-dev,libfreetype-dev
# Fournis par la chaîne de compilation croisée de l'hôte (glibc, libgcc) : retirés du
# résultat, sinon l'éditeur de liens mélangerait deux glibc.
EXCLUDE=" libc6 libc6-dev libc-dev-bin libgcc-s1 libcrypt1 libcrypt-dev linux-libc-dev rpcsvc-proto "

tmp="$DEST.tmp.$$"
rm -rf "$tmp"
trap 'rm -rf "$tmp" "$tmp.keep"' EXIT
log "dépaquetage de $PACKAGES (trixie, arm64) dans $DEST"
mmdebstrap --variant=extract --architectures=arm64 \
    --keyring="$KEYRING" "${aptopts[@]}" --include="$PACKAGES" \
    --skip=cleanup/apt/lists --skip=cleanup/apt/cache \
    trixie "$tmp" \
    "deb $MIRROR trixie main" "deb $MIRROR trixie-updates main" \
    "deb ${MIRROR%/debian}/debian-security trixie-security main" >&2 ||
    die "mmdebstrap a échoué"

for deb in "$tmp"/var/cache/apt/archives/*.deb; do
    pkg=$(dpkg-deb --field "$deb" Package)
    case "$EXCLUDE" in *" $pkg "*) ;; *) continue ;; esac
    dpkg-deb --fsys-tarfile "$deb" | tar -t | while IFS= read -r f; do
        f=${f#./}
        if [ -n "$f" ] && { [ -f "$tmp/$f" ] || [ -L "$tmp/$f" ]; }; then rm -f "$tmp/$f"; fi
    done
done
# Seuls les fichiers utiles à l'éditeur de liens et à pkg-config sont gardés.
for d in usr/lib/aarch64-linux-gnu usr/share/pkgconfig usr/include; do
    [ -d "$tmp/$d" ] || continue
    mkdir -p "$tmp.keep/$(dirname "$d")"
    cp -a "$tmp/$d" "$tmp.keep/$d"
done
rm -rf "$tmp"
mv "$tmp.keep" "$tmp"
# Liens absolus (/usr/lib/…/libX.so -> /lib/…) : rendus relatifs au sysroot.
find "$tmp" -type l -lname '/*' | while IFS= read -r l; do
    target=$(readlink "$l")
    ln -sfn "$(realpath --relative-to="$(dirname "$l")" -m "$tmp$target")" "$l"
done
[ -e "$tmp/usr/lib/aarch64-linux-gnu/libfontconfig.so" ] || die "libfontconfig.so absent du résultat"
[ -e "$tmp/usr/lib/aarch64-linux-gnu/pkgconfig/fontconfig.pc" ] || die "fontconfig.pc absent du résultat"

rm -rf "$DEST"
mv "$tmp" "$DEST"
trap - EXIT
log "sysroot prêt : $DEST ($(du -sh "$DEST" | cut -f1))"
