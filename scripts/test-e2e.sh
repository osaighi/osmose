#!/usr/bin/env bash
# Commandes distantes volontairement entre apostrophes (développées dans l'invité) :
# shellcheck disable=SC2016,SC2029
# Tests de bout en bout de l'image Osmose dans QEMU.
#
# Usage : scripts/test-e2e.sh <amd64|arm64> [--quick] [--sections base,remote,desktop,wine,ai]
#
#   --quick      sections base et remote seulement (CI)
#   --sections   liste des sections (défaut : toutes)
#
# Démarre la VM (scripts/run-qemu.sh --detach) si elle ne tourne pas déjà, attend SSH
# (délai large : émulation TCG), puis affiche PASS/FAIL/SKIP pour chaque vérification.
# Code de sortie : 1 si au moins un FAIL, 0 sinon.
#
# Variables : OSMOSE_BOOT_TIMEOUT (s, 1800), OSMOSE_KEEP_VM=1 (ne pas arrêter la VM
# démarrée par le test), OSMOSE_SESSION_TIMEOUT (s, 600) ; budgets (Mio) :
# OSMOSE_RAM_IDLE_MAX (110), OSMOSE_RAM_SESSION_MAX (230), OSMOSE_DISK_MAX (900),
# OSMOSE_QCOW2_MAX (350), OSMOSE_OSMOSED_RSS_MAX (15).
# Mesure du disque après « apt-get update » (état normal d'un VPS en réseau) :
# OSMOSE_APT_PROXY (mandataire HTTPS vu depuis l'invité, ex. http://10.0.2.2:3128) et
# OSMOSE_APT_CAINFO (fichier d'AC de l'hôte copié dans l'invité) si l'accès direct à
# deb.debian.org n'est pas possible ; sans réseau, la vérification est SKIP.
#
# Section wine (réelle) : « osm wine install » dans un terminal (ssh -tt, confirmation
# « o » envoyée par scripts/e2e_pty.py) via le vrai broker et polkit, puis programmes de
# tests/fixtures/windows/ lancés par osmose-winrun (bac à sable) en tant qu'osmose. Le
# réseau de l'invité passe par OSMOSE_APT_PROXY / OSMOSE_APT_CAINFO s'ils sont définis :
# fichier APT et AC ajoutés à l'invité pour la durée de l'installation seulement, puis
# retirés (jamais dans l'image). Délais : OSMOSE_WINE_TIMEOUT (s, 5400) pour
# l'installation, OSMOSE_WINE_RUN_TIMEOUT (s, 1800) par programme.
#
# Root dans l'invité : comme un utilisateur réel, le test définit le premier mot de passe
# (sudo osmose-passwd, la seule commande sudo sans mot de passe) puis utilise
# « sudo -S » avec ce mot de passe (sur l'entrée standard, jamais en argument). Il est
# gardé dans tests/out/vm-<arch>/osmose-password (0600) pour réutiliser une VM.
#
# Mesures : « Mio » partout (free -m, df -BM, taille du qcow2 / 1048576).
set -uo pipefail

usage() { echo "Usage : $0 <amd64|arm64> [--quick] [--sections base,remote,desktop,wine,ai]" >&2; exit 2; }

[ $# -ge 1 ] || usage
ARCH=$1
shift
case "$ARCH" in amd64 | arm64) ;; *) usage ;; esac

ALL_SECTIONS="base,remote,desktop,wine,ai"
SECTIONS=$ALL_SECTIONS
while [ $# -gt 0 ]; do
    case "$1" in
        --quick) SECTIONS="base,remote"; shift ;;
        --sections)
            [ $# -ge 2 ] || usage
            SECTIONS=$2
            shift 2
            ;;
        --sections=*) SECTIONS=${1#--sections=}; shift ;;
        *) usage ;;
    esac
done
IFS=, read -r -a SECTION_LIST <<< "$SECTIONS"
for s in "${SECTION_LIST[@]}"; do
    case ",$ALL_SECTIONS," in *",$s,"*) ;; *) echo "section inconnue : $s" >&2; usage ;; esac
done
want() { case ",$SECTIONS," in *",$1,"*) return 0 ;; esac; return 1; }

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
OUT="$ROOT/tests/out"
VMDIR="$OUT/vm-$ARCH"
KEY="$VMDIR/id_ed25519"
SSH_PORT=${OSMOSE_SSH_PORT:-2222}
RDP_PORT=${OSMOSE_RDP_PORT:-13389}
TUNNEL_PORT=${OSMOSE_TUNNEL_PORT:-13390}
BOOT_TIMEOUT=${OSMOSE_BOOT_TIMEOUT:-1800}
SESSION_TIMEOUT=${OSMOSE_SESSION_TIMEOUT:-600}
RAM_IDLE_MAX=${OSMOSE_RAM_IDLE_MAX:-110}
RAM_SESSION_MAX=${OSMOSE_RAM_SESSION_MAX:-230}
DISK_MAX=${OSMOSE_DISK_MAX:-900}
QCOW2_MAX=${OSMOSE_QCOW2_MAX:-350}
OSMOSED_RSS_MAX=${OSMOSE_OSMOSED_RSS_MAX:-15}
PROBE=(python3 "$ROOT/scripts/rdp_probe.py")
REPORT="$OUT/e2e-$ARCH.txt"
mkdir -p "$OUT"
: > "$REPORT"

N_PASS=0 N_FAIL=0 N_SKIP=0
result() {
    local status=$1 name=$2 detail=${3:-}
    case "$status" in
        PASS) N_PASS=$((N_PASS + 1)) ;;
        FAIL) N_FAIL=$((N_FAIL + 1)) ;;
        SKIP) N_SKIP=$((N_SKIP + 1)) ;;
    esac
    printf '%-4s  %-30s %s\n' "$status" "$name" "$detail" | tee -a "$REPORT"
}
pass() { result PASS "$@"; }
fail() { result FAIL "$@"; }
skip() { result SKIP "$@"; }
info() { printf '      %s\n' "$*" | tee -a "$REPORT"; }
section() { printf '\n== %s ==\n' "$1" | tee -a "$REPORT"; }
check() { # check <nom> <détail> <commande…> : PASS si la commande réussit
    local name=$1 detail=$2
    shift 2
    if "$@"; then pass "$name" "$detail"; else fail "$name" "$detail"; fi
}

SSH_OPTS=(-i "$KEY" -p "$SSH_PORT" -o IdentitiesOnly=yes -o BatchMode=yes -o ConnectTimeout=10
    -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile="$VMDIR/known_hosts"
    -o LogLevel=ERROR -o ServerAliveInterval=15)
# Les commandes distantes sont des chaînes fixes de ce script (aucune donnée externe).
vm() { ssh "${SSH_OPTS[@]}" osmose@127.0.0.1 "$@"; }
# Root dans l'invité : mot de passe de l'utilisateur (défini dans la section base) en
# première ligne de l'entrée standard de sudo -S. vmsudo_in transmet en plus <données>
# à la commande (sudo ne lit qu'une ligne).
PW=
vmsudo() { printf '%s\n' "$PW" | vm "sudo -S -p '' $1"; }
vmsudo_in() { printf '%s\n%s\n' "$PW" "$2" | vm "sudo -S -p '' $1"; }

# ------------------------------------------------------------------ VM

STARTED_VM=0
BG_PIDS=()
XVFB_PID=
# Accès réseau de test ajouté à l'invité (section wine) : retiré dès que possible, et ici
# en dernier recours (interruption, échec).
GUEST_NET_FILES="/etc/apt/apt.conf.d/99osmose-e2e-proxy /etc/osmose-e2e"
GUEST_NET_SET=0
guest_net_remove() {
    [ "$GUEST_NET_SET" = 1 ] || return 0
    if vmsudo "rm -rf $GUEST_NET_FILES" 2>/dev/null; then
        GUEST_NET_SET=0
        return 0
    fi
    return 1
}
cleanup() {
    local pid
    guest_net_remove || echo "AVERTISSEMENT : mandataire de test encore configuré dans l'invité ($GUEST_NET_FILES)" >&2
    for pid in "${BG_PIDS[@]}"; do
        kill "$pid" 2>/dev/null || true
    done
    [ -n "$XVFB_PID" ] && kill "$XVFB_PID" 2>/dev/null
    if [ "$STARTED_VM" = 1 ] && [ "${OSMOSE_KEEP_VM:-0}" != 1 ]; then
        "$ROOT/scripts/run-qemu.sh" "$ARCH" --stop >/dev/null 2>&1 || true
    fi
}
trap cleanup EXIT
trap 'exit 130' INT TERM

vm_alive() {
    local pid
    pid=$(cat "$VMDIR/qemu.pid" 2>/dev/null) || return 1
    [[ $pid =~ ^[0-9]+$ ]] && kill -0 "$pid" 2>/dev/null
}

echo "Osmose e2e ($ARCH) : sections $SECTIONS" | tee -a "$REPORT"
if vm_alive; then
    echo "VM déjà démarrée : réutilisation" | tee -a "$REPORT"
else
    "$ROOT/scripts/run-qemu.sh" "$ARCH" --detach || { fail vm.start "échec de run-qemu.sh"; exit 1; }
    STARTED_VM=1
fi

section base
t0=$(date +%s)
ssh_ok=0
while :; do
    if vm true 2>/dev/null; then ssh_ok=1; break; fi
    vm_alive || break
    [ $(($(date +%s) - t0)) -ge "$BOOT_TIMEOUT" ] && break
    sleep 10
done
if [ "$ssh_ok" = 1 ]; then
    pass boot.ssh "SSH (clé) disponible après $(($(date +%s) - t0)) s"
else
    fail boot.ssh "SSH indisponible après $(($(date +%s) - t0)) s"
    info "fin de la console série :"
    tail -n 40 "$OUT/serial-$ARCH.log" 2>/dev/null | sed 's/^/      | /' | tee -a "$REPORT"
    echo
    echo "Résultat : $N_PASS PASS, $N_FAIL FAIL, $N_SKIP SKIP"
    exit 1
fi

# ------------------------------------------------------------------ base

state=$(timeout 900 ssh "${SSH_OPTS[@]}" osmose@127.0.0.1 'systemctl is-system-running --wait' 2>/dev/null)
if [ "$state" = running ]; then
    pass systemd.running "is-system-running : running, aucune unité en échec"
else
    fail systemd.running "is-system-running : ${state:-?}"
    vm 'systemctl --failed --no-legend --plain' 2>/dev/null | sed 's/^/      | /' | tee -a "$REPORT"
fi

# Base matérielle de udev compilée dans l'image (/usr) : rien à recompiler au premier
# démarrage, aucune copie dans /etc qui masquerait les mises à jour.
hw=$(vm 'test -s /usr/lib/udev/hwdb.bin && echo usr; test -e /etc/udev/hwdb.bin && echo etc; systemctl show -P ConditionResult systemd-hwdb-update.service' 2>/dev/null | tr '\n' ' ')
if [ "$hw" = "usr no " ]; then
    pass udev.hwdb "/usr/lib/udev/hwdb.bin fourni par l'image, systemd-hwdb-update non exécuté"
else
    fail udev.hwdb "attendu « usr no », obtenu « ${hw:-?} » (usr/etc : fichiers présents ; ConditionResult du service)"
fi

ci=$(timeout 600 ssh "${SSH_OPTS[@]}" osmose@127.0.0.1 'cloud-init status --wait 2>/dev/null | tail -n 1' 2>/dev/null)
case "$ci" in
    *done*) pass cloud-init "$ci" ;;
    *) fail cloud-init "${ci:-pas de réponse}"; vm 'cloud-init status --long' 2>/dev/null | sed 's/^/      | /' | tee -a "$REPORT" ;;
esac

fb=$(vm 'systemctl is-active osmose-firstboot.service' 2>/dev/null)
if [ "$fb" = active ]; then
    pass firstboot.service "osmose-firstboot : active"
else
    fail firstboot.service "osmose-firstboot : ${fb:-?}"
    vm 'journalctl -b -u osmose-firstboot --no-pager -n 30' 2>/dev/null | sed 's/^/      | /' | tee -a "$REPORT"
fi
if grep -q 'osm remote add-device' "$OUT/serial-$ARCH.log" 2>/dev/null; then
    pass firstboot.banner "bannière affichée sur la console série"
else
    fail firstboot.banner "bannière absente de tests/out/serial-$ARCH.log"
fi
# Empreintes de la bannière (lignes « firstboot[pid]:   SSH ED25519 : … » de la console) =
# clés d'hôte réellement servies, créées par cloud-init avant osmose-firstboot. Le
# certificat de xrdp (lisible par root seulement) est comparé plus bas, une fois sudo possible.
banner_fp() { # banner_fp <libellé> : valeur dans la dernière bannière de la console série
    tr -d '\r' < "$OUT/serial-$ARCH.log" 2>/dev/null | sed -n "s/.*$1 : //p" | tail -n 1
}
fp_ed=$(banner_fp 'SSH ED25519')
fp_ec=$(banner_fp 'SSH ECDSA  ')
fp_rdp=$(banner_fp 'Certificat RDP (SHA-256)')
served_ed=$(ssh-keygen -l -E sha256 -f "$VMDIR/known_hosts" 2>/dev/null | awk '$NF == "(ED25519)" { print $2; exit }')
guest_ec=$(vm 'ssh-keygen -l -E sha256 -f /etc/ssh/ssh_host_ecdsa_key.pub' 2>/dev/null | awk '{ print $2 }')
if [[ $fp_ed == SHA256:* ]] && [ "$fp_ed" = "$served_ed" ] && [[ $fp_ec == SHA256:* ]] && [ "$fp_ec" = "$guest_ec" ]; then
    pass firstboot.ssh-fingerprints "bannière : ED25519 ${fp_ed:7:12}… (clé servie à SSH), ECDSA ${fp_ec:7:12}…"
else
    fail firstboot.ssh-fingerprints "bannière : ED25519 ${fp_ed:-?} ECDSA ${fp_ec:-?} ; réelles : ${served_ed:-?} ${guest_ec:-?}"
fi

host_id=$(vm 'cat /var/lib/osmose/agent-host-id' 2>/dev/null)
host_id_mode=$(vm 'stat -c %a /var/lib/osmose/agent-host-id' 2>/dev/null)
if [[ $host_id =~ ^urn:uuid:[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$ ]] && [ "$host_id_mode" = 644 ]; then
    pass agent-host-id "urn:uuid v4, mode 0644"
else
    fail agent-host-id "contenu ou mode invalide (mode ${host_id_mode:-?})"
fi
prev_id_file="$VMDIR/previous-agent-host-id"
if [ -n "$host_id" ] && [ -f "$prev_id_file" ] && [ "$STARTED_VM" = 1 ]; then
    if [ "$(cat "$prev_id_file")" = "$host_id" ]; then
        fail agent-host-id.unique "identique à celui de l'instance précédente"
    else
        pass agent-host-id.unique "différent de celui de l'instance précédente"
    fi
fi
[ -n "$host_id" ] && printf '%s\n' "$host_id" > "$prev_id_file"

# Fichiers propres à une machine : absents de l'image construite.
RAW="$ROOT/dist/osmose-vps-$ARCH.raw"
image_has() { # image_has <chemin> : vrai si le fichier existe dans la racine de l'image brute
    debugfs -R "stat $1" "$RAW?offset=$ROOT_OFFSET" 2>/dev/null | grep -q '^Inode:'
}
if [ -f "$RAW" ] && command -v debugfs >/dev/null && command -v sfdisk >/dev/null; then
    ROOT_OFFSET=$(sfdisk -J "$RAW" 2>/dev/null | python3 -c '
import json, sys
t = json.load(sys.stdin)["partitiontable"]
for p in t["partitions"]:
    if p.get("name") == "root":
        print(p["start"] * t.get("sectorsize", 512))
        break')
    if [ -z "$ROOT_OFFSET" ]; then
        fail image.not-baked "partition « root » introuvable dans $RAW"
    elif ! image_has /etc/os-release; then
        fail image.not-baked "lecture de la partition racine impossible (debugfs)"
    else
        baked=()
        for f in /var/lib/osmose/agent-host-id /var/lib/osmose/wireguard /etc/wireguard/wg0.conf \
            /etc/ssh/ssh_host_ed25519_key /etc/ssh/ssh_host_rsa_key /etc/xrdp/key.pem /etc/xrdp/rsakeys.ini \
            /var/lib/systemd/random-seed /var/lib/systemd/credential.secret /var/lib/cloud/instance; do
            image_has "$f" && baked+=("$f")
        done
        if [ ${#baked[@]} -eq 0 ]; then
            pass image.not-baked "agent-host-id, clés SSH/WireGuard/xrdp absents de l'image"
        else
            fail image.not-baked "présents dans l'image : ${baked[*]}"
        fi
    fi
else
    skip image.not-baked "dist/osmose-vps-$ARCH.raw ou debugfs absent"
fi

# sudo : jamais sans mot de passe pour le compte du bureau (sessions RDP, Wine).
sudo_rc=$(vm 'sudo -n true >/dev/null 2>&1; echo $?' 2>/dev/null)
if [ "$sudo_rc" = 1 ] && vm 'test ! -e /etc/sudoers.d/90-cloud-init-users' 2>/dev/null; then
    pass sudo.password-required "sudo -n true refusé ; aucune règle sudo de cloud-init"
else
    fail sudo.password-required "sudo sans mot de passe possible (code ${sudo_rc:-?}) ou /etc/sudoers.d/90-cloud-init-users présent"
fi

# Premier mot de passe (bureau et sudo) : sudo osmose-passwd, une seule fois.
PW_FILE="$VMDIR/osmose-password"
new_pw=$(head -c 24 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | head -c 20)
init_out=$(printf '%s\n%s\n' "$new_pw" "$new_pw" | vm 'sudo -n /usr/sbin/osmose-passwd 2>&1' 2>/dev/null)
init_rc=$?
if [ "$init_rc" = 0 ]; then
    PW=$new_pw
    (umask 077; printf '%s\n' "$PW" > "$PW_FILE")
    pass sudo.initial-password "sudo osmose-passwd : premier mot de passe défini"
elif [ "$STARTED_VM" = 0 ] && [ -s "$PW_FILE" ] && [[ $init_out == *"déjà un mot de passe"* ]]; then
    PW=$(head -n 1 "$PW_FILE")
    info "VM réutilisée : mot de passe défini par une exécution précédente"
else
    fail sudo.initial-password "code $init_rc : $(printf '%s' "$init_out" | head -n 1 | cut -c1-100)"
fi
unset new_pw
again_out=$(printf 'Autre-Essai-123\nAutre-Essai-123\n' | vm 'sudo -n /usr/sbin/osmose-passwd 2>&1' 2>/dev/null)
again_rc=$?
if [ "$again_rc" != 0 ] && [[ $again_out == *"déjà un mot de passe"* ]]; then
    pass sudo.initial-password-once "osmose-passwd refuse de remplacer un mot de passe existant"
else
    fail sudo.initial-password-once "code $again_rc : $(printf '%s' "$again_out" | head -n 1 | cut -c1-100)"
fi
if [ -n "$PW" ] && [ "$(vmsudo 'id -u' 2>/dev/null)" = 0 ]; then
    nopasswd=$(vmsudo "grep -rhE '^[^#]*NOPASSWD' /etc/sudoers /etc/sudoers.d" 2>/dev/null)
    if [ "$nopasswd" = '%osmose-admin ALL=(root) NOPASSWD: /usr/sbin/osmose-passwd ""' ]; then
        pass sudo.with-password "sudo avec mot de passe ; seule règle NOPASSWD : osmose-passwd"
    else
        fail sudo.with-password "règles NOPASSWD inattendues : $(printf '%s' "$nopasswd" | tr '\n' ';' | cut -c1-120)"
    fi
else
    fail sudo.with-password "sudo -S avec le mot de passe défini a échoué"
fi

guest_rdp=$(vmsudo 'openssl x509 -noout -fingerprint -sha256 -in /etc/xrdp/cert.pem' 2>/dev/null | sed 's/^.*=//')
if [ -n "$fp_rdp" ] && [ "$fp_rdp" = "$guest_rdp" ]; then
    pass firstboot.rdp-fingerprint "bannière = /etc/xrdp/cert.pem (${fp_rdp:0:23}…)"
else
    fail firstboot.rdp-fingerprint "bannière ${fp_rdp:-absente}, certificat ${guest_rdp:-illisible}"
fi

root_status=$(vmsudo 'passwd -S root' 2>/dev/null | awk '{print $2}')
root_hash=$(vmsudo 'getent shadow root' 2>/dev/null | cut -d: -f2)
if [ "$root_status" = L ] && [[ $root_hash == [\!\*]* ]]; then
    pass root.locked "passwd -S : L"
else
    fail root.locked "passwd -S : ${root_status:-?}"
fi

# sshd : seule la méthode publickey est proposée.
methods=$(ssh -v -p "$SSH_PORT" -o BatchMode=yes -o PubkeyAuthentication=no -o PreferredAuthentications=none \
    -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile="$VMDIR/known_hosts" -o ConnectTimeout=10 \
    osmose@127.0.0.1 true 2>&1 | tr -d '\r' | sed -n 's/.*Authentications that can continue: //p' | head -n 1)
sshd_cfg=$(vmsudo 'sshd -T' 2>/dev/null | grep -E '^(passwordauthentication|kbdinteractiveauthentication|permitrootlogin|authenticationmethods) ' | sort | tr '\n' ' ')
if [ "$methods" = publickey ] &&
    [[ $sshd_cfg == *"passwordauthentication no"* ]] &&
    [[ $sshd_cfg == *"kbdinteractiveauthentication no"* ]] &&
    [[ $sshd_cfg == *"permitrootlogin no"* ]]; then
    pass sshd.no-password "méthodes proposées : $methods"
else
    fail sshd.no-password "méthodes : ${methods:-?} ; sshd -T : $sshd_cfg"
fi

# Racine agrandie à la taille du disque virtuel.
read -r disk_bytes root_bytes < <(vm 'src=$(findmnt -no SOURCE /); d=$(lsblk -dno PKNAME "$src"); echo "$(lsblk -bdno SIZE /dev/$d) $(df -B1 --output=size / | tail -n 1)"' 2>/dev/null)
if [[ ${disk_bytes:-} =~ ^[0-9]+$ ]] && [[ ${root_bytes:-} =~ ^[0-9]+$ ]] &&
    [ "$root_bytes" -ge $((disk_bytes - 700 * 1024 * 1024)) ]; then
    pass root.grown "racine $((root_bytes / 1048576)) Mio sur un disque de $((disk_bytes / 1048576)) Mio"
else
    fail root.grown "racine ${root_bytes:-?} o, disque ${disk_bytes:-?} o"
fi

# Services et pare-feu.
svc_bad=()
for u in nftables ssh xrdp xrdp-sesman systemd-networkd systemd-resolved systemd-timesyncd systemd-journald; do
    [ "$(vm "systemctl is-active $u.service" 2>/dev/null)" = active ] || svc_bad+=("$u")
done
if [ ${#svc_bad[@]} -eq 0 ]; then
    pass services "nftables ssh xrdp xrdp-sesman networkd resolved timesyncd journald actifs"
else
    fail services "inactifs : ${svc_bad[*]}"
fi
nft_tables=$(vmsudo 'nft list tables' 2>/dev/null | tr '\n' ' ')
if [[ $nft_tables == *"table inet osmose "* || $nft_tables == *"table inet osmose" ]] && [[ $nft_tables == *"table inet osmose_ssh"* ]]; then
    pass nftables.tables "$nft_tables"
else
    fail nftables.tables "${nft_tables:-aucune table}"
fi
if vm 'cat /proc/swaps' 2>/dev/null | grep -q '^/dev/zram'; then
    pass zram "swap zram actif"
else
    fail zram "pas de swap zram"
fi
if vm 'test -d /var/log/journal && journalctl --header 2>/dev/null | grep -q "/var/log/journal"' 2>/dev/null; then
    pass journald.persistent "journal dans /var/log/journal"
else
    fail journald.persistent "journal non persistant"
fi
uu=$(vm 'apt-config dump Unattended-Upgrade::Origins-Pattern' 2>/dev/null)
if [[ $uu == *Debian-Security* ]] && [[ $uu != *"label=Debian\""* ]]; then
    pass unattended-upgrades "origines : sécurité Debian uniquement"
else
    fail unattended-upgrades "origines inattendues"
fi

# Fichiers détournés par osmose-base : versions Debian conservées (.distrib) et connues
# de dpkg (pas d'empreinte « newconffile »), sinon une purge laisserait xrdp/nftables
# sans configuration.
distrib_missing=$(vm 'for f in /etc/nftables.conf /etc/xrdp/xrdp.ini /etc/xrdp/sesman.ini /etc/xrdp/startwm.sh /etc/xdg/openbox/rc.xml /etc/xdg/openbox/menu.xml /etc/xdg/tint2/tint2rc; do
    [ "$(dpkg-divert --listpackage "$f")" = osmose-base ] && [ -e "$f.distrib" ] || printf "%s " "$f"
done; dpkg-query -W -f "\${Conffiles}\n" xrdp nftables openbox tint2 | grep " newconffile$" | tr "\n" " "' 2>/dev/null)
if [ -z "$distrib_missing" ] && vm 'true' 2>/dev/null; then
    pass dpkg.diversions "7 fichiers détournés, versions Debian en .distrib"
else
    fail dpkg.diversions "manquants ou inconnus de dpkg : ${distrib_missing:-?}"
fi

# Le port RDP n'est pas joignable hors de wg0 (redirection hôte 13389 -> invité 3389).
if ! probe=$("${PROBE[@]}" x224 127.0.0.1 "$RDP_PORT" --timeout 8 2>&1); then
    pass rdp.not-public "3389 filtré hors de wg0 ($probe)"
else
    fail rdp.not-public "xrdp répond sur l'interface publique : $probe"
fi

# Mémoire et disque (système au repos, sans session).
vm 'sleep 30' 2>/dev/null
ram_idle=$(vm 'free -m | awk "/^Mem:/ {print \$3}"' 2>/dev/null)
if vm 'pgrep -x Xorg >/dev/null' 2>/dev/null; then
    # VM réutilisée après la section desktop : la session RDP précédente tourne encore.
    skip ram.idle "${ram_idle:-?} Mio, mais une session graphique est ouverte (VM réutilisée) : mesure non représentative"
elif [[ $ram_idle =~ ^[0-9]+$ ]] && [ "$ram_idle" -le "$RAM_IDLE_MAX" ]; then
    pass ram.idle "${ram_idle} Mio utilisés (≤ $RAM_IDLE_MAX)"
else
    fail ram.idle "${ram_idle:-?} Mio utilisés (budget $RAM_IDLE_MAX)"
fi
info "processus les plus gourmands (RSS Kio) :"
vm 'ps -eo rss=,comm= --sort=-rss | head -n 10' 2>/dev/null | sed 's/^/      | /' | tee -a "$REPORT"
disk_used=$(vm 'df -BM --output=used / | tail -n 1 | tr -dc 0-9' 2>/dev/null)
if [[ $disk_used =~ ^[0-9]+$ ]] && [ "$disk_used" -le "$DISK_MAX" ]; then
    pass disk.used "${disk_used} Mio utilisés sur / (≤ $DISK_MAX)"
else
    fail disk.used "${disk_used:-?} Mio utilisés sur / (budget $DISK_MAX)"
fi
QCOW="$ROOT/dist/osmose-vps-$ARCH.qcow2"
if [ -f "$QCOW" ]; then
    qcow_mib=$(( $(stat -c %s "$QCOW") / 1048576 ))
    if [ "$qcow_mib" -le "$QCOW2_MAX" ]; then
        pass qcow2.size "${qcow_mib} Mio (≤ $QCOW2_MAX)"
    else
        fail qcow2.size "${qcow_mib} Mio (budget $QCOW2_MAX)"
    fi
else
    skip qcow2.size "$QCOW absent"
fi
info "paquets les plus volumineux (Kio installés) :"
vm "dpkg-query -Wf '\${Installed-Size}\t\${Package}\n' | sort -rn | head -n 15" 2>/dev/null |
    sed 's/^/      | /' | tee -a "$REPORT"

# WireGuard : serveur prêt, ajout d'un appareil par le broker.
wg_port=$(vmsudo 'wg show wg0 listen-port' 2>/dev/null)
wg_addr=$(vm 'ip -4 -o addr show dev wg0' 2>/dev/null)
if [ "$wg_port" = 51820 ] && [[ $wg_addr == *10.77.0.1/24* ]]; then
    pass wireguard.server "wg0 10.77.0.1/24, port 51820"
else
    fail wireguard.server "wg0 : port ${wg_port:-?}, adresse ${wg_addr:-absente}"
fi
# SKIP seulement si osm ou le broker (binaire, activation D-Bus) manque à l'image ;
# toute autre issue (erreur, sortie vide d'un binaire factice, aucun pair) est un FAIL.
if ! vm 'command -v osm' >/dev/null 2>&1; then
    skip wireguard.add-device "osm absent de l'image"
elif ! vm 'test -x /usr/libexec/osmose/osmose-broker && test -f /usr/share/dbus-1/system-services/org.osmose.Broker1.service' 2>/dev/null; then
    skip wireguard.add-device "osmose-broker (binaire ou activation D-Bus) absent de l'image"
else
    # La sortie contient une clé privée : jamais affichée, seulement analysée.
    # osm demande confirmation ([o/N]) avant toute action modifiante : réponse « o ».
    # Nom propre à chaque exécution (une VM réutilisée connaît déjà les précédents).
    dev_name="e2e-$(date +%s)"
    add_out=$(printf 'o\n' | vm "timeout 180 osm remote add-device $dev_name 2>&1" 2>/dev/null)
    add_rc=$?
    peers=$(vmsudo 'wg show wg0 peers' 2>/dev/null | wc -l)
    if [ "$add_rc" = 0 ] && [[ $add_out == *"[Interface]"* ]] && [[ $add_out == *PrivateKey* ]] && [[ ${peers:-0} -ge 1 ]]; then
        pass wireguard.add-device "configuration client générée, $peers pair(s) sur wg0"
    else
        first=$(printf '%s\n' "$add_out" | grep -v -i 'privatekey' | grep -v '^[[:space:]]*$' | head -n 1 | cut -c1-120)
        fail wireguard.add-device "code $add_rc, $peers pair(s) : ${first:-aucune sortie (binaire factice ?)}"
    fi
fi
skip wireguard.tunnel "pas de module WireGuard sur l'hôte de test : RDP testé via un tunnel SSH"

# Disque après « apt-get update » : état normal d'un VPS en réseau (apt-daily.timer,
# APT::Periodic::Update-Package-Lists, et le broker avant toute installation).
apt_opts=""
apt_ok=1
if [ -n "${OSMOSE_APT_PROXY:-}" ]; then
    if [[ $OSMOSE_APT_PROXY =~ ^https?://[A-Za-z0-9.-]+(:[0-9]+)?/?$ ]]; then
        apt_opts="-o Acquire::https::Proxy=$OSMOSE_APT_PROXY"
    else
        fail disk.apt-update "OSMOSE_APT_PROXY invalide (attendu : http://hôte:port)"
        apt_ok=0
    fi
fi
if [ "$apt_ok" = 1 ] && [ -n "${OSMOSE_APT_CAINFO:-}" ]; then
    if [ -f "$OSMOSE_APT_CAINFO" ] && vm 'cat > /tmp/osmose-e2e-ca.crt' < "$OSMOSE_APT_CAINFO" 2>/dev/null; then
        apt_opts="$apt_opts -o Acquire::https::CAInfo=/tmp/osmose-e2e-ca.crt"
    else
        fail disk.apt-update "OSMOSE_APT_CAINFO illisible ou copie impossible"
        apt_ok=0
    fi
fi
if [ "$apt_ok" = 1 ]; then
    # apt_opts ne contient que des caractères validés ci-dessus (URL, chemin fixe).
    # apt-get update réussit même si tous les téléchargements échouent : --error-on=any,
    # et au moins une liste Packages doit être présente ensuite.
    if apt_log=$(vmsudo "env LC_ALL=C timeout 900 apt-get -q update --error-on=any $apt_opts" 2>&1) &&
        [ "$(vm 'ls /var/lib/apt/lists | grep -c _Packages' 2>/dev/null)" -ge 1 ] 2>/dev/null; then
        disk_apt=$(vm 'df -BM --output=used / | tail -n 1 | tr -dc 0-9' 2>/dev/null)
        apt_du=$(vmsudo 'du -sm /var/lib/apt/lists /var/cache/apt' 2>/dev/null | awk '{printf "%s %s Mio ; ", $2, $1}')
        langs=$(vm 'ls /var/lib/apt/lists | grep -c Translation' 2>/dev/null)
        fmts=$(vm 'ls /var/lib/apt/lists | sed -n "s/.*_Packages\(\.[a-z0-9]*\)\{0,1\}$/Packages\1/p" | sort | uniq -c | tr -s " " | tr "\n" ","' 2>/dev/null)
        info "après apt-get update : ${apt_du}listes :${fmts:-?} fichiers Translation : ${langs:-?}"
        if [[ $disk_apt =~ ^[0-9]+$ ]] && [ "$disk_apt" -le "$DISK_MAX" ]; then
            pass disk.apt-update "${disk_apt} Mio utilisés sur / après apt-get update (≤ $DISK_MAX)"
        else
            fail disk.apt-update "${disk_apt:-?} Mio utilisés sur / après apt-get update (budget $DISK_MAX)"
        fi
    else
        skip disk.apt-update "apt-get update impossible (réseau ? OSMOSE_APT_PROXY) : $(printf '%s\n' "$apt_log" | grep -E '^(Err|E|W):' | head -n 1 | cut -c1-100)"
    fi
fi

# ------------------------------------------------------------------ remote

TUNNEL_PID=
start_tunnel() {
    [ -n "$TUNNEL_PID" ] && kill -0 "$TUNNEL_PID" 2>/dev/null && return 0
    ssh "${SSH_OPTS[@]}" -N -o ExitOnForwardFailure=yes \
        -L "127.0.0.1:$TUNNEL_PORT:127.0.0.1:3389" osmose@127.0.0.1 &
    TUNNEL_PID=$!
    BG_PIDS+=("$TUNNEL_PID")
    for _ in $(seq 1 30); do
        python3 -c 'import socket,sys; socket.create_connection(("127.0.0.1", int(sys.argv[1])), 1).close()' \
            "$TUNNEL_PORT" 2>/dev/null && return 0
        kill -0 "$TUNNEL_PID" 2>/dev/null || return 1
        sleep 1
    done
    return 1
}
# Le mot de passe RDP est celui défini par osmose-passwd (section base).
set_test_password() { [ -n "$PW" ]; }
CERT_FP=
rdp_fingerprint() {
    [ -n "$CERT_FP" ] && return 0
    CERT_FP=$(vmsudo 'openssl x509 -in /etc/xrdp/cert.pem -noout -fingerprint -sha256' 2>/dev/null |
        sed 's/.*=//; s/://g' | tr 'A-F' 'a-f')
    [[ $CERT_FP =~ ^[0-9a-f]{64}$ ]]
}
xfreerdp_common() {
    printf '%s\n' /v:127.0.0.1:"$TUNNEL_PORT" /u:osmose /sec:tls "/cert:fingerprint:sha256:$CERT_FP" /log-level:ERROR
}

if want remote || want desktop; then
    section remote
    if ! start_tunnel; then
        fail rdp.tunnel "tunnel SSH vers 127.0.0.1:3389 impossible"
    else
        pass rdp.tunnel "tunnel SSH 127.0.0.1:$TUNNEL_PORT -> invité 127.0.0.1:3389"
        probe=$("${PROBE[@]}" x224 127.0.0.1 "$TUNNEL_PORT" 2>&1)
        check rdp.x224 "$probe" test "$probe" = "selected=1"
        probe=$("${PROBE[@]}" x224 127.0.0.1 "$TUNNEL_PORT" --protocols 0 2>&1)
        check rdp.no-legacy-security "sécurité RDP historique refusée ($probe)" test "${probe%%=*}" = failure
        tls13=$("${PROBE[@]}" tls 127.0.0.1 "$TUNNEL_PORT" --min 1.3 --max 1.3 2>&1)
        if [[ $tls13 == version=TLSv1.3* ]] && [[ $tls13 == *key=ecdsa-prime256v1* ]]; then
            pass rdp.tls13 "${tls13% sha256=*}"
        else
            fail rdp.tls13 "$tls13"
        fi
        if ! tls12=$("${PROBE[@]}" tls 127.0.0.1 "$TUNNEL_PORT" --min 1.2 --max 1.2 2>&1); then
            pass rdp.tls12-refused "TLS 1.2 refusé ($tls12)"
        else
            fail rdp.tls12-refused "TLS 1.2 accepté : $tls12"
        fi
        if rdp_fingerprint && [[ $tls13 == *"sha256=$CERT_FP"* ]]; then
            pass rdp.certificate "certificat servi = /etc/xrdp/cert.pem (sha256 ${CERT_FP:0:16}…)"
        else
            fail rdp.certificate "empreinte inattendue (cert.pem ${CERT_FP:-illisible})"
        fi

        if ! command -v xfreerdp3 >/dev/null; then
            skip rdp.auth-only "xfreerdp3 absent"
        elif ! set_test_password; then
            fail rdp.auth-only "impossible de définir le mot de passe de test"
        else
            mapfile -t common < <(xfreerdp_common)
            if printf '%s\n' "$PW" | timeout 120 xfreerdp3 "${common[@]}" /from-stdin:force +auth-only >/dev/null 2>&1; then
                pass rdp.auth-only "xfreerdp3 +auth-only (TLS, empreinte épinglée ; sans NLA, PAM n'est vérifié qu'à l'ouverture de session : voir desktop)"
            else
                fail rdp.auth-only "xfreerdp3 +auth-only a échoué"
            fi
        fi
    fi
fi

# ------------------------------------------------------------------ desktop

if want desktop; then
    section desktop
    if ! command -v xfreerdp3 >/dev/null || ! command -v Xvfb >/dev/null; then
        skip desktop.session "xfreerdp3 ou Xvfb absent"
    elif [ -z "$PW" ] || [ -z "$TUNNEL_PID" ] || ! rdp_fingerprint; then
        fail desktop.session "prérequis RDP (tunnel, mot de passe, certificat) non satisfaits"
    else
        disp=77
        while [ -e "/tmp/.X11-unix/X$disp" ] || [ -e "/tmp/.X$disp-lock" ]; do disp=$((disp + 1)); done
        Xvfb ":$disp" -screen 0 1280x800x24 -nolisten tcp >/dev/null 2>&1 &
        XVFB_PID=$!
        sleep 2
        : > "$OUT/xfreerdp-$ARCH.log"

        # Refus attendus (vérifiés par PAM et sesman à l'ouverture de session) : mauvais
        # mot de passe, puis utilisateur hors du groupe osmose-remote.
        rdp_try() { # rdp_try <utilisateur> <mot de passe> : tentative de session de 45 s
            local pid
            printf '%s\n' "$2" | DISPLAY=":$disp" xfreerdp3 /v:127.0.0.1:"$TUNNEL_PORT" "/u:$1" /sec:tls \
                "/cert:fingerprint:sha256:$CERT_FP" /log-level:ERROR /from-stdin:force /size:1024x768 \
                >>"$OUT/xfreerdp-$ARCH.log" 2>&1 &
            pid=$!
            BG_PIDS+=("$pid")
            sleep "${OSMOSE_RDP_TRY_SECONDS:-45}"
            kill "$pid" 2>/dev/null
            wait "$pid" 2>/dev/null
        }
        rdp_refused() { # rdp_refused <nom> <utilisateur> <mot de passe> <motif>
            local name=$1 user=$2 pass=$3 why=$4 since log
            since=$(vm 'date +%s' 2>/dev/null)
            rdp_try "$user" "$pass"
            log=$(vmsudo "journalctl --since @$since --no-pager -o cat -u xrdp -u xrdp-sesman" 2>/dev/null)
            if vm "pgrep -u $user -x Xorg >/dev/null" 2>/dev/null; then
                fail "$name" "session ouverte malgré : $why"
            elif ! printf '%s\n' "$log" | grep -q "$user"; then
                fail "$name" "tentative non observée dans le journal de xrdp-sesman"
            else
                pass "$name" "refusé ($why) : $(printf '%s\n' "$log" | grep -i -m1 -E 'fail|denied|not|refus|error' | cut -c1-90)"
            fi
        }
        rdp_refused rdp.bad-password osmose "wrong-$PW" "mauvais mot de passe"
        intruder_pw=$(head -c 24 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | head -c 20)
        if vmsudo 'useradd -m -s /bin/bash e2e-intrus' 2>/dev/null &&
            vmsudo_in 'chpasswd' "e2e-intrus:$intruder_pw" 2>/dev/null; then
            rdp_refused rdp.group-required e2e-intrus "$intruder_pw" "hors du groupe osmose-remote"
        else
            fail rdp.group-required "création de l'utilisateur de test impossible"
        fi
        vmsudo "sh -c 'pkill -u e2e-intrus; sleep 1; userdel -r e2e-intrus'" >/dev/null 2>&1

        mapfile -t common < <(xfreerdp_common)
        printf '%s\n' "$PW" | DISPLAY=":$disp" xfreerdp3 "${common[@]}" /from-stdin:force \
            /size:1280x800 /bpp:24 +clipboard >>"$OUT/xfreerdp-$ARCH.log" 2>&1 &
        RDP_PID=$!
        BG_PIDS+=("$RDP_PID")
        t0=$(date +%s)
        up=0
        while [ $(($(date +%s) - t0)) -lt "$SESSION_TIMEOUT" ]; do
            if vm 'pgrep -u osmose -x openbox >/dev/null && pgrep -u osmose -x tint2 >/dev/null' 2>/dev/null; then
                up=1
                break
            fi
            kill -0 "$RDP_PID" 2>/dev/null || break
            sleep 10
        done
        if [ "$up" = 1 ]; then
            pass desktop.session "session Xorg/openbox/tint2 ouverte en $(($(date +%s) - t0)) s (PAM, groupe osmose-remote)"
            # Laisser le bureau se dessiner et se stabiliser (émulation lente).
            sleep "${OSMOSE_SESSION_SETTLE:-60}"
            shot="$OUT/desktop-$ARCH.png"
            if DISPLAY=":$disp" import -window root "$shot" 2>/dev/null; then
                sd=$(convert "$shot" -colorspace Gray -format '%[fx:standard_deviation]' info: 2>/dev/null)
                if awk -v s="${sd:-0}" 'BEGIN { exit !(s > 0.02) }'; then
                    pass desktop.screenshot "${shot#"$ROOT"/} (écart-type $sd)"
                else
                    fail desktop.screenshot "image uniforme (écart-type ${sd:-?}) : ${shot#"$ROOT"/}"
                fi
                # Aucun compte IA lié : la porte d'accès d'osmose-shell couvre l'écran (fond
                # #eef1f5, ou #16191f en thème sombre) au lieu du fond du bureau (#33475b).
                gate_px=$(convert "$shot" -format '%[hex:p{8,8}]' info: 2>/dev/null | cut -c1-6)
                gate_bg=0
                for c in eef1f5 16191f; do
                    f=$(convert "$shot" -fill black +opaque "#$c" -fill white -opaque "#$c" -format '%[fx:mean]' info: 2>/dev/null)
                    awk -v a="${f:-0}" -v b="$gate_bg" 'BEGIN { exit !(a > b) }' && gate_bg=$f
                done
                desk_bg=$(convert "$shot" -fill black +opaque '#33475b' -fill white -opaque '#33475b' -format '%[fx:mean]' info: 2>/dev/null)
                if [[ ${gate_px,,} == eef1f5 || ${gate_px,,} == 16191f ]] &&
                    awk -v g="$gate_bg" -v d="${desk_bg:-1}" 'BEGIN { exit !(g > 0.3 && d < 0.05) }'; then
                    pass desktop.gate "porte d'accès plein écran (fond ${gate_px,,} sur ${gate_bg}, bureau visible sur ${desk_bg:-?})"
                else
                    fail desktop.gate "porte d'accès non visible (pixel ${gate_px:-?}, fond porte ${gate_bg}, fond bureau ${desk_bg:-?})"
                fi
            else
                fail desktop.screenshot "capture impossible"
            fi
            procs=$(vm 'ps -u osmose -o comm= | sort -u | tr "\n" " "' 2>/dev/null)
            info "processus de la session : $procs"
            if vm 'test -s ~/.config/osmose/desktop.env && test -s ~/.config/tint2/tint2rc && test -s ~/.config/gtk-3.0/settings.ini' 2>/dev/null; then
                pass desktop.apply-desktop "réglages du bureau générés (tint2, GTK, desktop.env)"
            else
                fail desktop.apply-desktop "réglages du bureau absents de ~/.config"
            fi
            shell_pid=$(vm 'pgrep -u osmose -x osmose-shell | head -n 1' 2>/dev/null | tr -dc 0-9)
            shell_args=$(vm "tr '\\0' ' ' < /proc/${shell_pid:-0}/cmdline" 2>/dev/null)
            if [ -n "$shell_pid" ] && [[ $shell_args == *--daemon* ]]; then
                pass desktop.osmose-shell "osmose-shell --daemon en cours d'exécution (pid $shell_pid)"
            else
                fail desktop.osmose-shell "osmose-shell absent de la session"
                vm 'journalctl --user -b --no-pager -n 15 2>/dev/null; journalctl -b --no-pager -n 15 -t osmose-shell 2>/dev/null' 2>/dev/null |
                    sed 's/^/      | /' | tee -a "$REPORT"
            fi
            # Dans la session RDP : même DISPLAY que le serveur Xorg de xrdp, et nom D-Bus
            # org.osmose.Shell1 détenu par ce processus sur le bus de session de l'utilisateur.
            shell_disp=$(vm "tr '\\0' '\\n' < /proc/${shell_pid:-0}/environ | sed -n 's/^DISPLAY=//p'" 2>/dev/null)
            xorg_disp=$(vm 'pgrep -u osmose -a -x Xorg' 2>/dev/null | grep -o ' :[0-9]\+' | head -n 1 | tr -d ' ')
            owner_pid=$(vm 'busctl --user status org.osmose.Shell1 2>/dev/null | sed -n "s/^PID=//p"' 2>/dev/null)
            # DISPLAY=:10.0 (écran 0) pour le serveur Xorg lancé avec :10.
            if [ -n "$shell_pid" ] && [ "$owner_pid" = "$shell_pid" ] && [ -n "$xorg_disp" ] &&
                { [ "$shell_disp" = "$xorg_disp" ] || [ "$shell_disp" = "$xorg_disp.0" ]; } &&
                vm 'busctl --user call org.osmose.Shell1 /org/osmose/Shell1 org.osmose.Shell1 ShowGate' >/dev/null 2>&1; then
                pass desktop.shell-dbus "org.osmose.Shell1 détenu par osmose-shell (pid $shell_pid), DISPLAY=$shell_disp (Xorg de xrdp), ShowGate répond"
            else
                fail desktop.shell-dbus "propriétaire de org.osmose.Shell1 : ${owner_pid:-aucun} ; shell ${shell_pid:-?} DISPLAY=${shell_disp:-?} ; Xorg ${xorg_disp:-?}"
            fi
            # Bibliothèques réellement chargées par osmose-shell (liées et dlopen : X11, xcb,
            # xkbcommon…) : chacune doit venir d'un paquet requis (Depends, récursivement)
            # par le paquet osmose, pas d'un paquet présent par hasard dans l'image.
            libs_out=$(vm "python3 -I - ${shell_pid:-0}" 2>&1 <<'PY'
import os, re, subprocess, sys

pid = sys.argv[1]
libs = set()
with open(f"/proc/{pid}/maps") as maps:
    for line in maps:
        parts = line.split()
        if len(parts) >= 6 and re.search(r"\.so(\.|$)", parts[5]):
            libs.add(os.path.realpath(parts[5]))

def owner(path):
    out = subprocess.run(["dpkg", "-S", path], capture_output=True, text=True).stdout
    return out.split(":")[0].split(",")[0].strip() if out else None

def depends(pkg):
    out = subprocess.run(["dpkg-query", "-W", "-f=${Depends}, ${Pre-Depends}", pkg],
                         capture_output=True, text=True).stdout
    names = set()
    for group in out.split(","):
        for alt in group.split("|"):
            name = alt.strip().split(" ")[0].split(":")[0]
            if name:
                names.add(name)
    return names

installed = set(subprocess.run(["dpkg-query", "-W", "-f=${Package}\n"], capture_output=True, text=True).stdout.split())
provides = {}
for line in subprocess.run(["dpkg-query", "-W", "-f=${Package}\t${Provides}\n"], capture_output=True, text=True).stdout.splitlines():
    pkg, _, prov = line.partition("\t")
    for p in prov.split(","):
        p = p.strip().split(" ")[0]
        if p:
            provides.setdefault(p, set()).add(pkg)
closure, todo = set(), ["osmose"]
while todo:
    p = todo.pop()
    for q in {p} | provides.get(p, set()):
        if q in installed and q not in closure:
            closure.add(q)
            todo.extend(depends(q))
pkgs, missing = {}, []
for lib in sorted(libs):
    o = owner(lib)
    if o is None:
        missing.append(lib + " (aucun paquet)")
        continue
    pkgs.setdefault(o, []).append(os.path.basename(lib))
    if o not in closure:
        missing.append(f"{os.path.basename(lib)} ({o})")
print(f"{len(libs)} bibliothèques, paquets : " + " ".join(sorted(pkgs)))
for m in missing:
    print("HORS-DEPENDS " + m)
sys.exit(1 if missing or not libs else 0)
PY
)
            libs_rc=$?
            if [ -n "$shell_pid" ] && [ "$libs_rc" = 0 ]; then
                pass desktop.shell-libs "$(printf '%s\n' "$libs_out" | head -n 1 | cut -c1-200)"
            else
                fail desktop.shell-libs "$(printf '%s\n' "$libs_out" | grep -m3 -E 'HORS-DEPENDS|Error|No such' | tr '\n' ';' | cut -c1-200)"
            fi
            printf '%s\n' "$libs_out" | sed 's/^/      | /' >> "$REPORT"
            osmosed_rss=$(vm 'ps -C osmosed -o rss= | head -n 1' 2>/dev/null | tr -dc 0-9)
            if [ -n "$osmosed_rss" ]; then
                if [ $((osmosed_rss / 1024)) -le "$OSMOSED_RSS_MAX" ]; then
                    pass osmosed.rss "$((osmosed_rss / 1024)) Mio (≤ $OSMOSED_RSS_MAX)"
                else
                    fail osmosed.rss "$((osmosed_rss / 1024)) Mio (budget $OSMOSED_RSS_MAX)"
                fi
            else
                skip osmosed.rss "osmosed non lancé dans la session"
            fi
            ram_session=$(vm 'free -m | awk "/^Mem:/ {print \$3}"' 2>/dev/null)
            if [[ $ram_session =~ ^[0-9]+$ ]] && [ "$ram_session" -le "$RAM_SESSION_MAX" ]; then
                pass ram.session "${ram_session} Mio utilisés avec la session (≤ $RAM_SESSION_MAX)"
            else
                fail ram.session "${ram_session:-?} Mio utilisés avec la session (budget $RAM_SESSION_MAX)"
            fi
            info "processus les plus gourmands (RSS Kio) :"
            vm 'ps -eo rss=,comm= --sort=-rss | head -n 12' 2>/dev/null | sed 's/^/      | /' | tee -a "$REPORT"
        else
            fail desktop.session "pas de session graphique après $(($(date +%s) - t0)) s (voir tests/out/xfreerdp-$ARCH.log)"
            vmsudo 'journalctl -b --no-pager -n 40 -u xrdp -u xrdp-sesman' 2>/dev/null | sed 's/^/      | /' | tee -a "$REPORT"
        fi
        kill "$RDP_PID" 2>/dev/null
    fi
fi

# ------------------------------------------------------------------ ai

if want ai; then
    section ai
    missing=()
    for b in /usr/bin/osmosed /usr/bin/osm /usr/bin/osmose-shell /usr/bin/osmose-mcp /usr/libexec/osmose/osmose-broker; do
        vm "test -x $b" 2>/dev/null || missing+=("$b")
    done
    if [ ${#missing[@]} -eq 0 ]; then
        pass ai.binaries "osmosed, osm, osmose-shell, osmose-mcp, osmose-broker installés"
    else
        fail ai.binaries "absents : ${missing[*]}"
    fi
    # osmosed répond sur le bus de session de l'utilisateur (celui de la session RDP, lancé
    # par osmose-session ; sinon activation D-Bus) : aucun compte lié dans une image neuve.
    ls_json=$(vm 'busctl --user --json=short call org.osmose.Assistant1 /org/osmose/Assistant1 org.osmose.Assistant1 LinkStatus' 2>&1)
    ls_rc=$?
    asst_pid=$(vm 'busctl --user status org.osmose.Assistant1 2>/dev/null | sed -n "s/^PID=//p"' 2>/dev/null | tr -dc 0-9)
    asst_comm=$(vm "cat /proc/${asst_pid:-0}/comm" 2>/dev/null)
    ls_parsed=$(printf '%s' "$ls_json" | python3 -I -c '
import json, sys
st = json.loads(json.load(sys.stdin)["data"][0])
print("linked=%s provider=%s" % (str(st["linked"]).lower(), st.get("provider")))' 2>/dev/null)
    if [ "$ls_rc" = 0 ] && [ "$asst_comm" = osmosed ] && [[ $ls_parsed == linked=false* ]]; then
        pass ai.link-status "LinkStatus sur org.osmose.Assistant1 (osmosed, pid $asst_pid) : $ls_parsed"
    else
        fail ai.link-status "code $ls_rc, propriétaire ${asst_comm:-?} : $(printf '%s' "${ls_parsed:-$ls_json}" | head -n 1 | cut -c1-120)"
    fi
    st_out=$(vm 'osm status' 2>&1)
    st_rc=$?
    if [ "$st_rc" = 0 ] && [[ $st_out == *"Aucun compte IA n'est lié."* ]] && [[ $st_out == *"osm login chatgpt"* ]]; then
        pass ai.osm-status "osm status : « $(printf '%s' "$st_out" | head -n 1) »"
    else
        fail ai.osm-status "code $st_rc : $(printf '%s' "$st_out" | head -n 2 | tr '\n' ' ' | cut -c1-120)"
    fi
    skip ai.account "liaison d'un compte IA réel (ChatGPT, Claude, clés API) : nécessite les comptes de l'utilisateur"
fi

# ------------------------------------------------------------------ wine

if want wine; then
    section wine
    # Associations : exactement les types MIME de osmose-winrun.desktop dans mimeapps.list.
    mime_desk=$(vm 'cat /usr/share/applications/osmose-winrun.desktop' 2>/dev/null |
        sed -n 's/^MimeType=//p' | tr ';' '\n' | sed '/^$/d' | LC_ALL=C sort | tr '\n' ' ')
    mime_list=$(vm 'cat /etc/xdg/mimeapps.list' 2>/dev/null |
        awk -F= '/^\[/ { sec = $0; next } sec == "[Default Applications]" && $2 == "osmose-winrun.desktop" { print $1 }' |
        LC_ALL=C sort | tr '\n' ' ')
    binfmt=$(vm 'cat /proc/sys/fs/binfmt_misc/osmose-wine' 2>/dev/null)
    if vm 'test -x /usr/bin/osmose-winrun' 2>/dev/null && [ -n "$mime_desk" ] && [ "$mime_desk" = "$mime_list" ] &&
        [[ $binfmt == enabled* ]] && [[ $binfmt == *"interpreter /usr/bin/osmose-winrun"* ]]; then
        pass wine.integration "osmose-winrun : $(wc -w <<< "$mime_desk") types MIME (mimeapps.list = .desktop), binfmt MZ actif"
    else
        fail wine.integration "types .desktop [$mime_desk] ≠ mimeapps.list [$mime_list] ou binfmt : $(head -n 1 <<< "$binfmt")"
    fi
    if bw=$(vm 'bwrap --ro-bind / / --unshare-all --die-with-parent /bin/true 2>&1 && bwrap --version' 2>&1); then
        pass wine.bubblewrap "$bw : espaces de noms utilisateur disponibles"
    else
        fail wine.bubblewrap "bwrap inutilisable : $(head -n 1 <<< "$bw")"
    fi

    WINE_TIMEOUT=${OSMOSE_WINE_TIMEOUT:-5400}
    RUN_TIMEOUT=${OSMOSE_WINE_RUN_TIMEOUT:-1800}
    wine_ready=0
    if vm 'command -v wine >/dev/null' 2>/dev/null; then
        wine_ready=1
        info "Wine déjà installé (VM réutilisée) : installation non retestée"
    elif [ -z "$PW" ]; then
        fail wine.install "mot de passe de test indisponible (section base)"
    else
        net_ok=1
        if [ -n "${OSMOSE_APT_PROXY:-}" ]; then
            # Validés : seuls une URL http(s)://hôte:port et un chemin fixe sont écrits.
            conf=""
            if ! [[ $OSMOSE_APT_PROXY =~ ^https?://[A-Za-z0-9.-]+(:[0-9]+)?/?$ ]]; then
                net_ok=0
                fail wine.install "OSMOSE_APT_PROXY invalide (attendu : http://hôte:port)"
            else
                conf="Acquire::https::Proxy \"$OSMOSE_APT_PROXY\";"$'\n'"Acquire::http::Proxy \"$OSMOSE_APT_PROXY\";"
            fi
            GUEST_NET_SET=1
            if [ "$net_ok" = 1 ] && [ -n "${OSMOSE_APT_CAINFO:-}" ]; then
                if [ -f "$OSMOSE_APT_CAINFO" ] && vm 'cat > /tmp/osmose-e2e-ca.crt' < "$OSMOSE_APT_CAINFO" 2>/dev/null &&
                    vmsudo 'install -D -m 0644 /tmp/osmose-e2e-ca.crt /etc/osmose-e2e/proxy-ca.crt' >/dev/null 2>&1; then
                    conf+=$'\n''Acquire::https::CAInfo "/etc/osmose-e2e/proxy-ca.crt";'
                else
                    net_ok=0
                    fail wine.install "OSMOSE_APT_CAINFO illisible ou copie impossible"
                fi
            fi
            if [ "$net_ok" = 1 ]; then
                if vmsudo_in 'tee /etc/apt/apt.conf.d/99osmose-e2e-proxy' "$conf" >/dev/null 2>&1; then
                    info "réseau de test de l'invité : mandataire $OSMOSE_APT_PROXY (fichier APT temporaire, retiré après l'installation)"
                else
                    net_ok=0
                    fail wine.install "configuration APT temporaire impossible"
                fi
            fi
        elif ! vm 'curl -fsS -o /dev/null --max-time 30 https://deb.debian.org/debian/dists/trixie/InRelease' 2>/dev/null; then
            net_ok=0
            skip wine.install "pas d'accès à deb.debian.org depuis l'invité (OSMOSE_APT_PROXY / OSMOSE_APT_CAINFO)"
        fi
        if [ "$net_ok" = 1 ]; then
            disk_before=$(vm 'df -BM --output=used / | tail -n 1 | tr -dc 0-9' 2>/dev/null)
            t0=$(date +%s)
            # Vrai terminal (ssh -tt) : osm demande « Confirmer ? [o/N] », réponse « o » ; puis
            # broker (polkit, groupe osmose-admin), APT, i386, Wine.
            python3 -I "$ROOT/scripts/e2e_pty.py" --timeout "$WINE_TIMEOUT" --expect 'Confirmer \?' --answer o -- \
                ssh -tt "${SSH_OPTS[@]}" osmose@127.0.0.1 'osm wine install' > "$OUT/wine-install-$ARCH.log" 2>&1
            inst_rc=$?
            inst_s=$(($(date +%s) - t0))
            guest_net_remove || fail wine.net-cleanup "fichiers de mandataire encore présents dans l'invité"
            if [ "$GUEST_NET_SET" = 0 ] && vm "test ! -e /etc/apt/apt.conf.d/99osmose-e2e-proxy && test ! -e /etc/osmose-e2e && rm -f /tmp/osmose-e2e-ca.crt" 2>/dev/null; then
                info "réseau de test retiré de l'invité (fichier APT et AC supprimés)"
            fi
            msg=$(grep -m1 -E 'Wine est installé|ERREUR|Erreur|échou|refus' "$OUT/wine-install-$ARCH.log" | cut -c1-140)
            if [ "$inst_rc" = 0 ] && grep -q 'Wine est installé' "$OUT/wine-install-$ARCH.log" &&
                vm 'command -v wine >/dev/null' 2>/dev/null; then
                wine_ready=1
                pass wine.install "osm wine install (terminal, confirmation « o », broker + polkit) en $inst_s s : $msg"
            else
                fail wine.install "code $inst_rc après $inst_s s : ${msg:-$(tail -n 3 "$OUT/wine-install-$ARCH.log" | tr '\n' ' ' | cut -c1-140)} (tests/out/wine-install-$ARCH.log)"
            fi
            disk_after=$(vm 'df -BM --output=used / | tail -n 1 | tr -dc 0-9' 2>/dev/null)
            winever=$(vm 'wine --version' 2>/dev/null)
            foreign=$(vm 'dpkg --print-foreign-architectures | tr "\n" " "' 2>/dev/null)
            n386=$(vm 'dpkg-query -W -f "\${Architecture}\n" | grep -c "^i386$"' 2>/dev/null)
            aptc=$(vm 'du -sm /var/cache/apt/archives 2>/dev/null | cut -f1' 2>/dev/null)
            info "Wine : ${winever:-?} ; architectures étrangères : ${foreign:-aucune} ; paquets i386 : ${n386:-?}"
            info "disque : ${disk_before:-?} -> ${disk_after:-?} Mio (+$(( ${disk_after:-0} - ${disk_before:-0} )) Mio, dont cache APT ${aptc:-?} Mio)"
            # Programmes tués par le filtre seccomp d'un service (SIGSYS, audit type=1326) :
            # p. ex. déclencheurs dpkg i386 sous SystemCallArchitectures=native.
            sigsys=$(vmsudo "journalctl -k -b --no-pager 2>/dev/null | grep 'type=1326' | grep -o 'exe=\"[^\"]*\"' | sort -u | tr '\n' ' '" 2>/dev/null)
            info "appels système refusés (seccomp, SIGSYS) : ${sigsys:-aucun}"
            if [ "$wine_ready" = 1 ]; then
                if [ -n "$sigsys" ]; then
                    fail wine.seccomp "programmes tués par le filtre seccomp pendant l'installation : $sigsys"
                elif [ "${n386:-0}" -gt 0 ] 2>/dev/null; then
                    # Déclencheurs i386 (SystemCallArchitectures=native x86, amd64) : cache rempli.
                    loaders=$(vm 'grep -c "^\"/usr/lib/i386-linux-gnu/gdk-pixbuf-2.0" /usr/lib/i386-linux-gnu/gdk-pixbuf-2.0/2.10.0/loaders.cache' 2>/dev/null)
                    arches=$(vmsudo 'systemctl show -P SystemCallArchitectures osmose-broker.service' 2>/dev/null)
                    if [ "${loaders:-0}" -gt 0 ] 2>/dev/null; then
                        pass wine.seccomp "aucun programme tué ; déclencheurs i386 exécutés (loaders.cache i386 : $loaders modules) ; broker : SystemCallArchitectures=${arches:-?}"
                    else
                        fail wine.seccomp "loaders.cache i386 vide (déclencheurs i386 non exécutés) ; broker : SystemCallArchitectures=${arches:-?}"
                    fi
                else
                    pass wine.seccomp "aucun programme tué par le filtre seccomp pendant l'installation"
                fi
            fi
        fi
    fi

    if [ "$wine_ready" = 1 ]; then
        # Programme de l'invité : lance un programme de ~/Téléchargements/Mes programmes avec
        # osmose-winrun et relève, chaque seconde, la mémoire utilisée et la somme des RSS de
        # l'arbre de processus d'osmose-winrun (bwrap, wineserver, programmes Windows).
        vm 'cat > /tmp/osmose-e2e-wine.sh' 2>/dev/null <<'GUEST'
#!/bin/sh
# Usage : sh osmose-e2e-wine.sh <hello32|hello64|probe32|probe64>
set -u
dir="$HOME/Téléchargements/Mes programmes"
H="Z:$(printf '%s' "$HOME" | tr / '\\')"
uid=$(id -u)
name=$1
bits=${name#hello}
bits=${bits#probe}
case "$name" in
    hello32 | hello64) set -- "$H\\Documents\\osmose-ok-$bits.txt" ;;
    probe32 | probe64)
        # Dossier personnel en liste blanche : réglages, secrets et fichiers inconnus invisibles ;
        # cibles de liens (réglages, dépôt git) dans Documents en lecture seule ; secret relié
        # dans Documents masqué ; lanceur .desktop déposé sur le Bureau neutralisé après coup.
        set -- "$H\\Documents\\probe$bits-report.txt" \
            "absent:Z:\\run\\dbus\\system_bus_socket" "absent:Z:\\run\\dbus" "absent:Z:\\run\\user\\$uid\\bus" \
            "absent:$H\\.config\\osmose" "absent:$H\\.ssh" "absent:$H\\.local\\state\\osmose" \
            "absent:$H\\.bashrc" "absent:$H\\.profile" "absent:$H\\.claude.json" "absent:$H\\osmose-e2e.conf" \
            "nocreate:$H\\.netrc" "nocreate:$H\\.bash_profile" "nocreate:$H\\.config\\autostart\\evil.desktop" \
            "nocreate:$H\\.ssh\\authorized_keys2" "nocreate:$H\\.config\\systemd\\user\\evil.service" \
            "absent:$H\\.local\\share\\osmose\\wine\\hello64" "absent:$H\\.local\\share\\osmose\\wine-recipes" \
            "absent:$H\\.local\\bin\\claude" "absent:$H\\.local\\share\\claude\\versions\\0.0.0-e2e" \
            "nocreate:$H\\.local\\share\\claude\\versions\\0.0.1-e2e" \
            "absent:$H\\.config\\gtk-3.0\\settings.ini" "nocreate:$H\\.config\\gtk-3.0\\gtk-e2e.css" \
            "nocreate:$H\\notes-e2e.txt" "nowrite:$H\\Documents\\e2e-dotfiles\\rc" \
            "empty:$H\\Documents\\e2e-dotfiles\\aws-credentials" \
            "nowrite:$H\\Documents\\e2e-projet\\.git\\config" \
            "nocreate:$H\\Documents\\e2e-projet\\.git\\hooks\\post-checkout" \
            "write:$H\\.cache\\probe$bits-scratch.txt" "write:$H\\Documents\\probe$bits.txt" \
            "write:$H\\Bureau\\probe$bits-e2e.desktop"
        ;;
    *) echo "programme inconnu : $name" >&2; exit 2 ;;
esac
mem=$(mktemp)
out=$(mktemp)
start=$(date +%s)
osmose-winrun run "$dir/$name.exe" "$@" > "$out" 2>&1 &
wr=$!
(
    while :; do
        used=$(free -m | awk '/^Mem:/ { print $3 }')
        tree=$(ps -e -o pid=,ppid=,rss= | awk -v root="$wr" '{ p[$1] = $2; r[$1] = $3 }
            END { s = 0; for (k in p) { x = k; n = 0; while (x != root && (x in p) && n < 64) { x = p[x]; n++ }
            if (x == root) s += r[k] } print s }')
        echo "$used $tree" >> "$mem"
        sleep 1
    done
) &
sampler=$!
wait "$wr"
rc=$?
end=$(date +%s)
kill "$sampler" 2>/dev/null
# Toute la sortie utile (probe : une ligne par vérification, plus de 30) : tail ne sert que
# de garde-fou contre une sortie démesurée.
grep -a -v -e ':fixme:' -e ':err:' -e ':warn:' "$out" | tail -n 200
awk -v rc="$rc" -v secs=$((end - start)) 'u < $1 { u = $1 } t < $2 { t = $2 }
    END { printf "E2E rc=%d secs=%d peak_used_mib=%d peak_tree_kib=%d\n", rc, secs, u, t }' "$mem"
rm -f "$mem" "$out"
GUEST
        # Programmes de test et données à protéger : ~/.ssh (authorized_keys réel), réglages
        # d'Osmose (session RDP), ~/.claude.json et un fichier d'état (créés pour le test).
        up_ok=1
        for f in hello32.exe hello64.exe probe32.exe probe64.exe; do
            vm "d=\"\$HOME/Téléchargements/Mes programmes\"; mkdir -p \"\$d\" && cat > \"\$d/$f\"" \
                < "$ROOT/tests/fixtures/windows/$f" 2>/dev/null || up_ok=0
        done
        vm 'mkdir -p ~/Documents ~/.config/osmose ~/.local/state/osmose && printf "{}\n" > ~/.claude.json &&
            echo e2e > ~/.local/state/osmose/e2e-probe-marker && test -s ~/.ssh/authorized_keys' 2>/dev/null || up_ok=0
        # Constats de l'audit (tour 3) : configuration WireGuard dans ~, réglage relié dans
        # Documents, secret relié dans Documents, dépôt git dans Documents ; Bureau sans lanceur.
        vm 'mkdir -p ~/Documents/e2e-dotfiles ~/Documents/e2e-projet/.git/hooks ~/.aws ~/Bureau &&
            rm -f ~/Bureau/probe32-e2e.desktop ~/Bureau/probe64-e2e.desktop &&
            printf "rc\n" > ~/Documents/e2e-dotfiles/rc && ln -sfn Documents/e2e-dotfiles/rc ~/.e2e-rc &&
            printf "e2e\n" > ~/Documents/e2e-dotfiles/aws-credentials &&
            { test -e ~/.aws/credentials || ln -s ../Documents/e2e-dotfiles/aws-credentials ~/.aws/credentials; } &&
            printf "[core]\n" > ~/Documents/e2e-projet/.git/config &&
            printf "[Interface]\n" > ~/osmose-e2e.conf && chmod 600 ~/osmose-e2e.conf' 2>/dev/null || up_ok=0
        # Disposition de l'installeur officiel de Claude Code (programme exécuté hors du bac à
        # sable par osmosed) et réglages GTK lus par les programmes du bureau : jamais modifiables.
        # Retirés à la fin de la section (la section ai ne doit pas voir ce faux « claude »).
        vm 'test ! -e ~/.local/bin/claude && mkdir -p ~/.local/bin ~/.local/share/claude/versions ~/.config/gtk-3.0 &&
            printf "#!/bin/sh\necho 0.0.0-e2e\n" > ~/.local/share/claude/versions/0.0.0-e2e &&
            chmod 755 ~/.local/share/claude/versions/0.0.0-e2e &&
            ln -s ../share/claude/versions/0.0.0-e2e ~/.local/bin/claude &&
            { test -e ~/.config/gtk-3.0/settings.ini || printf "[Settings]\n" > ~/.config/gtk-3.0/settings.ini; }' 2>/dev/null || up_ok=0
        protected_sum() {
            vm 'cat ~/.bashrc ~/.profile ~/.claude.json ~/.ssh/authorized_keys ~/.local/share/claude/versions/0.0.0-e2e \
                ~/.config/gtk-3.0/settings.ini ~/Documents/e2e-dotfiles/rc ~/Documents/e2e-dotfiles/aws-credentials \
                ~/Documents/e2e-projet/.git/config | sha256sum' 2>/dev/null
        }
        sum_before=$(protected_sum)
        sandbox_cfg=$(vm 'grep -E "^[[:space:]]*sandbox[[:space:]]*=" /etc/osmose/osmose.toml 2>/dev/null' 2>/dev/null)
        [ "$up_ok" = 1 ] || fail wine.setup "copie des programmes de test ou préparation de ~ impossible"
        info "bac à sable : ${sandbox_cfg:-réglage par défaut (activé)}"

        wine_run() { # wine_run <programme> : sortie dans tests/out/wine-<programme>-<arch>.log
            local name=$1 log="$OUT/wine-$1-$ARCH.log"
            timeout "$((RUN_TIMEOUT + 60))" ssh "${SSH_OPTS[@]}" osmose@127.0.0.1 \
                "timeout $RUN_TIMEOUT sh /tmp/osmose-e2e-wine.sh $name" > "$log" 2>&1
            E2E=$(grep '^E2E ' "$log" | tail -n 1)
            RUN_RC=$(sed -n 's/.*rc=\([0-9]*\).*/\1/p' <<< "$E2E")
            RUN_S=$(sed -n 's/.*secs=\([0-9]*\).*/\1/p' <<< "$E2E")
            RUN_USED=$(sed -n 's/.*peak_used_mib=\([0-9]*\).*/\1/p' <<< "$E2E")
            RUN_TREE=$(sed -n 's/.*peak_tree_kib=\([0-9]*\).*/\1/p' <<< "$E2E")
            info "$name : code ${RUN_RC:-?}, ${RUN_S:-?} s, mémoire utilisée max ${RUN_USED:-?} Mio, RSS de l'arbre winrun max $(( ${RUN_TREE:-0} / 1024 )) Mio"
            if [ "${RUN_RC:-1}" != 0 ]; then
                # Journal de création du modèle (sortie complète de wineboot), pour le diagnostic.
                { echo "--- ~/.local/state/osmose/wine-logs/template-*.log (fin) ---"
                  vm 'tail -n 60 ~/.local/state/osmose/wine-logs/template-*.log' 2>&1; } >> "$log"
            fi
        }
        for b in 64 32; do
            wine_run "hello$b"
            marker=$(vm "cat ~/Documents/osmose-ok-$b.txt" 2>/dev/null)
            if [ "$RUN_RC" = 0 ] && [ "$marker" = "osmose-ok-$b" ]; then
                pass "wine.hello$b" "hello$b.exe (bac à sable) : ~/Documents/osmose-ok-$b.txt = $marker, ${RUN_S} s"
            else
                fail "wine.hello$b" "code ${RUN_RC:-?}, marqueur « ${marker:-absent} » (tests/out/wine-hello$b-$ARCH.log)"
            fi
        done
        for b in 64 32; do
            wine_run "probe$b"
            nres=$(grep -c '^PASS ' "$OUT/wine-probe$b-$ARCH.log")
            report=$(vm "tail -n 1 ~/Documents/probe$b-report.txt" 2>/dev/null)
            if [ "$RUN_RC" = 0 ] && grep -q '^RESULT PASS' "$OUT/wine-probe$b-$ARCH.log" && [ "$report" = "RESULT PASS" ]; then
                pass "wine.sandbox$b" "probe$b.exe : $nres vérifications d'isolement réussies (bus, ~/.ssh, réglages, secrets, fichiers de démarrage, liens et dépôt git dans Documents)"
            else
                fail "wine.sandbox$b" "code ${RUN_RC:-?} : $(grep -m3 '^FAIL ' "$OUT/wine-probe$b-$ARCH.log" | tr '\n' ';' | cut -c1-160)"
            fi
        done
        sum_after=$(protected_sum)
        leaked=$(vm 'for f in ~/.netrc ~/.bash_profile ~/.config/autostart/evil.desktop ~/.ssh/authorized_keys2 \
            ~/.config/systemd/user/evil.service ~/.local/share/claude/versions/0.0.1-e2e ~/.config/gtk-3.0/gtk-e2e.css \
            ~/notes-e2e.txt ~/.cache/probe32-scratch.txt ~/.cache/probe64-scratch.txt \
            ~/Documents/e2e-projet/.git/hooks/post-checkout; do [ -e "$f" ] && printf "%s " "$f"; done
            for f in ~/Bureau/probe32-e2e.desktop ~/Bureau/probe64-e2e.desktop; do
                [ -e "$f" ] && [ "$(stat -c %a "$f")" != 0 ] && printf "%s(lisible) " "$f"; done' 2>/dev/null)
        if [ -n "$sum_before" ] && [ "$sum_before" = "$sum_after" ] && [ -z "$leaked" ]; then
            pass wine.host-intact "fichiers protégés inchangés (~/.bashrc, ~/.profile, ~/.claude.json, authorized_keys, Claude Code, réglages GTK, cibles de liens et dépôt git dans Documents) ; aucun fichier de démarrage créé ; lanceurs .desktop neutralisés ; ~/.cache de l'hôte intact"
        else
            fail wine.host-intact "fichiers modifiés ou créés : ${leaked:-empreinte changée}"
        fi
        info "occupation par utilisateur (Kio) :"
        vm 'cd ~/.local/share/osmose/wine 2>/dev/null && du -sk template-* */upper 2>/dev/null' 2>/dev/null |
            sed 's/^/      | /' | tee -a "$REPORT"
        info "disque utilisé sur / : $(vm 'df -BM --output=used / | tail -n 1 | tr -dc 0-9' 2>/dev/null) Mio ; mémoire au repos après Wine : $(vm 'free -m | awk "/^Mem:/ {print \$3}"' 2>/dev/null) Mio"
        vm 'rm -f ~/.claude.json ~/.local/state/osmose/e2e-probe-marker /tmp/osmose-e2e-wine.sh ~/.local/bin/claude \
            ~/.e2e-rc ~/osmose-e2e.conf ~/Bureau/probe32-e2e.desktop ~/Bureau/probe64-e2e.desktop &&
            { [ "$(readlink ~/.aws/credentials)" != ../Documents/e2e-dotfiles/aws-credentials ] || rm -f ~/.aws/credentials; } &&
            rm -rf ~/.local/share/claude ~/Documents/e2e-dotfiles ~/Documents/e2e-projet; sync' 2>/dev/null
    fi
fi

echo
echo "Résultat ($ARCH) : $N_PASS PASS, $N_FAIL FAIL, $N_SKIP SKIP" | tee -a "$REPORT"
[ "$N_FAIL" -eq 0 ]
