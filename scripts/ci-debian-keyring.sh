#!/usr/bin/env bash
# Trousseau de l'archive Debian (clés de trixie) pour la CI : jobs « image » (mkosi) et
# « release-sources » (sources Debian publiées avec les images) de .github/workflows/build.yml.
#
# Usage : scripts/ci-debian-keyring.sh
#
# Le paquet debian-archive-keyring d'Ubuntu 24.04 (2023.4) n'a pas les clés de Debian 13 :
# l'archive de trixie n'y est vérifiable que tant qu'elle est aussi signée par la clé de
# bookworm. Le trousseau de trixie (empreinte épinglée ici, seul épinglage) le complète dans
# /usr/share/keyrings ; s'il a disparu du dépôt (nouvelle version), celui de l'exécuteur est
# conservé, avec un avertissement.
#
# Variables d'environnement :
#   KEYRING_URL, KEYRING_SHA256   paquet du trousseau et son empreinte (défauts ci-dessous)
#   RUNNER_TEMP                   dossier temporaire de l'exécuteur GitHub (sinon mktemp -d)
# Droits root nécessaires pour installer le trousseau : sudo est utilisé hors root.
set -euo pipefail

die() { printf '[ci-debian-keyring] ERREUR : %s\n' "$*" >&2; exit 1; }

KEYRING_URL=${KEYRING_URL:-https://deb.debian.org/debian/pool/main/d/debian-archive-keyring/debian-archive-keyring_2025.1_all.deb}
KEYRING_SHA256=${KEYRING_SHA256:-9ea7778e443144ca490668737a8ab22dd3e748bb99e805e22ec055abeb3c7fac}
KEYRINGS=/usr/share/keyrings

[[ $KEYRING_SHA256 =~ ^[0-9a-f]{64}$ ]] || die "KEYRING_SHA256 invalide : $KEYRING_SHA256"
for tool in curl sha256sum dpkg-deb gpg; do
    command -v "$tool" >/dev/null 2>&1 || die "outil manquant : $tool"
done

if [ -n "${RUNNER_TEMP:-}" ]; then
    tmp=$RUNNER_TEMP/debian-keyring
    rm -rf "$tmp" && mkdir -p "$tmp"
else
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
fi
SUDO=()
[ "$(id -u)" = 0 ] || SUDO=(sudo)

if curl -fsSL --retry 3 -o "$tmp/keyring.deb" "$KEYRING_URL"; then
    echo "$KEYRING_SHA256  $tmp/keyring.deb" | sha256sum -c -
    dpkg-deb -x "$tmp/keyring.deb" "$tmp/x"
    "${SUDO[@]}" install -m 0644 "$tmp"/x/usr/share/keyrings/debian-archive-*.gpg "$KEYRINGS/"
else
    echo "::warning::Trousseau Debian ${KEYRING_URL##*/} introuvable : trousseau de l'exécuteur conservé (mettre à jour KEYRING_URL et KEYRING_SHA256 dans scripts/ci-debian-keyring.sh)."
fi
if ! gpg --show-keys "$KEYRINGS/debian-archive-keyring.gpg" | grep -q '13/trixie'; then
    echo "::warning::Le trousseau Debian de l'exécuteur n'a pas les clés de trixie."
fi
