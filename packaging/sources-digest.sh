#!/usr/bin/env bash
# Empreinte (SHA-256) des sources Rust dont sont issus les binaires d'Osmose : Cargo.toml,
# Cargo.lock, rust-toolchain*, .cargo/ et crates/ (chemins et contenus, ordre fixe).
# packaging/build-deb.sh l'écrit dans le champ « Osmose-Sources » du paquet osmose ;
# scripts/test-static.sh la recalcule pour signaler un paquet construit avec d'anciennes sources.
#
# Usage : packaging/sources-digest.sh   (affiche « sha256:<64 caractères hexadécimaux> »)
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"
inputs=()
for p in Cargo.toml Cargo.lock rust-toolchain rust-toolchain.toml .cargo crates; do
    [ -e "$p" ] && inputs+=("$p")
done
[ ${#inputs[@]} -gt 0 ] || { echo "sources-digest : aucune source Rust dans $ROOT" >&2; exit 1; }
digest=$(find "${inputs[@]}" \( -name target -o -name '__pycache__' \) -prune -o -type f \
    ! -name '*~' ! -name '*.orig' ! -name '*.rej' -print0 |
    LC_ALL=C sort -z | xargs -0 sha256sum -- | sha256sum | cut -c1-64)
[[ $digest =~ ^[0-9a-f]{64}$ ]] || { echo "sources-digest : empreinte invalide" >&2; exit 1; }
printf 'sha256:%s\n' "$digest"
