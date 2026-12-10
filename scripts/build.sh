#!/usr/bin/env bash
# Construit l'image VPS d'Osmose.
#
# Usage : scripts/build.sh <amd64|arm64>
#
#   1. paquets Debian (packaging/build-deb.sh) ;
#   2. image disque mkosi (image/) ;
#   3. dist/osmose-vps-<arch>.raw (image brute) et dist/osmose-vps-<arch>.qcow2
#      (qemu-img convert -c -O qcow2, avec son .sha256) ;
#   4. dist/osmose-vps-<arch>.manifest.json (paquets de l'image, manifeste de mkosi) et
#      dist/osmose-vps-<arch>.sources.tsv (leurs paquets sources, écrits par
#      image/mkosi.postinst.chroot), tous deux obligatoires : la publication d'une version
#      (scripts/release-sources.sh) en a besoin ;
#   5. affiche les tailles.
#
# Variables d'environnement :
#   OSMOSE_SKIP_DEB=1   réutiliser les .deb déjà présents dans dist/
#   MKOSI               commande mkosi (défaut : mkosi)
#   MKOSI_ARGS          options supplémentaires pour mkosi (ex. --debug)
#   (et celles de packaging/build-deb.sh : CARGO_TARGET_DIR, OSMOSE_STRICT,
#   OSMOSE_ARM64_SYSROOT…)
#
# Pour arm64 sur un hôte x86-64 :
#   - binaires : compilation croisée ; osmose-shell a besoin de fontconfig/freetype arm64,
#     fournis par un sysroot (scripts/arm64-sysroot.sh <dossier>, puis
#     OSMOSE_ARM64_SYSROOT=<dossier>) ou par les paquets -dev:arm64 de l'hôte ;
#   - image : l'émulation qemu-aarch64 (qemu-user-static) est enregistrée dans binfmt_misc
#     si nécessaire, binfmt_misc étant monté au besoin (conteneur, redémarrage) : droits root.
set -euo pipefail

log() { printf '[build] %s\n' "$*" >&2; }
die() { printf '[build] ERREUR : %s\n' "$*" >&2; exit 1; }
usage() { echo "Usage : $0 <amd64|arm64>" >&2; exit 2; }

[ $# -eq 1 ] || usage
ARCH=$1
case "$ARCH" in
    amd64) MKOSI_ARCH=x86-64 ;;
    arm64) MKOSI_ARCH=arm64 ;;
    *) usage ;;
esac

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
DIST="$ROOT/dist"
IMAGE_DIR="$ROOT/image"
MKOSI=${MKOSI:-mkosi}
read -r -a EXTRA_MKOSI_ARGS <<< "${MKOSI_ARGS:-}"

command -v "$MKOSI" >/dev/null 2>&1 || die "mkosi introuvable"
command -v qemu-img >/dev/null 2>&1 || die "qemu-img introuvable"

# ------------------------------------------------------------------ 1. paquets

if [ "${OSMOSE_SKIP_DEB:-0}" = "1" ]; then
    log "paquets : réutilisation de dist/ (OSMOSE_SKIP_DEB=1)"
else
    "$ROOT/packaging/build-deb.sh" "$ARCH"
fi

PKG_DIR="$DIST/pkgs-$ARCH"
rm -rf "$PKG_DIR"
mkdir -p "$PKG_DIR"
shopt -s nullglob
debs=("$DIST"/osmose_*_"$ARCH".deb "$DIST"/osmose-base_*_all.deb)
shopt -u nullglob
[ ${#debs[@]} -eq 2 ] || die "paquets attendus dans dist/ : osmose_*_$ARCH.deb et osmose-base_*_all.deb"
cp "${debs[@]}" "$PKG_DIR/"
log "paquets locaux pour mkosi : ${PKG_DIR#"$ROOT"/}"

# ------------------------------------------------------------------ 2. émulation (arm64 sur x86-64)

ensure_binfmt_aarch64() {
    local host
    host=$(uname -m)
    [ "$host" = aarch64 ] && return 0
    local bm=/proc/sys/fs/binfmt_misc
    if [ ! -e "$bm/register" ]; then
        log "montage de binfmt_misc"
        mount -t binfmt_misc binfmt_misc "$bm" || die "impossible de monter binfmt_misc"
    fi
    if [ -e "$bm/qemu-aarch64" ] && grep -q '^enabled' "$bm/qemu-aarch64"; then
        return 0
    fi
    local conf
    for conf in /usr/lib/binfmt.d/qemu-aarch64.conf /usr/lib/binfmt.d/qemu-aarch64-static.conf; do
        [ -r "$conf" ] || continue
        log "enregistrement de qemu-aarch64 ($conf)"
        # Fichier au format binfmt.d (une ligne d'enregistrement, éventuels commentaires).
        grep -v '^[#;]' "$conf" | grep -m1 ':qemu-aarch64' > "$bm/register" ||
            die "échec de l'enregistrement binfmt de qemu-aarch64"
        return 0
    done
    die "qemu-user-static (qemu-aarch64) introuvable : apt-get install qemu-user-static"
}

if [ "$ARCH" = arm64 ]; then
    ensure_binfmt_aarch64
fi

# ------------------------------------------------------------------ 3. image

OUT_DIR="$IMAGE_DIR/mkosi.output"
MANIFEST_SRC="$OUT_DIR/osmose-vps-$MKOSI_ARCH.manifest"
SOURCES_SRC="$OUT_DIR/osmose-vps-$MKOSI_ARCH.sources.tsv"
MANIFEST="$DIST/osmose-vps-$ARCH.manifest.json"
SOURCES="$DIST/osmose-vps-$ARCH.sources.tsv"
# Listes d'une construction précédente : jamais reprises avec une nouvelle image.
rm -f "$MANIFEST" "$SOURCES" "$MANIFEST_SRC" "$SOURCES_SRC"

log "construction de l'image ($MKOSI_ARCH) avec mkosi"
start=$(date +%s)
mkosi_cmd=("$MKOSI" -C "$IMAGE_DIR" --architecture="$MKOSI_ARCH" --force)
if [ ${#EXTRA_MKOSI_ARGS[@]} -gt 0 ]; then
    mkosi_cmd+=("${EXTRA_MKOSI_ARGS[@]}")
fi
mkosi_cmd+=(build)
"${mkosi_cmd[@]}"
log "mkosi terminé en $(( $(date +%s) - start )) s"

RAW_SRC="$OUT_DIR/osmose-vps-$MKOSI_ARCH.raw"
[ -f "$RAW_SRC" ] || die "image introuvable : $RAW_SRC"
[ -s "$MANIFEST_SRC" ] || die "manifeste de mkosi absent ou vide : $MANIFEST_SRC (ManifestFormat=json)"
[ -s "$SOURCES_SRC" ] || die "liste des paquets sources absente ou vide : $SOURCES_SRC (image/mkosi.postinst.chroot)"

RAW="$DIST/osmose-vps-$ARCH.raw"
QCOW="$DIST/osmose-vps-$ARCH.qcow2"
rm -f "$RAW" "$QCOW"
# Copie creuse (l'image brute contient surtout des zéros).
cp --sparse=always "$RAW_SRC" "$RAW"
cp "$MANIFEST_SRC" "$MANIFEST"
cp "$SOURCES_SRC" "$SOURCES"

log "conversion en qcow2 compressé"
qemu-img convert -c -O qcow2 "$RAW" "$QCOW"

human() { numfmt --to=iec-i --suffix=o "$1" 2>/dev/null || echo "$1 o"; }
raw_size=$(stat -c %s "$RAW")
raw_used=$(( $(stat -c %b "$RAW") * $(stat -c %B "$RAW") ))
qcow_size=$(stat -c %s "$QCOW")
(cd "$DIST" && sha256sum "osmose-vps-$ARCH.qcow2" > "osmose-vps-$ARCH.qcow2.sha256")

cat <<EOF

Image Osmose ($ARCH) :
  $RAW
      taille virtuelle : $(human "$raw_size")   occupée : $(human "$raw_used")
  $QCOW
      taille : $(human "$qcow_size")
EOF
