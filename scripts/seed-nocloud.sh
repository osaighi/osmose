#!/usr/bin/env bash
# Crée un disque d'amorçage cloud-init NoCloud (étiquette « cidata ») pour tester
# l'image Osmose hors d'un hébergeur.
#
# Usage : scripts/seed-nocloud.sh <dossier_sortie> <clé_publique_ssh>
#
# Produit dans <dossier_sortie> : meta-data, user-data, network-config et seed.iso.
# La clé publique est validée (une seule ligne, type connu) avant d'être écrite.
set -euo pipefail

die() { printf '[seed] ERREUR : %s\n' "$*" >&2; exit 1; }
usage() { echo "Usage : $0 <dossier_sortie> <clé_publique_ssh>" >&2; exit 2; }

[ $# -eq 2 ] || usage
OUT=$1
PUBKEY_FILE=$2

[ -r "$PUBKEY_FILE" ] || die "clé publique illisible : $PUBKEY_FILE"
[ "$(wc -l < "$PUBKEY_FILE")" -le 1 ] || die "la clé publique doit tenir sur une ligne"
PUBKEY=$(tr -d '\r\n' < "$PUBKEY_FILE")
# Type, base64, commentaire facultatif sans caractères spéciaux YAML problématiques.
re='^(ssh-ed25519|ecdsa-sha2-nistp(256|384|521)|ssh-rsa|sk-ssh-ed25519@openssh\.com|sk-ecdsa-sha2-nistp256@openssh\.com) [A-Za-z0-9+/]+={0,3}( [A-Za-z0-9@._+-]{0,128})?$'
[[ $PUBKEY =~ $re ]] || die "clé publique SSH invalide (format attendu : « ssh-ed25519 AAAA… commentaire »)"

if command -v ssh-keygen >/dev/null 2>&1; then
    ssh-keygen -l -f "$PUBKEY_FILE" >/dev/null 2>&1 || die "ssh-keygen ne reconnaît pas la clé publique"
fi

mkdir -p "$OUT"
INSTANCE_ID="osmose-test-$(date +%s)"

umask 022
cat > "$OUT/meta-data" <<EOF
instance-id: $INSTANCE_ID
local-hostname: osmose-test
EOF

# La clé est entre guillemets simples YAML : l'expression régulière ci-dessus
# exclut l'apostrophe, donc aucun échappement n'est nécessaire.
cat > "$OUT/user-data" <<EOF
#cloud-config
users:
  - default
ssh_authorized_keys:
  - '$PUBKEY'
EOF

cat > "$OUT/network-config" <<'EOF'
version: 2
ethernets:
  primary:
    match:
      name: "e*"
    dhcp4: true
    dhcp6: false
EOF

ISO="$OUT/seed.iso"
rm -f "$ISO"
if command -v genisoimage >/dev/null 2>&1; then
    genisoimage -quiet -output "$ISO" -volid cidata -joliet -rock \
        "$OUT/user-data" "$OUT/meta-data" "$OUT/network-config"
elif command -v xorriso >/dev/null 2>&1; then
    xorriso -report_about SORRY -as mkisofs -quiet -output "$ISO" -volid cidata -joliet -rock \
        "$OUT/user-data" "$OUT/meta-data" "$OUT/network-config"
elif command -v cloud-localds >/dev/null 2>&1; then
    cloud-localds --network-config="$OUT/network-config" "$ISO" "$OUT/user-data" "$OUT/meta-data"
else
    die "xorriso, genisoimage ou cloud-localds requis"
fi

echo "$ISO"
