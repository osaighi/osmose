#!/usr/bin/env bash
# Vérifications rapides sans VM (quelques secondes) :
#   - shellcheck de tous les scripts de l'image et des paquets ;
#   - syntaxe nftables (/etc/nftables.conf + ssh.nft ouvert et verrouillé) ;
#   - encodage de la sonde RDP (scripts/rdp_probe.py) ;
#   - apply-desktop : entrées valides et hostiles (HOME temporaire) ;
#   - update-esp : validation des versions et de la ligne de commande ;
#   - sudo : pas de NOPASSWD général (cloud-init), fragment sudoers valide ;
#   - osmose-passwd : premier mot de passe seulement (copie de /etc dans un espace de
#     noms de montage : l'hôte n'est jamais modifié) ;
#   - fichiers APT valides ;
#   - Wine : types MIME de mimeapps.list = ceux d'osmose-winrun.desktop, /etc/osmose/osmose.toml
#     valide, dépendances du paquet osmose (bac à sable, bibliothèques X11 chargées par
#     osmose-shell) ; scripts/e2e_pty.py (réponse aux questions d'un terminal) ;
#   - unités systemd : pages de manuel citées par Documentation= fournies ; filtre
#     SystemCallArchitectures du broker (x86 en plus dans le seul paquet amd64) ;
#   - détournements d'osmose-base (dpkg-divert) : les versions Debian (.distrib) sont
#     conservées quel que soit l'ordre dépaquetage/configuration, et restaurées à la
#     purge (base dpkg jetable, dpkg --root) ;
#   - publication : adresses électroniques factices seulement, clés privées limitées aux clés de
#     test documentées, champ Maintainer, SECURITY.md, CONTRIBUTING.md, formulaires d'issue,
#     .gitignore (sorties générées, clés de mkosi) ;
#   - licences : fichiers copyright des paquets, avis des bibliothèques Rust
#     (packaging/third-party-notices.py sur des métadonnées de test) ;
#   - paquets de dist/ à jour par rapport aux sources (champs de contrôle dont dépendances et
#     description complète, scripts de maintenance, fichiers, binaires ELF de l'architecture
#     compilés à partir des sources Rust actuelles (champ Osmose-Sources, voir
#     packaging/sources-digest.sh), avis des bibliothèques présents), avec un auto-test de cette
#     vérification sur un paquet synthétique altéré.
# Un outil absent (shellcheck, nft…) ou l'absence des droits root donne SKIP.
# Code de sortie : 1 si un FAIL.
set -uo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
N_FAIL=0
pass() { printf 'PASS  %s\n' "$*"; }
fail() { printf 'FAIL  %s\n' "$*"; N_FAIL=$((N_FAIL + 1)); }
skip() { printf 'SKIP  %s\n' "$*"; }
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

# ------------------------------------------------------------------ shellcheck

SH_POSIX=(
    packaging/base/usr/libexec/osmose/firstboot
    packaging/base/usr/sbin/osmose-passwd
    packaging/base/usr/libexec/osmose/update-esp
    packaging/base/usr/libexec/osmose/session-autostart
    packaging/base/usr/bin/osmose-session
    packaging/base/etc/xrdp/startwm.sh
    packaging/base/etc/kernel/postinst.d/zz-osmose-esp
    packaging/base/etc/kernel/postrm.d/zz-osmose-esp
    packaging/base/etc/initramfs/post-update.d/zz-osmose-esp
    packaging/files/usr/libexec/osmose/apply-desktop
    packaging/debian/osmose.postinst packaging/debian/osmose.prerm packaging/debian/osmose.postrm
    packaging/debian/osmose-base.preinst packaging/debian/osmose-base.postinst packaging/debian/osmose-base.postrm
    image/mkosi.postinst.chroot image/mkosi.finalize
)
SH_BASH=(packaging/build-deb.sh packaging/sources-digest.sh scripts/build.sh scripts/run-qemu.sh scripts/seed-nocloud.sh
    scripts/test-e2e.sh scripts/test-static.sh scripts/arm64-sysroot.sh)
if command -v shellcheck >/dev/null; then
    if (cd "$ROOT" && shellcheck -s sh "${SH_POSIX[@]}" && shellcheck "${SH_BASH[@]}"); then
        pass "shellcheck (${#SH_POSIX[@]} scripts sh, ${#SH_BASH[@]} scripts bash)"
    else
        fail "shellcheck"
    fi
else
    skip "shellcheck absent"
fi

# ------------------------------------------------------------------ nftables

if command -v nft >/dev/null; then
    mkdir -p "$TMP/nft/nftables.d"
    sed "s|/etc/osmose/nftables.d|$TMP/nft/nftables.d|" "$ROOT/packaging/base/etc/nftables.conf" > "$TMP/nft/nftables.conf"
    printf 'table inet osmose_ssh {\n}\n' > "$TMP/nft/nftables.d/ssh.nft"
    if nft -c -f "$TMP/nft/nftables.conf" 2>"$TMP/nft/err"; then
        pass "nftables.conf + ssh.nft vide"
    else
        fail "nftables.conf + ssh.nft vide : $(head -n 3 "$TMP/nft/err")"
    fi
    cat > "$TMP/nft/nftables.d/ssh.nft" <<'EOF'
table inet osmose_ssh {
	chain input {
		type filter hook input priority -10; policy accept;
		iifname "lo" accept
		iifname != "wg0" tcp dport 22 drop
	}
}
EOF
    if nft -c -f "$TMP/nft/nftables.conf" 2>"$TMP/nft/err"; then
        pass "nftables.conf + ssh.nft verrouillé (contrat du broker)"
    else
        fail "nftables.conf + ssh.nft verrouillé : $(head -n 3 "$TMP/nft/err")"
    fi
else
    skip "nft absent"
fi

# ------------------------------------------------------------------ sonde RDP

if python3 -I -B - "$ROOT/scripts" <<'EOF'
import sys
sys.path.insert(0, sys.argv[1])
import rdp_probe as p
cr = p.connection_request(p.PROTOCOL_SSL)
assert cr.hex() == "030000130ee000000000000100080001000000", cr.hex()
ok = bytes.fromhex("030000130ed00000123400") + bytes([2, 0, 8, 0, 1, 0, 0, 0])
assert p.parse_confirm(ok) == ("selected", 1), p.parse_confirm(ok)
ko = bytes.fromhex("030000130ed00000123400") + bytes([3, 0, 8, 0, 1, 0, 0, 0])
assert p.parse_confirm(ko) == ("failure", 1)
plain = bytes.fromhex("0300000b06d00000123400")
assert p.parse_confirm(plain) == ("plain", 0)
for bad in (b"", b"\x03\x00", bytes.fromhex("030000130ee00000123400") + bytes(8)):
    try:
        p.parse_confirm(bad)
    except ValueError:
        pass
    else:
        raise AssertionError(bad)
EOF
then
    pass "rdp_probe : encodage X.224 / RDP_NEG"
else
    fail "rdp_probe : encodage X.224 / RDP_NEG"
fi

# ------------------------------------------------------------------ apply-desktop

AD="$ROOT/packaging/files/usr/libexec/osmose/apply-desktop"
H="$TMP/home"
mkdir -p "$H" "$TMP/share/applications"
for id in pcmanfm lxterminal org.example.App; do
    printf '[Desktop Entry]\nType=Application\nName=%s\nExec=true\n' "$id" > "$TMP/share/applications/$id.desktop"
done
ad() { env -i HOME="$H" XDG_DATA_DIRS="$TMP/share" PATH=/usr/bin:/bin sh "$AD" "$@" >/dev/null 2>&1; }
if ad --theme dark --font-scale 1.25 --favorites pcmanfm,org.example.App.desktop,absent &&
    grep -q '^gtk-application-prefer-dark-theme=true' "$H/.config/gtk-3.0/settings.ini" &&
    grep -q 'org.example.App.desktop' "$H/.config/tint2/tint2rc" &&
    ! grep -q 'absent.desktop' "$H/.config/tint2/tint2rc" &&
    grep -q '^Xft.dpi: *120' "$H/.config/osmose/Xresources"; then
    pass "apply-desktop : thème sombre, échelle 1.25, favoris filtrés"
else
    fail "apply-desktop : cas valide"
fi
hostile_ok=1
for args in "--theme dark;id" "--theme \$(id)" "--font-scale 1e3" "--font-scale 3" "--font-scale 0.5" \
    "--favorites ../../etc/passwd" "--favorites a/b" "--favorites x;touch\${IFS}$TMP/pwn" "--favorites a..b" \
    "--unknown x" "--theme"; do
    # shellcheck disable=SC2086 # découpage voulu des arguments de test
    ad $args
    rc=$?
    if [ "$rc" != 2 ]; then
        hostile_ok=0
        echo "      entrée acceptée ou mal refusée (code $rc) : $args"
    fi
done
if [ "$hostile_ok" = 1 ] && [ ! -e "$TMP/pwn" ]; then
    pass "apply-desktop : 11 entrées hostiles refusées (code 2), aucune exécution"
else
    fail "apply-desktop : entrées hostiles"
fi

# ------------------------------------------------------------------ update-esp

UE="$ROOT/packaging/base/usr/libexec/osmose/update-esp"
# Ne jamais laisser update-esp agir sur l'hôte : --removed invalide est refusé avant
# toute action, et DPKG_ROOT force la sortie immédiate (comme pendant une construction).
sh "$UE" --removed '../x' >/dev/null 2>&1
rc_bad=$?
DPKG_ROOT=/nonexistent sh "$UE" >/dev/null 2>&1
rc_root=$?
if [ "$rc_bad" = 2 ] && [ "$rc_root" = 0 ]; then
    pass "update-esp : version invalide refusée (2) ; sans effet hors système démarré (0)"
else
    fail "update-esp : codes $rc_bad / $rc_root (attendus 2 / 0)"
fi

# ------------------------------------------------------------------ sudo

CI_CFG="$ROOT/packaging/base/etc/cloud/cloud.cfg.d/50-osmose.cfg"
SUDOERS="$ROOT/packaging/base/etc/sudoers.d/50-osmose"
# cloud.cfg.d est prioritaire sur /etc/cloud/cloud.cfg (dont la valeur par défaut est
# NOPASSWD:ALL) : la clé « sudo » de l'utilisateur par défaut doit être présente et nulle.
if ! grep -v '^[[:space:]]*#' "$CI_CFG" | grep -qi 'nopasswd' && grep -Eq '^    sudo: null$' "$CI_CFG"; then
    pass "cloud-init : aucune règle sudo NOPASSWD pour l'utilisateur par défaut (sudo: null)"
else
    fail "cloud-init : règle sudo de l'utilisateur par défaut ($CI_CFG)"
fi
sudo_rules=$(grep -v '^[[:space:]]*#' "$SUDOERS" | grep -v '^[[:space:]]*$')
if [ "$sudo_rules" = '%osmose-admin ALL=(root) NOPASSWD: /usr/sbin/osmose-passwd ""' ]; then
    if command -v visudo >/dev/null; then
        if visudo -c -q -f "$SUDOERS" >/dev/null 2>&1; then
            pass "sudoers.d/50-osmose : une seule règle (osmose-passwd sans argument), syntaxe valide"
        else
            fail "sudoers.d/50-osmose : syntaxe refusée par visudo"
        fi
    else
        pass "sudoers.d/50-osmose : une seule règle (visudo absent : syntaxe non vérifiée)"
    fi
else
    fail "sudoers.d/50-osmose : règles inattendues : $sudo_rules"
fi

# ------------------------------------------------------------------ osmose-passwd

OP="$ROOT/packaging/base/usr/sbin/osmose-passwd"
# Chemins de refus qui ne touchent à rien (avant toute lecture du mot de passe).
op_rc() { "$@" >/dev/null 2>&1 </dev/null; echo $?; }
rc_args=$(op_rc env SUDO_UID=4242 sh "$OP" root)
rc_nosudo=$(op_rc env -u SUDO_UID sh "$OP")
rc_root=$(op_rc env SUDO_UID=0 sh "$OP")
rc_user=1
if command -v setpriv >/dev/null && [ "$(id -u)" = 0 ]; then
    # Copie lisible par nobody : le dépôt (ou un parent, comme le dossier de travail de la CI)
    # peut lui être fermé, et le refus mesuré serait alors celui de sh, pas d'osmose-passwd.
    op_pub=$(mktemp -d)
    chmod 0755 "$op_pub"
    install -m 0755 "$OP" "$op_pub/osmose-passwd"
    rc_user=$(op_rc setpriv --reuid=65534 --regid=65534 --clear-groups env SUDO_UID=65534 sh "$op_pub/osmose-passwd")
    rm -rf "$op_pub"
fi
if [ "$rc_args" = 2 ] && [ "$rc_nosudo" = 1 ] && [ "$rc_root" = 1 ] && [ "$rc_user" = 1 ]; then
    pass "osmose-passwd : argument, appel sans sudo, uid 0 et non-root refusés"
else
    fail "osmose-passwd : refus (codes $rc_args/$rc_nosudo/$rc_root/$rc_user, attendus 2/1/1/1)"
fi

if [ "$(id -u)" != 0 ] || ! command -v unshare >/dev/null || ! command -v chpasswd >/dev/null; then
    skip "osmose-passwd : définition réelle (root, unshare et chpasswd requis)"
else
    # Copie de /etc montée sur /etc dans un espace de noms privé, /run en tmpfs :
    # chpasswd n'écrit que dans la copie.
    E="$TMP/etc"
    cp -a /etc "$E"
    printf 'e2epw:x:4242:4242::/nonexistent:/usr/sbin/nologin\ne2epw2:x:4243:4243::/nonexistent:/usr/sbin/nologin\n' >> "$E/passwd"
    printf 'e2epw:x:4242:\ne2epw2:x:4243:\n' >> "$E/group"
    printf 'e2epw:!:20000:0:99999:7:::\ne2epw2:!*:20000:0:99999:7:::\n' >> "$E/shadow"
    cat > "$TMP/op-ns.sh" <<'EOF'
set -u
etc=$1 op=$2
mount --bind "$etc" /etc || exit 90
mount -t tmpfs -o mode=0755 tmpfs /run || exit 91
field() { getent shadow "$1" | cut -d: -f2; }
run() { # run <uid> <entrée> : code de sortie de osmose-passwd
    printf '%b' "$2" | env SUDO_UID="$1" sh "$op" >/dev/null 2>&1
    echo $?
}
r1=$(run 4242 'Correct-Horse-42\nCorrect-Horse-42\n'); f1=$(field e2epw)
r2=$(run 4242 'Autre-Mot-De-Passe-1\nAutre-Mot-De-Passe-1\n'); f2=$(field e2epw)
r3=$(run 4243 'Correct-Horse-42\nCorrect-Horse-43\n'); f3=$(field e2epw2)
r4=$(run 4243 'court\ncourt\n'); f4=$(field e2epw2)
r5=$(run 4243 'Correct\tHorse-42\nCorrect\tHorse-42\n'); f5=$(field e2epw2)
echo "$r1 $r2 $r3 $r4 $r5"
case "$f1" in '$'*) ;; *) echo "hash absent après le premier appel : $f1"; exit 1 ;; esac
[ "$f2" = "$f1" ] || { echo "mot de passe remplacé au deuxième appel"; exit 1; }
[ "$f3" = '!*' ] && [ "$f4" = '!*' ] && [ "$f5" = '!*' ] || { echo "mot de passe défini malgré une saisie invalide"; exit 1; }
EOF
    ns_out=$(unshare --mount --propagation private sh "$TMP/op-ns.sh" "$E" "$OP" 2>&1)
    ns_rc=$?
    if [ "$ns_rc" = 0 ] && [ "$(printf '%s\n' "$ns_out" | head -n 1)" = "0 1 1 1 1" ]; then
        pass "osmose-passwd : premier mot de passe défini, puis refus (déjà défini, confirmation, longueur, contrôle)"
    elif [ "$ns_rc" -ge 90 ]; then
        skip "osmose-passwd : espace de noms de montage indisponible (code $ns_rc)"
    else
        fail "osmose-passwd : $(printf '%s' "$ns_out" | tr '\n' ' ')"
    fi
fi

# ------------------------------------------------------------------ APT

if command -v apt-config >/dev/null; then
    apt_bad=()
    for f in "$ROOT"/packaging/base/etc/apt/apt.conf.d/*; do
        APT_CONFIG=/dev/null apt-config -c "$f" dump >/dev/null 2>&1 || apt_bad+=("${f##*/}")
    done
    lists=$(APT_CONFIG=/dev/null apt-config -c "$ROOT/packaging/base/etc/apt/apt.conf.d/51-osmose-lists" dump 2>/dev/null)
    if [ ${#apt_bad[@]} -eq 0 ] && [[ $lists == *'Acquire::GzipIndexes "true"'* ]] &&
        [[ $lists == *'Acquire::Languages:: "none"'* ]] && [[ $lists == *'Dir::Cache::srcpkgcache ""'* ]] &&
        [[ $lists == *'Acquire::IndexTargets::deb::Packages::KeepCompressedAs "xz"'* ]]; then
        pass "apt.conf.d : syntaxe valide ; listes compressées (xz), sans traductions ni srcpkgcache"
    else
        fail "apt.conf.d : ${apt_bad[*]:-réglages des listes absents}"
    fi
else
    skip "apt-config absent"
fi

# ------------------------------------------------------------------ Wine, osmose.toml, dépendances

DESKTOP_FILE="$ROOT/packaging/files/usr/share/applications/osmose-winrun.desktop"
MIMEAPPS="$ROOT/packaging/base/etc/xdg/mimeapps.list"
mime_desk=$(sed -n 's/^MimeType=//p' "$DESKTOP_FILE" | tr ';' '\n' | sed '/^$/d' | LC_ALL=C sort)
mime_section() { # mime_section <section> <suffixe> : types associés à osmose-winrun.desktop
    awk -F= -v want="$1" -v val="osmose-winrun.desktop$2" '/^\[/ { sec = $0; next } sec == want && $2 == val { print $1 }' "$MIMEAPPS" |
        LC_ALL=C sort
}
if [ -n "$mime_desk" ] && [ "$mime_desk" = "$(mime_section '[Default Applications]' '')" ] &&
    [ "$mime_desk" = "$(mime_section '[Added Associations]' ';')" ]; then
    pass "mimeapps.list : les $(printf '%s\n' "$mime_desk" | wc -l) types MIME d'osmose-winrun.desktop, ni plus ni moins"
else
    fail "mimeapps.list ≠ MimeType d'osmose-winrun.desktop"
fi

if python3 -I - "$ROOT/packaging/base/etc/osmose/osmose.toml" <<'EOF'
import sys, tomllib
with open(sys.argv[1], "rb") as f:
    t = tomllib.load(f)
assert set(t) <= {"remote", "wine"}, t
assert set(t.get("wine", {})) <= {"sandbox"} and isinstance(t.get("wine", {}).get("sandbox", True), bool), t
assert set(t.get("remote", {})) <= {"endpoint"}, t
EOF
then
    pass "osmose.toml : TOML valide, sections [remote] et [wine] seulement (valeurs par défaut)"
else
    fail "osmose.toml : invalide ou clés inattendues"
fi

CONTROL="$ROOT/packaging/debian/osmose.control.in"
deps=$(sed -n 's/^Depends: //p' "$CONTROL" | tr ',' '\n' | sed 's/^ *//; s/ .*//')
# bwrap : bac à sable de Wine ; le reste : bibliothèques ouvertes par dlopen par winit/x11rb
# (osmose-shell), absentes des NEEDED du binaire donc invisibles pour le calcul des dépendances.
deps_missing=()
for d in bubblewrap libx11-6 libx11-xcb1 libxcb1 libxcursor1 libxi6 libxkbcommon0 libxkbcommon-x11-0; do
    grep -qx "$d" <<< "$deps" || deps_missing+=("$d")
done
if [ ${#deps_missing[@]} -eq 0 ]; then
    pass "osmose : Depends contient bubblewrap et les bibliothèques X11/xkbcommon chargées à l'exécution"
else
    fail "osmose : Depends sans ${deps_missing[*]}"
fi

# Documentation= des unités : une page de manuel citée doit être fournie par les paquets.
units=$(find "$ROOT/packaging" -type f -path '*/lib/systemd/*' \( -name '*.service' -o -name '*.socket' \
    -o -name '*.timer' -o -name '*.path' -o -path '*.d/*.conf' \) | LC_ALL=C sort)
man_missing=()
n_units=0
while IFS= read -r unit; do
    [ -n "$unit" ] || continue
    n_units=$((n_units + 1))
    while IFS= read -r ref; do
        case $ref in
            man:*)
                page=${ref#man:}
                name=${page%%(*}
                sec=${page#*(}
                sec=${sec%)}
                if ! compgen -G "$ROOT/packaging/files*/usr/share/man/man$sec/$name.$sec*" >/dev/null &&
                    ! compgen -G "$ROOT/packaging/base/usr/share/man/man$sec/$name.$sec*" >/dev/null; then
                    man_missing+=("${unit#"$ROOT"/} : $ref")
                fi ;;
            http://* | https://*) ;;
            *) man_missing+=("${unit#"$ROOT"/} : $ref (schéma inconnu)") ;;
        esac
    done < <(sed -n 's/^Documentation=//p' "$unit" | tr -s '[:blank:]' '\n' | sed '/^$/d')
done <<< "$units"
if [ ${#man_missing[@]} -eq 0 ] && [ "$n_units" -gt 0 ]; then
    pass "unités systemd ($n_units) : chaque page de manuel de Documentation= est fournie"
else
    fail "unités systemd : Documentation= sans page fournie : ${man_missing[*]:-aucune unité trouvée}"
fi

# Broker : appels système natifs seulement, plus x86 sur amd64 (déclencheurs dpkg i386 de Wine).
BROKER_UNIT="$ROOT/packaging/files/usr/lib/systemd/system/osmose-broker.service"
BROKER_X86="$ROOT/packaging/files-amd64/usr/lib/systemd/system/osmose-broker.service.d/50-osmose-x86.conf"
if [ "$(grep -c '^SystemCallArchitectures=native$' "$BROKER_UNIT")" = 1 ] &&
    [ "$(grep -c '^SystemCallArchitectures=' "$BROKER_UNIT")" = 1 ] &&
    [ "$(sed -n 's/^SystemCallArchitectures=//p' "$BROKER_X86" 2>/dev/null)" = "native x86" ] &&
    ! compgen -G "$ROOT/packaging/files-arm64/usr/lib/systemd/system/osmose-broker.service.d/*" >/dev/null; then
    pass "osmose-broker : SystemCallArchitectures=native, plus x86 dans le seul paquet amd64"
else
    fail "osmose-broker : SystemCallArchitectures inattendu (unité ou fragment amd64)"
fi

PTY="$ROOT/scripts/e2e_pty.py"
# shellcheck disable=SC2016 # script du sous-shell : développé par lui, pas ici
pty_out=$(python3 -I "$PTY" --timeout 20 --expect 'Confirmer \?' --answer o -- \
    bash -c 'printf "Confirmer ? [o/N] "; read -r a; echo "réponse=$a"; exit 3' 2>&1)
pty_rc=$?
python3 -I "$PTY" --timeout 1 -- sleep 5 >/dev/null 2>&1
pty_to=$?
if [ "$pty_rc" = 3 ] && [[ $pty_out == *"réponse=o"* ]] && [ "$pty_to" = 124 ]; then
    pass "e2e_pty.py : question détectée, réponse envoyée, code transmis, délai (124)"
else
    fail "e2e_pty.py : codes $pty_rc/$pty_to, sortie : $(printf '%s' "$pty_out" | tr '\n' ' ')"
fi

# ------------------------------------------------------------------ détournements (dpkg)

PREINST="$ROOT/packaging/debian/osmose-base.preinst"
POSTRM="$ROOT/packaging/debian/osmose-base.postrm"
diverted_list() { sed -n '/^DIVERTED="/,/"$/p' "$1" | tr -d '"' | sed 's/^DIVERTED=//'; }
DIVERTED=$(diverted_list "$PREINST")
if [ -z "$DIVERTED" ] || [ "$DIVERTED" != "$(diverted_list "$POSTRM")" ]; then
    fail "détournements : listes différentes dans preinst et postrm"
elif [ "$(id -u)" != 0 ] || ! command -v dpkg-deb >/dev/null; then
    skip "détournements : root et dpkg requis"
else
    D="$TMP/dpkg"
    R="$D/root"
    mkpkg() { # mkpkg <nom> <contenu> <Depends> <avec scripts : 0|1>
        local st="$D/build/$1" f
        mkdir -p "$st/DEBIAN"
        for f in $DIVERTED; do
            mkdir -p "$st${f%/*}"
            printf '%s %s\n' "$2" "$f" > "$st$f"
            printf '%s\n' "$f" >> "$st/DEBIAN/conffiles"
        done
        printf 'Package: %s\nVersion: 1.0\nArchitecture: all\nMaintainer: test <test@invalid>\nDescription: test\n' \
            "$1" > "$st/DEBIAN/control"
        [ -n "$3" ] && printf 'Depends: %s\n' "$3" >> "$st/DEBIAN/control"
        if [ "$4" = 1 ]; then
            install -m 0755 "$PREINST" "$st/DEBIAN/preinst"
            install -m 0755 "$POSTRM" "$st/DEBIAN/postrm"
        fi
        dpkg-deb --root-owner-group -Zgzip --build "$st" "$D/$1.deb" >/dev/null
    }
    mkdir -p "$D/build"
    mkpkg osmose-test-distro debian "" 0
    mkpkg osmose-base osmose osmose-test-distro 1
    # Base dpkg jetable ; scripts hors chroot (DPKG_ROOT), comme dpkg --root les lance.
    # Jamais de question (confdef/confold, entrée vide) : un conffile Osmose non installé
    # est détecté par installed_ok, pas par une attente infinie.
    dp() {
        dpkg --root="$R" --force-script-chrootless --force-bad-path --force-confdef --force-confold \
            --log=/dev/null "$@" >>"$D/log" 2>&1 </dev/null
    }
    reset_root() {
        rm -rf "$R"
        mkdir -p "$R/var/lib/dpkg/info" "$R/var/lib/dpkg/updates" "$R/var/lib/dpkg/triggers"
        : > "$R/var/lib/dpkg/status"
        : > "$R/var/lib/dpkg/available"
    }
    installed_ok() { # nos fichiers en place, versions Debian en .distrib, empreintes réelles
        local f
        for f in $DIVERTED; do
            grep -qx "osmose $f" "$R$f" 2>/dev/null || { echo "$f : pas la version Osmose"; return 1; }
            grep -qx "debian $f" "$R$f.distrib" 2>/dev/null || { echo "$f.distrib absent"; return 1; }
        done
        if grep -q newconffile "$R/var/lib/dpkg/status"; then
            echo "empreinte « newconffile » dans status"
            return 1
        fi
    }
    purged_ok() { # versions Debian restaurées, plus aucun détournement
        local f
        for f in $DIVERTED; do
            grep -qx "debian $f" "$R$f" 2>/dev/null || { echo "$f : version Debian non restaurée"; return 1; }
            [ ! -e "$R$f.distrib" ] || { echo "$f.distrib restant"; return 1; }
        done
        if [ -n "$(dpkg-divert --root="$R" --list 'osmose-base' 2>/dev/null)" ]; then
            echo "détournements restants"
            return 1
        fi
    }
    scenario() { # scenario <nom> <commandes dpkg…> séparées par « ; »
        local name=$1 why
        shift
        reset_root
        if ! "$@"; then
            fail "détournements ($name) : dpkg a échoué ($(tail -n 2 "$D/log" | tr '\n' ' '))"
        elif ! why=$(installed_ok); then
            fail "détournements ($name) : $why"
        elif ! dp --purge osmose-base; then
            fail "détournements ($name) : purge impossible ($(tail -n 2 "$D/log" | tr '\n' ' '))"
        elif ! why=$(purged_ok); then
            fail "détournements ($name) : après purge, $why"
        else
            pass "détournements ($name) : .distrib conservés, versions Debian restaurées à la purge"
        fi
    }
    # Cas de la construction de l'image : propriétaire dépaqueté, pas encore configuré.
    s_unpacked() { dp --unpack "$D/osmose-test-distro.deb" && dp --unpack "$D/osmose-base.deb" && dp --configure -a; }
    s_configured() { dp --install "$D/osmose-test-distro.deb" && dp --install "$D/osmose-base.deb"; }
    s_base_first() { dp --unpack "$D/osmose-base.deb" && dp --unpack "$D/osmose-test-distro.deb" && dp --configure -a; }
    scenario "propriétaire dépaqueté non configuré" s_unpacked
    scenario "propriétaire déjà configuré" s_configured
    scenario "osmose-base dépaqueté en premier" s_base_first
fi

# ------------------------------------------------------------------ publication (dépôt public)

# Fichiers publiés : ceux du dépôt git (suivis ou nouveaux non ignorés), sinon l'arborescence
# sans les sorties de construction.
PUB_FILES=()
# safe.directory : le script tourne en root (sudo) sur un dépôt qui appartient à l'utilisateur.
pub_git() { git -c safe.directory="$ROOT" -C "$ROOT" "$@"; }
if command -v git >/dev/null && pub_git rev-parse --git-dir >/dev/null 2>&1; then
    PUB_GIT=1
    mapfile -d '' PUB_FILES < <(pub_git ls-files -z --cached --others --exclude-standard)
else
    PUB_GIT=0
    mapfile -d '' PUB_FILES < <(cd "$ROOT" && find . \( -path ./.git -o -path ./target -o -path ./dist \
        -o -path ./tests/out -o -path ./image/mkosi.cache -o -path ./image/mkosi.output \
        -o -path ./image/mkosi.tools \) -prune -o -type f -printf '%P\0')
fi
pub_grep() { # pub_grep <options de grep>... : grep sur les fichiers publiés (lisibles)
    (cd "$ROOT" && printf '%s\0' "${PUB_FILES[@]}" | xargs -0 -r grep -I "$@" 2>/dev/null)
}

# Adresses électroniques : factices seulement (example.com/.org/.net, .invalid), hors noms
# d'unités systemd (wg-quick@wg0.service).
bad_mail=$(pub_grep -hoE '[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}' | sort -u |
    grep -vE '@(example\.(com|org|net)|([A-Za-z0-9-]+\.)*invalid)$|\.(service|socket|target|timer|path|mount|slice)$')
if [ "${#PUB_FILES[@]}" -gt 0 ] && [ -z "$bad_mail" ]; then
    pass "publication : adresses électroniques factices seulement (${#PUB_FILES[@]} fichiers)"
else
    fail "publication : adresses réelles ou inconnues : $(tr '\n' ' ' <<< "$bad_mail")"
fi

# Clés privées : seulement les clés de test documentées d'osmose-ai.
keys=$(pub_grep -lE -- '^-----BEGIN ([A-Z0-9]+ )*PRIVATE KEY-----' | sort)
if ! grep -v '^crates/osmose-ai/tests/fixtures/[a-z_]*\.pem$' <<< "$keys" | grep -q . &&
    grep -q 'Clés de test uniquement' "$ROOT/crates/osmose-ai/tests/fixtures/README.md" 2>/dev/null; then
    pass "publication : clés privées = clés de test documentées ($(grep -c . <<< "$keys"))"
else
    fail "publication : clé privée hors des données de test documentées : $(tr '\n' ' ' <<< "$keys")"
fi

# Mainteneur des paquets : identique dans les deux paquets, jamais la forme <compte>@users.noreply
# (sans identifiant numérique) qui désigne un compte GitHub tiers.
m1=$(sed -n 's/^Maintainer: *//p' "$ROOT/packaging/debian/osmose.control.in")
m2=$(sed -n 's/^Maintainer: *//p' "$ROOT/packaging/debian/osmose-base.control.in")
if [ -n "$m1" ] && [ "$m1" = "$m2" ] && ! grep -qE '<[^+<>]+@users\.noreply\.github\.com>' <<< "$m1" &&
    grep -qE '^[^<>]+ <[^<>@ ]+@[^<>@ ]+\.[a-z]+>$' <<< "$m1"; then
    pass "publication : champ Maintainer des paquets ($m1)"
else
    fail "publication : champ Maintainer « $m1 » / « $m2 »"
fi

# Signalement des vulnérabilités, guide de contribution, formulaires d'issue.
form_err=$(python3 -I - "$ROOT/.github/ISSUE_TEMPLATE" <<'PYEOF' 2>&1
import os, sys
d = sys.argv[1]
try:
    import yaml
except ImportError:
    yaml = None
names = sorted(n for n in os.listdir(d) if n.endswith(".yml"))
forms = [n for n in names if n != "config.yml"]
if "config.yml" not in names or len(forms) < 3:
    sys.exit("config.yml et au moins trois formulaires attendus : %s" % names)
for n in names:
    text = open(os.path.join(d, n), encoding="utf-8").read()
    if yaml is None:
        continue
    doc = yaml.safe_load(text)
    if n == "config.yml":
        links = [l.get("url", "") for l in doc.get("contact_links", [])]
        if doc.get("blank_issues_enabled") is not False or not any(u.endswith("/security/advisories/new") for u in links):
            sys.exit("config.yml : issues vides ou lien de signalement privé")
        continue
    if not doc.get("name") or not doc.get("description") or not isinstance(doc.get("body"), list):
        sys.exit("%s : name, description et body requis" % n)
    for item in doc["body"]:
        if item.get("type") not in ("markdown", "textarea", "input", "dropdown", "checkboxes"):
            sys.exit("%s : type inconnu %r" % (n, item.get("type")))
        if item["type"] != "markdown" and not item.get("id"):
            sys.exit("%s : champ sans id" % n)
        if item["type"] in ("dropdown", "checkboxes") and not item.get("attributes", {}).get("options"):
            sys.exit("%s : %s sans options" % (n, item.get("id")))
PYEOF
)
if [ -z "$form_err" ] && grep -q '/security/advisories/new' "$ROOT/SECURITY.md" 2>/dev/null &&
    [ -s "$ROOT/CONTRIBUTING.md" ] && grep -q '(SECURITY.md)' "$ROOT/README.md" &&
    grep -q '(CONTRIBUTING.md)' "$ROOT/README.md"; then
    pass "publication : SECURITY.md (signalement privé), CONTRIBUTING.md, formulaires d'issue"
else
    fail "publication : SECURITY.md / CONTRIBUTING.md / formulaires d'issue ${form_err:+: $form_err}"
fi

# .gitignore : sorties générées et clés de mkosi ignorées ; aucun fichier suivi ignoré.
if [ "$PUB_GIT" = 1 ]; then
    not_ignored=()
    for p in target/x dist/x tests/out/x tests/fixtures/windows/out/x.exe scripts/__pycache__/x.pyc \
        image/mkosi.key image/mkosi.crt image/mkosi.local.conf image/mkosi.local/x image/mkosi.output/x \
        image/mkosi.cache/x sysroot-arm64/x x.qcow2 x.deb; do
        pub_git check-ignore -q --no-index "$p" || not_ignored+=("$p")
    done
    tracked_ignored=$(pub_git ls-files -ci --exclude-standard)
    if [ "${#not_ignored[@]}" = 0 ] && [ -z "$tracked_ignored" ]; then
        pass ".gitignore : sorties générées et clés de mkosi ignorées"
    else
        fail ".gitignore : non ignorés : ${not_ignored[*]} ; suivis mais ignorés : $tracked_ignored"
    fi
else
    skip ".gitignore : pas de dépôt git"
fi

# ------------------------------------------------------------------ licences

copyright_ok=1
for c in packaging/files/usr/share/doc/osmose/copyright packaging/base/usr/share/doc/osmose-base/copyright; do
    if ! head -n 1 "$ROOT/$c" | grep -qx 'Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/' ||
        ! grep -q '^License: GPL-3.0-or-later$' "$ROOT/$c"; then
        copyright_ok=0
        fail "licences : $c (format DEP-5, GPL-3.0-or-later)"
    fi
done
if ! grep -q 'dependances-rust.txt.gz' "$ROOT/packaging/files/usr/share/doc/osmose/copyright" ||
    ! grep -q 'GPL-3.0-only' "$ROOT/packaging/files/usr/share/doc/osmose/copyright"; then
    copyright_ok=0
    fail "licences : le fichier copyright d'osmose ne cite pas les avis Rust ou la licence de Slint"
fi
[ "$copyright_ok" = 1 ] && pass "licences : fichiers copyright d'osmose et d'osmose-base (DEP-5)"

# Générateur d'avis sur des métadonnées cargo de test : bibliothèque livrée (texte de licence
# repris une fois, adresses retirées), dépendances de test et de construction exclues, membre
# du workspace exclu, licence manquante refusée.
notices_dir="$TMP/notices"
mkdir -p "$notices_dir/livree/LICENSES" "$notices_dir/test" "$notices_dir/construction" "$notices_dir/app"
printf 'MIT License\nCopyright (c) Exemple\n' > "$notices_dir/livree/LICENSE-MIT"
printf 'MIT License\nCopyright (c) Exemple\n' > "$notices_dir/livree/LICENSES/MIT.txt"
python3 -I - "$notices_dir" > "$notices_dir/meta.json" <<'PYEOF'
import json, sys
d = sys.argv[1]
def pkg(name, lic):
    return {"id": name, "name": name, "version": "1.0.0", "license": lic, "license_file": None,
            "repository": "https://example.com/" + name, "authors": ["Auteur Exemple <auteur@example.com>"],
            "manifest_path": f"{d}/{name}/Cargo.toml"}
def dep(name, kind):
    return {"pkg": name, "dep_kinds": [{"kind": kind}]}
print(json.dumps({
    "packages": [pkg("app", "GPL-3.0-or-later"), pkg("livree", "MIT OR Apache-2.0"),
                 pkg("test", "MIT"), pkg("construction", "MIT")],
    "workspace_members": ["app"],
    "resolve": {"nodes": [
        {"id": "app", "deps": [dep("livree", None), dep("test", "dev"), dep("construction", "build")]},
        {"id": "livree", "deps": []}, {"id": "test", "deps": []}, {"id": "construction", "deps": []}]}}))
PYEOF
notices=$(python3 -I "$ROOT/packaging/third-party-notices.py" --metadata "$notices_dir/meta.json" 2>&1)
sed 's/"MIT OR Apache-2.0"/null/' "$notices_dir/meta.json" > "$notices_dir/sans-licence.json"
if grep -q '^livree 1.0.0$' <<< "$notices" && grep -q 'Licence : MIT OR Apache-2.0' <<< "$notices" &&
    [ "$(grep -c 'Copyright (c) Exemple' <<< "$notices")" = 1 ] && grep -q 'LICENSES/MIT.txt : texte n° 1' <<< "$notices" &&
    ! grep -qE '^(app|test|construction) ' <<< "$notices" && ! grep -q '@example.com' <<< "$notices" &&
    ! python3 -I "$ROOT/packaging/third-party-notices.py" --metadata "$notices_dir/sans-licence.json" >/dev/null 2>&1; then
    pass "licences : avis des bibliothèques Rust (livrées seulement, textes dédoublonnés, licence obligatoire)"
else
    fail "licences : third-party-notices.py : $(head -c 300 <<< "$notices")"
fi

# ------------------------------------------------------------------ paquets construits (dist/)
# Un paquet de dist/ doit correspondre aux sources : champs du fichier de contrôle (dont
# dépendances et description), scripts de maintenance, fichiers de l'arborescence empaquetée et,
# pour osmose, binaires compilés à partir des sources Rust actuelles. Sinon il est périmé :
# relancer scripts/build.sh avant un test e2e ou une publication.
DIST_DIR=${OSMOSE_DIST_DIR:-$ROOT/dist}
deb_is_current() { # deb_is_current <deb> <control.in> <paquet> <arborescence>... : vide si à jour, sinon la raison
    local deb=$1 tmpl=$2 pkg=$3 x="$TMP/deb-check" field want got rel version s
    shift 3
    rm -rf "$x"
    mkdir -p "$x" || { echo "dossier temporaire impossible"; return; }
    dpkg-deb -x "$deb" "$x/data" 2>/dev/null || { echo "illisible"; return; }
    dpkg-deb -e "$deb" "$x/control" 2>/dev/null || { echo "zone de contrôle illisible"; return; }
    version=$(dpkg-deb -f "$deb" Version 2>/dev/null)
    for field in Homepage Maintainer Section Priority Vcs-Browser Vcs-Git \
        Pre-Depends Depends Recommends Suggests Conflicts Breaks Replaces Provides; do
        want=$(sed -n "s/^$field: *//p" "$tmpl" | head -n 1)
        want=${want//@VERSION@/$version}
        got=$(dpkg-deb -f "$deb" "$field" 2>/dev/null)
        if [[ $want == *@SHLIBS_DEPENDS@* ]]; then
            # Bibliothèques déduites à la construction : le reste du champ doit être identique.
            [[ $got == "${want%%@SHLIBS_DEPENDS@*}"*"${want#*@SHLIBS_DEPENDS@}" ]] ||
                { echo "$field : « $got » ne correspond pas à « $want »"; return; }
        else
            [ "$got" = "$want" ] || { echo "$field : « $got » au lieu de « $want »"; return; }
        fi
    done
    # Description complète (résumé et texte long).
    want=$(awk '/^Description:/ { sub(/^Description: */, ""); print; on = 1; next }
        on && /^[^ ]/ { on = 0 } on { print }' "$tmpl")
    got=$(dpkg-deb -f "$deb" Description 2>/dev/null)
    [ "$got" = "$want" ] || { echo "Description différente"; return; }
    # Scripts de maintenance : identiques aux sources, aucun en plus.
    for s in preinst postinst prerm postrm triggers; do
        if [ -f "$DEBIAN_SRC/$pkg.$s" ]; then
            cmp -s "$DEBIAN_SRC/$pkg.$s" "$x/control/$s" || { echo "DEBIAN/$s différent ou absent"; return; }
        elif [ -e "$x/control/$s" ]; then
            echo "DEBIAN/$s absent des sources"
            return
        fi
    done
    local tree
    for tree in "$@"; do
        [ -d "$tree" ] || continue
        while IFS= read -r -d '' f; do
            rel=${f#"$tree"/}
            case "$rel" in *.gitkeep | *~ | *.orig | *.rej) continue ;; esac
            cmp -s "$f" "$x/data/$rel" || { echo "/$rel différent ou absent"; return; }
        done < <(find "$tree" -type f -print0)
    done
    # Fichiers du paquet absents des sources (hors binaires compilés et avis produits à la
    # construction).
    local built=" usr/bin/osmosed usr/bin/osm usr/bin/osmose-shell usr/bin/osmose-mcp usr/bin/osmose-winrun
        usr/libexec/osmose/osmose-broker usr/share/osmose/licences/dependances-rust.txt.gz "
    while IFS= read -r -d '' f; do
        rel=${f#"$x/data"/}
        if [ "$pkg" = osmose ] && [[ $built == *[[:space:]]"$rel"[[:space:]]* ]]; then
            continue
        fi
        local found=0
        for tree in "$@"; do [ -f "$tree/$rel" ] && found=1; done
        [ "$found" = 1 ] || { echo "/$rel absent des sources"; return; }
    done < <(find "$x/data" -type f -print0)
    if [ "$pkg" = osmose ]; then
        # Binaires : tous présents, ELF de l'architecture du paquet (octets 18-19 : e_machine).
        local arch machine b
        arch=$(dpkg-deb -f "$deb" Architecture 2>/dev/null)
        case "$arch" in amd64) machine="3e 00" ;; arm64) machine="b7 00" ;; *) echo "architecture $arch"; return ;; esac
        for b in $built; do
            [ "${b%.gz}" = "$b" ] || continue
            [ -f "$x/data/$b" ] || { echo "/$b absent"; return; }
            if [ "$(od -An -tx1 -N4 "$x/data/$b" | tr -s ' ')" != " 7f 45 4c 46" ] ||
                [ "$(od -An -tx1 -j18 -N2 "$x/data/$b" | tr -s ' ')" != " $machine" ]; then
                echo "/$b n'est pas un binaire ELF $arch"
                return
            fi
        done
        [ -s "$x/data/usr/share/osmose/licences/dependances-rust.txt.gz" ] ||
            { echo "avis des bibliothèques Rust absents"; return; }
        # Binaires compilés à partir des sources Rust actuelles (empreinte de
        # packaging/sources-digest.sh relevée par build-deb.sh avant la compilation).
        got=$(dpkg-deb -f "$deb" Osmose-Sources 2>/dev/null)
        [ "$got" != inconnue ] || { echo "binaires d'origine inconnue (OSMOSE_SKIP_CARGO=1)"; return; }
        if [ -z "$SOURCES_DIGEST" ] || [ "$got" != "$SOURCES_DIGEST" ]; then
            echo "binaires compilés à partir d'autres sources Rust (Osmose-Sources « $got »)"
            return
        fi
    fi
}
DEBIAN_SRC="$ROOT/packaging/debian"
SOURCES_DIGEST=$("$ROOT/packaging/sources-digest.sh" 2>/dev/null) || SOURCES_DIGEST=

# Auto-test de deb_is_current : un paquet osmose synthétique construit comme build-deb.sh
# (arborescence et scripts des sources, en-têtes ELF x86-64 factices, empreinte des sources)
# doit être « à jour » ; chaque altération (dépendance retirée, script de maintenance modifié,
# binaire remplacé, empreinte d'autres sources) doit être détectée.
if command -v dpkg-deb >/dev/null; then
    st="$TMP/deb-self"
    mkdir -p "$st/p/DEBIAN" "$st/dist"
    cp -a "$ROOT/packaging/files/." "$ROOT/packaging/files-amd64/." "$st/p/"
    for b in usr/bin/osmosed usr/bin/osm usr/bin/osmose-shell usr/bin/osmose-mcp usr/bin/osmose-winrun \
        usr/libexec/osmose/osmose-broker; do
        mkdir -p "$st/p/$(dirname "$b")"
        printf '\177ELF\002\001\001\000\000\000\000\000\000\000\000\000\002\000\076\000' > "$st/p/$b"
    done
    mkdir -p "$st/p/usr/share/osmose/licences"
    echo avis | gzip -n > "$st/p/usr/share/osmose/licences/dependances-rust.txt.gz"
    for s in preinst postinst prerm postrm; do
        [ -f "$DEBIAN_SRC/osmose.$s" ] && install -m 0755 "$DEBIAN_SRC/osmose.$s" "$st/p/DEBIAN/$s"
    done
    sed -e 's|@VERSION@|0.0.0|g' -e 's|@ARCH@|amd64|g' -e 's|@INSTALLED_SIZE@|1|g' \
        -e 's|@SHLIBS_DEPENDS@|libc6 (>= 2.36)|g' -e "s|@SOURCES_DIGEST@|$SOURCES_DIGEST|g" \
        "$DEBIAN_SRC/osmose.control.in" > "$st/p/DEBIAN/control"
    self_deb() { # self_deb <altération (sed sur un fichier, ou commande)> : raison donnée par deb_is_current
        if ! { rm -rf "$st/m" && cp -a "$st/p" "$st/m" && (cd "$st/m" && eval "$1") &&
            dpkg-deb --root-owner-group -Zgzip -b "$st/m" "$st/dist/osmose_0.0.0_amd64.deb" >/dev/null 2>&1; }; then
            echo "construction impossible"
            return
        fi
        deb_is_current "$st/dist/osmose_0.0.0_amd64.deb" "$DEBIAN_SRC/osmose.control.in" osmose \
            "$ROOT/packaging/files" "$ROOT/packaging/files-amd64"
    }
    self_ok=$(self_deb ':')
    self_missed=()
    for alt in "sed -i 's/, bubblewrap\$//' DEBIAN/control" "echo '# ancien' >> DEBIAN/postinst" \
        "printf abc > usr/bin/osmose-winrun" "sed -i 's/^Osmose-Sources: .*/Osmose-Sources: sha256:0/' DEBIAN/control" \
        "rm usr/share/osmose/licences/dependances-rust.txt.gz"; do
        [ -n "$(self_deb "$alt")" ] || self_missed+=("$alt")
    done
    if [ -n "$SOURCES_DIGEST" ] && [ -z "$self_ok" ] && [ "${#self_missed[@]}" = 0 ]; then
        pass "deb_is_current : paquet conforme reconnu, 5 altérations détectées"
    else
        fail "deb_is_current : conforme « $self_ok », altérations non détectées : ${self_missed[*]}"
    fi
fi
if ! command -v dpkg-deb >/dev/null; then
    skip "paquets de dist/ : dpkg-deb absent"
elif ! compgen -G "$DIST_DIR/osmose*.deb" >/dev/null; then
    skip "paquets de dist/ : aucun (scripts/build.sh les produit)"
else
    for deb in "$DIST_DIR"/osmose*.deb; do
        name=$(basename "$deb")
        case "$name" in
            osmose-base_*_all.deb) why=$(deb_is_current "$deb" "$ROOT/packaging/debian/osmose-base.control.in" osmose-base \
                "$ROOT/packaging/base") ;;
            osmose_*_*.deb)
                arch=${name##*_}
                arch=${arch%.deb}
                why=$(deb_is_current "$deb" "$ROOT/packaging/debian/osmose.control.in" osmose \
                    "$ROOT/packaging/files" "$ROOT/packaging/files-$arch") ;;
            *) continue ;;
        esac
        if [ -z "$why" ]; then
            pass "dist/$name à jour (champs de contrôle et fichiers = sources)"
        else
            fail "dist/$name périmé : $why (relancer scripts/build.sh)"
        fi
    done
fi

echo
if [ "$N_FAIL" -eq 0 ]; then echo "test-static : OK"; else echo "test-static : $N_FAIL échec(s)"; fi
[ "$N_FAIL" -eq 0 ]
