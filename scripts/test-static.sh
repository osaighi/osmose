#!/usr/bin/env bash
# Vérifications rapides sans VM (quelques secondes) :
#   - shellcheck de tous les scripts de l'image, des paquets, de la CI et de la publication ;
#     compilation des scripts Python (dont scripts/release_sources.py) ;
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
#   - CI (.github/workflows) : actions et installations pip depuis git épinglées par commit (lignes
#     uses: et, avec PyYAML, chaque uses: du YAML) ; permissions minimales (écriture seulement pour
#     wine-sources et release), aucune expression ${{ }} dans un bloc run: (sauf matrix.*) ;
#     publication d'une version conditionnée : condition exacte (étiquette v*, sans fonction d'état),
#     jobs requis au vert (ni continue-on-error ni condition qui saute un test sur étiquette, e2e
#     obligatoire), HEAD = commit du run, lot de release lié à release-sources par son empreinte,
#     étapes exactes de release (verify → attestation → publication, jeton seulement pour gh) ;
#     artefacts limités à une liste fermée, image seulement sur étiquette v* et si tout a réussi ;
#     auto-test sur des altérations du workflow (PyYAML requis, sinon SKIP) ;
#   - release : auto-test des scripts de publication (scripts/release-selftest.sh : données
#     synthétiques, faux gh, aucune écriture si les sources manquent) ;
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
    scripts/test-e2e.sh scripts/test-static.sh scripts/arm64-sysroot.sh scripts/ci-debian-keyring.sh
    scripts/release-sources.sh scripts/release-publish.sh scripts/release-selftest.sh)
if command -v shellcheck >/dev/null; then
    if (cd "$ROOT" && shellcheck -s sh "${SH_POSIX[@]}" && shellcheck "${SH_BASH[@]}"); then
        pass "shellcheck (${#SH_POSIX[@]} scripts sh, ${#SH_BASH[@]} scripts bash)"
    else
        fail "shellcheck"
    fi
else
    skip "shellcheck absent"
fi

# Scripts Python : syntaxe (compilés dans $TMP, jamais de __pycache__ dans le dépôt).
PY_SCRIPTS=(scripts/release_sources.py scripts/rdp_probe.py scripts/e2e_pty.py packaging/third-party-notices.py)
py_err=$(cd "$ROOT" && python3 -I - "$TMP/pyc" "${PY_SCRIPTS[@]}" 2>&1 <<'PYEOF'
import os, py_compile, sys
out = sys.argv[1]
os.makedirs(out, exist_ok=True)
errs = []
for i, f in enumerate(sys.argv[2:]):
    try:
        py_compile.compile(f, cfile=os.path.join(out, "%d.pyc" % i), doraise=True)
    except py_compile.PyCompileError as e:
        line = getattr(e.exc_value, "lineno", "?")
        errs.append("%s, ligne %s : %s" % (f, line, e.msg.strip().splitlines()[-1]))
    except OSError as e:
        errs.append("%s : %s" % (f, e.strerror))
if errs:
    sys.exit(" ; ".join(errs))
PYEOF
)
if [ -z "$py_err" ]; then
    pass "Python : compilation de ${#PY_SCRIPTS[@]} scripts (dont scripts/release_sources.py)"
else
    fail "Python : $(tr '\n' ' ' <<< "$py_err")"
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
    grep -q 'Test-only keys' "$ROOT/crates/osmose-ai/tests/fixtures/README.md" 2>/dev/null; then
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

# ------------------------------------------------------------------ CI (.github/workflows)

WF_DIR="$ROOT/.github/workflows"
WF="$WF_DIR/build.yml"
mapfile -t WF_FILES < <(find "$WF_DIR" -maxdepth 1 -type f \( -name '*.yml' -o -name '*.yaml' \) | LC_ALL=C sort)

# Contrôles du workflow lus avec PyYAML (qui lit la clé « on » comme True ; elle ne sert pas ici) :
# pins, permissions, publication (avec un auto-test : chaque altération connue du workflow qui
# affaiblirait la publication doit être refusée). Code 77 : PyYAML absent.
cat > "$TMP/ci_check.py" <<'PYEOF'
import re, sys
try:
    import yaml
except ImportError:
    sys.exit(77)

TAG_IF = "github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')"
PUBLISH_IF = "steps.state.outputs.state != 'published'"
META_IF = "!cancelled() && steps.build.outcome == 'success'"
# Garde-fou des jobs qui construisent ou publient sur étiquette (code du workflow, fixé au
# démarrage du run) : la copie de travail est le commit du run.
HEAD_GUARD = """if [ "$(git rev-parse HEAD)" != "$GITHUB_SHA" ]; then
echo "::error::Copie de travail différente du commit du run (étiquette déplacée ?)."
exit 1
fi"""
SUMS_OUT = """sums=$(sha256sum < "$RELEASE_DIR/SHA256SUMS")
echo "sums=${sums%% *}" >> "$GITHUB_OUTPUT\""""
SUMS_CHECK = """got=$(sha256sum < "$RELEASE_DIR/SHA256SUMS")
if ! [[ $SUMS =~ ^[0-9a-f]{64}$ ]] || [ "${got%% *}" != "$SUMS" ]; then
echo "::error::release-bundle différent des fichiers vérifiés par release-sources."
exit 1
fi"""
RUN_CHECK = 'scripts/release-sources.sh check "$RELEASE_DIR" "$TAG"'
RUN_FETCH = 'scripts/release-sources.sh fetch --git "$RELEASE_DIR" "$TAG"'
RUN_VERIFY = 'scripts/release-sources.sh verify "$RELEASE_DIR" "$TAG"'
RUN_STATE = 'scripts/release-publish.sh state "$RELEASE_DIR" "$TAG"'
RUN_PUBLISH = 'scripts/release-publish.sh publish "$RELEASE_DIR" "$TAG"'
RUN_E2E = "sudo scripts/test-e2e.sh ${{ matrix.arch }} --quick"
# Étapes qui appellent gh, seules à recevoir le jeton (GH_TOKEN).
TOKEN_RUNS = (RUN_FETCH, RUN_STATE, RUN_PUBLISH)
REQUIRED = ("rust", "static", "image")
RELEASE = ("release-sources", "release")
# Seuls artefacts permis (job, nom) → chemins exacts. L'image (.qcow2) n'est que dans osmose-vps-*.
ARCH = "${{ matrix.arch }}"
ARTIFACTS = {
    ("image", "osmose-meta-" + ARCH): ["dist/osmose-vps-%s.manifest.json" % ARCH, "dist/osmose-vps-%s.sources.tsv" % ARCH],
    ("image", "e2e-" + ARCH): ["tests/out/", "!tests/out/vm-*", "!tests/out/vm-*/**"],
    ("image", "osmose-vps-" + ARCH): ["dist/osmose-vps-%s%s" % (ARCH, s) for s in
                                      (".qcow2", ".qcow2.sha256", ".manifest.json", ".sources.tsv")],
    ("release-sources", "release-bundle"): ["release/"],
    ("wine-sources", "wine-sources-arm64"): ["${{ runner.temp }}/hangover/out/"],
}
VPS = ("image", "osmose-vps-" + ARCH)
USES_RE = re.compile(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@[0-9a-f]{40}")


def norm(expr):
    """Condition sans ${{ }} ni espaces superflus."""
    s = "" if expr is None else str(expr).strip()
    m = re.fullmatch(r"\$\{\{(.*)\}\}", s, re.S)
    return " ".join((m.group(1) if m else s).split())


def norm_run(st):
    return "\n".join(line.strip() for line in str(st.get("run") or "").strip().splitlines())


def step_name(st, i):
    return st.get("name") or st.get("uses") or "n° %d" % (i + 1)


def uses(st, prefix):
    return str(st.get("uses") or "").startswith(prefix)


def with_(st, key):
    return str((st.get("with") or {}).get(key, ""))


def jobs_of(wf):
    jobs = wf.get("jobs") if isinstance(wf, dict) else None
    return jobs if isinstance(jobs, dict) else {}


def steps_of(jobs, name):
    return (jobs.get(name) or {}).get("steps") or []


def check_permissions(text, wf):
    errs, jobs = [], jobs_of(wf)
    if wf.get("permissions") != {"contents": "read"}:
        errs.append("permissions du workflow %r au lieu de {contents: read}" % (wf.get("permissions"),))
    want = {
        "wine-sources": {"contents": "write"},
        "release-sources": {"contents": "read"},
        "release": {"contents": "write", "id-token": "write", "attestations": "write"},
    }
    for name in sorted(set(want) | set(jobs)):
        if name not in jobs:
            errs.append("job %s absent" % name)
            continue
        got = (jobs[name] or {}).get("permissions")
        if got != want.get(name):
            errs.append("%s : permissions %r au lieu de %r" % (name, got, want.get(name)))
    if re.search(r"^[^#]*write-all", text, re.M):
        errs.append("write-all")
    # Une expression ${{ }} dans un script est développée avant bash : une valeur choisie par
    # un tiers (étiquette, titre, entrée) deviendrait du code. Elle passe par env:.
    for name, job in jobs.items():
        for i, st in enumerate((job or {}).get("steps") or []):
            if re.search(r"\$\{\{(?!\s*matrix\.)", str(st.get("run") or "")):
                errs.append("%s, étape « %s » : ${{ }} dans run: (passer par env:)" % (name, step_name(st, i)))
    return errs


def check_pins(text, wf):
    """Chaque uses: (job ou étape, lu dans le YAML) épinglé par commit, et écrit sur une ligne
    « uses: » (contrôlée par ailleurs avec son commentaire de version) : rien en style flux."""
    errs, found = [], []
    for name, job in jobs_of(wf).items():
        job = job or {}
        if "uses" in job:
            found.append(job["uses"])
        found += [st["uses"] for st in job.get("steps") or [] if isinstance(st, dict) and "uses" in st]
    lines = [line for line in text.splitlines() if re.match(r"\s*(-\s+)?uses:", line)]
    if len(found) != len(lines):
        errs.append("%d uses: dans le YAML pour %d lignes « uses: » (écriture en flux ?)" % (len(found), len(lines)))
    errs += ["uses: non épinglé par commit : %s" % u for u in found if not USES_RE.fullmatch(str(u))]
    return errs


def check_publication(text, wf):
    jobs, errs = jobs_of(wf), []
    for name in REQUIRED + RELEASE:
        if not isinstance(jobs.get(name), dict):
            return ["job %s absent" % name]

    def err(job, i, st, msg):
        errs.append("%s, étape « %s » : %s" % (job, step_name(st, i), msg))

    # Jobs requis et de publication : aucun échec toléré.
    for name in REQUIRED + RELEASE:
        if "continue-on-error" in jobs[name]:
            errs.append("%s : continue-on-error interdit" % name)
        for i, st in enumerate(steps_of(jobs, name)):
            if "continue-on-error" in st:
                err(name, i, st, "continue-on-error interdit")
    # Jobs requis : une condition d'étape ne peut sauter une étape sur étiquette que pour le cache
    # Rust ; toute autre condition est dans cette liste fermée.
    for name in REQUIRED:
        for i, st in enumerate(steps_of(jobs, name)):
            c = norm(st.get("if"))
            ok = (c in ("", "!cancelled()", TAG_IF)
                  or (c == "github.ref_type != 'tag'" and uses(st, "Swatinem/rust-cache@"))
                  or (name == "image" and c == META_IF and with_(st, "name") == "osmose-meta-" + ARCH))
            if not ok:
                err(name, i, st, "condition « %s » non prévue" % c)
    # Image : construction puis tests de bout en bout, sans condition.
    st = steps_of(jobs, "image")
    build = [i for i, s in enumerate(st) if s.get("id") == "build" and "scripts/build.sh" in norm_run(s)]
    e2e = [i for i, s in enumerate(st) if norm_run(s) == RUN_E2E]
    if len(build) != 1 or len(e2e) != 1 or e2e[0] < build[0] or any("if" in st[i] for i in build + e2e):
        errs.append("image : construction (id build) puis tests de bout en bout (%s), sans condition, attendus" % RUN_E2E)
    # Commit du run vérifié juste après la copie de travail (sur étiquette pour image).
    for name, cond in (("image", TAG_IF), ("release-sources", ""), ("release", "")):
        st = steps_of(jobs, name)
        if len(st) < 2 or not uses(st[0], "actions/checkout@") or norm_run(st[1]) != HEAD_GUARD \
                or norm(st[1].get("if")) != cond:
            errs.append("%s : la 2e étape doit vérifier que HEAD = $GITHUB_SHA%s" % (name, " (if étiquette)" if cond else ""))
    # Publication : condition exacte (ni fonction d'état ni ||), jobs requis.
    for name in RELEASE:
        if norm(jobs[name].get("if")) != TAG_IF:
            errs.append("%s : if « %s » au lieu de « %s »" % (name, norm(jobs[name].get("if")), TAG_IF))

    def needs(name):
        n = jobs[name].get("needs") or []
        return {n} if isinstance(n, str) else set(n)

    if not set(REQUIRED) <= needs("release-sources"):
        errs.append("release-sources : needs %s (rust, static et image requis)" % sorted(needs("release-sources")))
    if "release-sources" not in needs("release"):
        errs.append("release : needs %s (release-sources requis)" % sorted(needs("release")))
    # Jobs de publication : actions permises, conditions d'étape, jeton seulement pour gh.
    allowed = {"release-sources": ("actions/checkout@", "actions/download-artifact@", "actions/upload-artifact@"),
               "release": ("actions/checkout@", "actions/download-artifact@", "actions/attest@")}
    for name in RELEASE:
        job = jobs[name]
        for k, v in (job.get("env") or {}).items():
            if k in ("GH_TOKEN", "GITHUB_TOKEN") or "github.token" in str(v) or "secrets." in str(v):
                errs.append("%s : jeton dans l'env du job" % name)
        for i, st in enumerate(steps_of(jobs, name)):
            if st.get("uses") and not uses(st, allowed[name]):
                err(name, i, st, "action non permise dans ce job")
            if "if" in st and not (name == "release" and norm(st["if"]) == PUBLISH_IF
                                   and (uses(st, "actions/attest@") or norm_run(st) == RUN_PUBLISH)):
                err(name, i, st, "condition « %s » non prévue" % norm(st["if"]))
            for k, v in (st.get("env") or {}).items():
                token = k in ("GH_TOKEN", "GITHUB_TOKEN") or "github.token" in str(v) or "secrets." in str(v)
                if token and not (k == "GH_TOKEN" and norm_run(st) in TOKEN_RUNS):
                    err(name, i, st, "jeton %s hors des étapes qui appellent gh" % k)
            for k, v in (st.get("with") or {}).items():
                if "token" in str(k) or "github.token" in str(v) or "secrets." in str(v):
                    err(name, i, st, "jeton passé à une action (%s)" % k)

    def find(name, label, pred):
        idx = [i for i, s in enumerate(steps_of(jobs, name)) if pred(s)]
        if len(idx) != 1:
            errs.append("%s : %d étape(s) « %s » (1 attendue)" % (name, len(idx), label))
            return None
        return idx[0]

    # release-sources : check → fetch --git → verify → empreinte → artefact, ces trois derniers
    # à la suite ; l'empreinte est la sortie du job.
    rs = [find("release-sources", label, pred) for label, pred in (
        ("check", lambda s: norm_run(s) == RUN_CHECK),
        ("fetch --git", lambda s: norm_run(s) == RUN_FETCH),
        ("verify", lambda s: norm_run(s) == RUN_VERIFY),
        ("empreinte (id sums)", lambda s: s.get("id") == "sums" and norm_run(s) == SUMS_OUT),
        ("artefact release-bundle", lambda s: uses(s, "actions/upload-artifact@") and with_(s, "name") == "release-bundle"),
    )]
    if None not in rs and (rs != sorted(rs) or rs[2:] != [rs[2], rs[2] + 1, rs[2] + 2]):
        errs.append("release-sources : ordre check → fetch → verify, empreinte, artefact (ces trois à la suite) non respecté")
    if jobs["release-sources"].get("outputs") != {"sums": "${{ steps.sums.outputs.sums }}"}:
        errs.append("release-sources : outputs {sums: ${{ steps.sums.outputs.sums }}} attendu")
    # release : exactement ces étapes, dans cet ordre (seul job qui écrit).
    expected = [
        ("checkout", lambda s: uses(s, "actions/checkout@") and s.get("with") == {"persist-credentials": False}),
        ("HEAD = GITHUB_SHA", lambda s: norm_run(s) == HEAD_GUARD),
        ("téléchargement de release-bundle", lambda s: uses(s, "actions/download-artifact@")
         and s.get("with") == {"name": "release-bundle", "path": "release"}),
        ("empreinte = sortie de release-sources", lambda s: norm_run(s) == SUMS_CHECK
         and s.get("env") == {"SUMS": "${{ needs.release-sources.outputs.sums }}"}),
        ("verify", lambda s: norm_run(s) == RUN_VERIFY and "env" not in s),
        ("state", lambda s: norm_run(s) == RUN_STATE and s.get("id") == "state"),
        ("attestation", lambda s: uses(s, "actions/attest@") and s.get("with") == {"subject-checksums": "release/SHA256SUMS"}
         and norm(s.get("if")) == PUBLISH_IF),
        ("publish", lambda s: norm_run(s) == RUN_PUBLISH and norm(s.get("if")) == PUBLISH_IF),
    ]
    st = steps_of(jobs, "release")
    bad = [label for i, (label, pred) in enumerate(expected) if i >= len(st) or not pred(st[i])]
    if bad or len(st) != len(expected):
        errs.append("release : étapes attendues, dans cet ordre et sans autre : %s (écart : %s)"
                    % (" → ".join(label for label, _ in expected), ", ".join(bad) or "étape en trop"))
    # Artefacts : seuls ceux de ARTIFACTS, avec leurs chemins exacts ; l'image seulement dans
    # osmose-vps-*, sur étiquette, en dernière étape (toutes les précédentes réussies), un jour.
    seen = []
    for name, job in jobs.items():
        for i, st in enumerate((job or {}).get("steps") or []):
            if "upload-artifact" not in str(st.get("uses") or ""):
                continue
            key = (name, with_(st, "name"))
            paths = [p.strip() for p in with_(st, "path").splitlines() if p.strip()]
            if key not in ARTIFACTS or paths != ARTIFACTS[key]:
                err(name, i, st, "artefact non prévu ou chemins différents (%s)" % ", ".join(paths))
            seen.append(key)
            if key == VPS:
                last = i == len(job["steps"]) - 1
                if norm(st.get("if")) != TAG_IF or not last or (st.get("with") or {}).get("retention-days") != 1:
                    err(name, i, st, "artefact de l'image : if « %s », dernière étape, retention-days 1 attendus" % TAG_IF)
            if key == ("release-sources", "release-bundle") and (st.get("with") or {}).get("retention-days") != 1:
                err(name, i, st, "retention-days 1 attendu")
    for key in ARTIFACTS:
        if seen.count(key) != 1:
            errs.append("artefact %s du job %s : %d fois (1 attendue)" % (key[1], key[0], seen.count(key)))
    return errs


CHECKS = {"permissions": check_permissions, "publication": check_publication, "pins": check_pins}

# Altérations du workflow que les contrôles doivent refuser (auto-test) : (libellé, avant, après).
GUARD_RUN = ('''        run: |
          if [ "$(git rev-parse HEAD)" != "$GITHUB_SHA" ]; then
            echo "::error::Copie de travail différente du commit du run (étiquette déplacée ?)."
            exit 1
          fi

      - name: Fichiers vérifiés par release-sources''')
MUTATIONS = [
    ("release aussi sur workflow_dispatch",
     "    if: github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')\n    runs-on: ubuntu-24.04\n    timeout-minutes: 60",
     "    if: (github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')) || github.event_name == 'workflow_dispatch'\n"
     "    runs-on: ubuntu-24.04\n    timeout-minutes: 60"),
    ("release-sources malgré une image en échec",
     "    if: github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')\n    runs-on: ubuntu-24.04\n    timeout-minutes: 120",
     "    if: (success() || needs.image.result == 'failure') && github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')\n"
     "    runs-on: ubuntu-24.04\n    timeout-minutes: 120"),
    ("artefact image sur tout push",
     "        if: github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')\n        uses: actions/upload-artifact@",
     "        if: (github.event_name == 'push' || startsWith(github.ref, 'refs/tags/v'))\n        uses: actions/upload-artifact@"),
    ("artefact image : || true",
     "        if: github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')\n        uses: actions/upload-artifact@",
     "        if: github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v') || true\n        uses: actions/upload-artifact@"),
    ("artefact image malgré des tests en échec",
     "        if: github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')\n        uses: actions/upload-artifact@",
     "        if: ${{ !cancelled() && github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v') }}\n"
     "        uses: actions/upload-artifact@"),
    ("image dans l'artefact e2e", "            tests/out/\n", "            tests/out/\n            dist/osmose-vps-*\n"),
    ("dist/ dans l'artefact osmose-meta",
     "            dist/osmose-vps-${{ matrix.arch }}.sources.tsv\n          if-no-files-found: error\n          retention-days: 14",
     "            dist/osmose-vps-${{ matrix.arch }}.sources.tsv\n            ./dist/\n          if-no-files-found: error\n"
     "          retention-days: 14"),
    ("artefact d'image dans un autre job",
     "        run: sudo scripts/test-static.sh\n",
     "        run: sudo scripts/test-static.sh\n\n"
     "      - uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7.0.2\n"
     "        with:\n          name: x\n          path: dist/osmose-vps-amd64.qcow2\n"),
    ("continue-on-error sur les tests de bout en bout",
     "      - name: Tests de bout en bout (rapides)\n",
     "      - name: Tests de bout en bout (rapides)\n        continue-on-error: true\n"),
    ("continue-on-error sur le job image",
     "    runs-on: ${{ matrix.runner }}\n", "    runs-on: ${{ matrix.runner }}\n    continue-on-error: true\n"),
    ("tests de bout en bout sautés sur étiquette",
     "      - name: Tests de bout en bout (rapides)\n",
     "      - name: Tests de bout en bout (rapides)\n        if: github.ref_type != 'tag'\n"),
    ("tests Rust sautés sur étiquette",
     "      - name: Tests\n        if: ${{ !cancelled() }}",
     "      - name: Tests\n        if: ${{ !cancelled() && github.ref_type != 'tag' }}"),
    ("revérification désactivée dans release",
     "      - name: Revérifier les fichiers à publier (hors ligne)\n",
     "      - name: Revérifier les fichiers à publier (hors ligne)\n        if: false\n"),
    ("revérification sans effet (|| true)",
     'run: scripts/release-sources.sh verify "$RELEASE_DIR" "$TAG"\n\n      - name: État',
     'run: scripts/release-sources.sh verify "$RELEASE_DIR" "$TAG" || true\n\n      - name: État'),
    ("fetch sans --git", 'fetch --git "$RELEASE_DIR"', 'fetch "$RELEASE_DIR"'),
    ("jeton sur l'étape verify de release",
     "      - name: Revérifier les fichiers à publier (hors ligne)\n",
     "      - name: Revérifier les fichiers à publier (hors ligne)\n        env:\n          GH_TOKEN: ${{ github.token }}\n"),
    ("attestation d'un autre fichier",
     "          subject-checksums: release/SHA256SUMS\n",
     "          subject-checksums: release/SHA256SUMS\n          subject-path: dist/x\n"),
    ("uses: en style flux",
     "      - name: scripts/test-static.sh\n",
     "      - {uses: actions/cache@v4, with: {path: x, key: y}}\n\n      - name: scripts/test-static.sh\n"),
    ("commit du run non vérifié dans release", GUARD_RUN, "      - name: Fichiers vérifiés par release-sources"),
    ("lot de release non lié à release-sources",
     "      sums: ${{ steps.sums.outputs.sums }}", "      other: ${{ steps.sums.outputs.sums }}"),
    ("action tierce dans release",
     "      - name: Publier\n",
     "      - uses: actions/github-script@60a0d83039c74a4aee543508d2ffcb1c3799cdea # v7.0.1\n"
     "        with:\n          script: console.log(1)\n\n      - name: Publier\n"),
    ("écriture pour release-sources",
     "    permissions:\n      contents: read\n    # Empreinte",
     "    permissions:\n      contents: write\n    # Empreinte"),
    ("${{ }} dans un script",
     'run: scripts/release-sources.sh check "$RELEASE_DIR" "$TAG"',
     'run: scripts/release-sources.sh check "$RELEASE_DIR" "${{ github.ref_name }}"'),
]


def all_errors(text):
    wf = yaml.safe_load(text)
    if not isinstance(wf, dict):
        return ["workflow illisible"]
    return [e for check in CHECKS.values() for e in check(text, wf)]


def mutation_selftest(text):
    errs = []
    for label, old, new in MUTATIONS:
        if text.count(old) < 1:
            errs.append("altération « %s » inapplicable (workflow modifié : mettre à jour test-static.sh)" % label)
            continue
        try:
            accepted = not all_errors(text.replace(old, new, 1))
        except yaml.YAMLError:
            errs.append("altération « %s » : YAML invalide" % label)
            continue
        if accepted:
            errs.append("altération « %s » acceptée" % label)
    return errs


def main(argv):
    check, paths = argv[1], argv[2:]
    if check not in CHECKS or not paths:
        sys.exit("contrôle inconnu : " + check)
    errs = []
    for path in paths:
        with open(path, encoding="utf-8") as f:
            text = f.read()
        wf = yaml.safe_load(text)
        errs += CHECKS[check](text, wf if isinstance(wf, dict) else {})
        # Auto-test : chaque altération connue du workflow est refusée.
        if check == "publication" and not errs:
            errs += mutation_selftest(text)
            if not errs:
                print(len(MUTATIONS))
    if errs:
        sys.exit(" ; ".join(errs))


main(sys.argv)
PYEOF

# Actions tierces épinglées par empreinte de commit, étiquette en commentaire (« @<40 hex> # v1 »),
# et installations pip depuis git (mkosi) épinglées par commit : une étiquette ou une branche peut
# être déplacée. Avec PyYAML, chaque uses: lu dans le YAML (jobs et étapes) est aussi contrôlé :
# aucun n'échappe à la vérification ligne à ligne (écriture en flux « - {uses: …} »).
re_uses='^[[:space:]]*(-[[:space:]]+)?uses:'
re_pinned='^[[:space:]]*(-[[:space:]]+)?uses:[[:space:]]+[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@[0-9a-f]{40} # [^[:space:]]'
re_git="git\\+[a-z]+://[^[:space:]\"']+"
if [ "${#WF_FILES[@]}" -eq 0 ]; then
    fail "CI : aucun workflow dans .github/workflows"
else
    n_uses=$(grep -hE "$re_uses" "${WF_FILES[@]}" | grep -c "")
    uses_bad=$(grep -hE "$re_uses" "${WF_FILES[@]}" | grep -vE "$re_pinned")
    n_git=$(grep -hoE "$re_git" "${WF_FILES[@]}" | wc -l)
    git_bad=$(grep -hoE "$re_git" "${WF_FILES[@]}" | grep -vE '@[0-9a-f]{40}(#[^[:space:]]*)?$')
    yaml_bad=$(python3 -I "$TMP/ci_check.py" pins "${WF_FILES[@]}" 2>&1)
    yaml_rc=$?
    yaml_note=""
    if [ "$yaml_rc" = 77 ]; then
        yaml_bad=""
        yaml_note=" ; PyYAML absent : lecture ligne à ligne seulement"
    elif [ "$yaml_rc" = 0 ]; then
        yaml_bad=""
    fi
    if [ "$n_uses" -gt 0 ] && [ -z "$uses_bad" ] && [ -z "$git_bad" ] && [ -z "$yaml_bad" ]; then
        pass "CI : actions épinglées ($n_uses uses: par empreinte de commit, $n_git installation(s) git+ par commit$yaml_note)"
    else
        fail "CI : actions ou installations git+ non épinglées par commit : $(printf '%s\n%s\n%s' "$uses_bad" "$git_bad" "$yaml_bad" | sed 's/^[[:space:]]*//' | tr '\n' ' ')"
    fi
fi

ci_check() { # ci_check <permissions|publication> <libellé du PASS, @N@ = sortie du contrôle>
    local out rc
    out=$(python3 -I "$TMP/ci_check.py" "$1" "$WF" 2>&1)
    rc=$?
    if [ "$rc" = 77 ]; then
        skip "CI : $1 (PyYAML absent)"
    elif [ "$rc" = 0 ]; then
        pass "${2//@N@/$out}"
    else
        fail "CI : $1 : $(tr '\n' ' ' <<< "$out")"
    fi
}
ci_check permissions "CI : permissions minimales (contents: read ; écriture : wine-sources et release seulement ; aucune expression \${{ }} dans run: hors matrix.*)"
ci_check publication "CI : publication conditionnée (étiquette v*, jobs requis au vert sans échec toléré, HEAD = commit du run, lot lié à release-sources, verify → attestation → publication en dernier ; image en artefact sur étiquette seulement, si tout a réussi ; @N@ altérations du workflow refusées)"

# ------------------------------------------------------------------ release : auto-test

# Scripts de publication (scripts/release-sources.sh, release-publish.sh) sur des données
# synthétiques, avec un faux gh qui journalise ses appels : sans réseau, sans GitHub.
RST="$ROOT/scripts/release-selftest.sh"
if [ ! -f "$RST" ]; then
    fail "release : auto-test absent (scripts/release-selftest.sh)"
else
    rst_out=$(TMPDIR="$TMP" timeout 600 bash "$RST" 2>&1 </dev/null)
    rst_rc=$?
    rst_pass=$(grep -c '^PASS ' <<< "$rst_out")
    rst_skip=$(grep -c '^SKIP ' <<< "$rst_out")
    rst_fail=$(grep -c '^FAIL ' <<< "$rst_out")
    if [ "$rst_rc" = 0 ] && [ "$rst_fail" = 0 ] && [ "$rst_pass" -gt 0 ]; then
        pass "release : auto-test des scripts de publication ($rst_pass PASS, $rst_skip SKIP)"
    else
        fail "release : auto-test (code $rst_rc, $rst_pass PASS, $rst_fail FAIL)"
        # Ses échecs (les 20 premiers, tronqués), sinon la fin de sa sortie ; indentés pour ne
        # pas compter comme des vérifications de ce script.
        if [ "$rst_fail" -gt 0 ]; then
            grep '^FAIL ' <<< "$rst_out" | head -n 20
        else
            tail -n 5 <<< "$rst_out"
        fi | cut -c1-300 | sed 's/^/      /'
    fi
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
