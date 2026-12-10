#!/usr/bin/env bash
# shellcheck disable=SC2054  # options QEMU : les virgules ne séparent pas des éléments
# Démarre l'image Osmose dans QEMU comme un petit VPS (1 Gio, 2 vCPU).
#
# Usage : scripts/run-qemu.sh <amd64|arm64> [--detach] [--bios] [--keep-disk]
#         scripts/run-qemu.sh <amd64|arm64> --stop
#
#   --detach     en arrière-plan (QEMU -daemonize), console série dans le journal
#   --bios       amd64 : démarrage BIOS (SeaBIOS) au lieu d'UEFI (OVMF)
#   --keep-disk  réutiliser le disque de test existant au lieu d'en recréer un
#   --stop       arrêter la VM lancée avec --detach
#
# Le disque de la VM est une surcouche qcow2 (8 Gio) de dist/osmose-vps-<arch>.qcow2 :
# l'image construite n'est jamais modifiée. Fichiers dans tests/out/vm-<arch>/ :
#   disk.qcow2, seed.iso (NoCloud), id_ed25519 (clé SSH de test), qemu.pid, efivars.fd
# Console série : tests/out/serial-<arch>.log
#
# Redirections (hôte 127.0.0.1 -> invité) : tcp 2222 -> 22, udp 51820 -> 51820,
# tcp 13389 -> 3389. Variables : OSMOSE_VM_MEM (Mio, 1024), OSMOSE_VM_CPUS (2),
# OSMOSE_VM_DISK (8G), OSMOSE_IMAGE (image de base), OSMOSE_SSH_PUBKEY (clé à injecter).
set -euo pipefail

log() { printf '[qemu] %s\n' "$*" >&2; }
die() { printf '[qemu] ERREUR : %s\n' "$*" >&2; exit 1; }
usage() { echo "Usage : $0 <amd64|arm64> [--detach] [--bios] [--keep-disk] | --stop" >&2; exit 2; }

[ $# -ge 1 ] || usage
ARCH=$1
shift
case "$ARCH" in amd64 | arm64) ;; *) usage ;; esac

DETACH=0 BIOS=0 KEEP=0 STOP=0
for opt in "$@"; do
    case "$opt" in
        --detach) DETACH=1 ;;
        --bios) BIOS=1 ;;
        --keep-disk) KEEP=1 ;;
        --stop) STOP=1 ;;
        *) usage ;;
    esac
done

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
OUT="$ROOT/tests/out"
VMDIR="$OUT/vm-$ARCH"
PIDFILE="$VMDIR/qemu.pid"
SERIAL="$OUT/serial-$ARCH.log"
mkdir -p "$VMDIR"

vm_running() {
    [ -f "$PIDFILE" ] || return 1
    local pid
    pid=$(cat "$PIDFILE" 2>/dev/null) || return 1
    [[ $pid =~ ^[0-9]+$ ]] || return 1
    kill -0 "$pid" 2>/dev/null && grep -qa qemu-system "/proc/$pid/cmdline" 2>/dev/null
}

if [ "$STOP" = 1 ]; then
    if vm_running; then
        pid=$(cat "$PIDFILE")
        log "arrêt de la VM (pid $pid)"
        kill "$pid"
        for _ in $(seq 1 30); do
            kill -0 "$pid" 2>/dev/null || break
            sleep 1
        done
        kill -9 "$pid" 2>/dev/null || true
    fi
    rm -f "$PIDFILE"
    exit 0
fi

vm_running && die "une VM $ARCH tourne déjà (pid $(cat "$PIDFILE")) ; arrêt : $0 $ARCH --stop"

MEM=${OSMOSE_VM_MEM:-1024}
CPUS=${OSMOSE_VM_CPUS:-2}
DISK_SIZE=${OSMOSE_VM_DISK:-8G}
[[ $MEM =~ ^[0-9]+$ ]] || die "OSMOSE_VM_MEM invalide"
[[ $CPUS =~ ^[0-9]+$ ]] || die "OSMOSE_VM_CPUS invalide"
[[ $DISK_SIZE =~ ^[0-9]+[MG]$ ]] || die "OSMOSE_VM_DISK invalide"

BASE=${OSMOSE_IMAGE:-$ROOT/dist/osmose-vps-$ARCH.qcow2}
[ -f "$BASE" ] || die "image introuvable : $BASE (lancer scripts/build.sh $ARCH)"
BASE=$(readlink -f "$BASE")
case "$BASE" in
    *.qcow2) BASE_FMT=qcow2 ;;
    *.raw) BASE_FMT=raw ;;
    *) die "format d'image inconnu : $BASE" ;;
esac

# --------------------------------------------------------------- disque et seed

DISK="$VMDIR/disk.qcow2"
if [ "$KEEP" = 1 ] && [ -f "$DISK" ]; then
    log "réutilisation de $DISK"
else
    rm -f "$DISK" "$VMDIR/known_hosts" "$VMDIR/efivars.fd"
    qemu-img create -q -f qcow2 -F "$BASE_FMT" -b "$BASE" "$DISK" "$DISK_SIZE"
fi

KEY="$VMDIR/id_ed25519"
if [ ! -f "$KEY" ]; then
    ssh-keygen -q -t ed25519 -N '' -C "osmose-e2e" -f "$KEY"
fi
chmod 0600 "$KEY"
PUBKEY=${OSMOSE_SSH_PUBKEY:-$KEY.pub}
SEED="$VMDIR/seed.iso"
if [ "$KEEP" = 0 ] || [ ! -f "$SEED" ]; then
    "$ROOT/scripts/seed-nocloud.sh" "$VMDIR/seed" "$PUBKEY" >/dev/null
    mv "$VMDIR/seed/seed.iso" "$SEED"
fi

# --------------------------------------------------------------- machine

ACCEL=(-accel tcg,thread=multi)
CPU=max
if [ "$ARCH" = amd64 ]; then
    # Émulation x86-64 (TCG) : sans SMAP. QEMU 8 émule l'instruction IRET exécutée en mode
    # utilisateur avec des accès mémoire « noyau », que SMAP refuse : Wine (qui revient de ses
    # appels système par iretq) y plante (Oops du noyau invité, wineboot tué). Matériel réel
    # et KVM : non concernés.
    CPU=max,smap=off
fi
if [ -w /dev/kvm ]; then
    host=$(uname -m)
    if { [ "$ARCH" = amd64 ] && [ "$host" = x86_64 ]; } || { [ "$ARCH" = arm64 ] && [ "$host" = aarch64 ]; }; then
        ACCEL=(-accel kvm)
        CPU=host
    fi
fi

FIRMWARE=()
NIC=virtio-net-pci,netdev=n0
case "$ARCH" in
    amd64)
        QEMU=qemu-system-x86_64
        MACHINE=(-machine q35)
        if [ "$BIOS" = 0 ]; then
            code=/usr/share/OVMF/OVMF_CODE_4M.fd
            vars=/usr/share/OVMF/OVMF_VARS_4M.fd
            if [ ! -f "$code" ] || [ ! -f "$vars" ]; then die "OVMF introuvable (paquet ovmf)"; fi
            [ -f "$VMDIR/efivars.fd" ] || cp "$vars" "$VMDIR/efivars.fd"
            FIRMWARE=(-drive "if=pflash,format=raw,unit=0,readonly=on,file=$code"
                -drive "if=pflash,format=raw,unit=1,file=$VMDIR/efivars.fd")
        fi
        ;;
    arm64)
        QEMU=qemu-system-aarch64
        MACHINE=(-machine virt,gic-version=max)
        [ "$BIOS" = 0 ] || die "--bios n'existe que pour amd64"
        code=/usr/share/AAVMF/AAVMF_CODE.no-secboot.fd
        [ -f "$code" ] || code=/usr/share/AAVMF/AAVMF_CODE.fd
        vars=/usr/share/AAVMF/AAVMF_VARS.fd
        if [ ! -f "$code" ] || [ ! -f "$vars" ]; then die "AAVMF introuvable (paquet qemu-efi-aarch64)"; fi
        [ -f "$VMDIR/efivars.fd" ] || cp "$vars" "$VMDIR/efivars.fd"
        FIRMWARE=(-drive "if=pflash,format=raw,unit=0,readonly=on,file=$code"
            -drive "if=pflash,format=raw,unit=1,file=$VMDIR/efivars.fd")
        # Sans ROM d'option réseau (efi-virtio.rom, paquet ipxe-qemu, que qemu-system-arm ne
        # fait que recommander : absent des exécuteurs ARM de la CI) : AAVMF a son propre pilote
        # virtio-net, et la VM démarre sur son disque, jamais par le réseau.
        NIC+=,romfile=
        ;;
esac
command -v "$QEMU" >/dev/null 2>&1 || die "$QEMU introuvable"

NET="user,id=n0,hostname=osmose-test"
NET+=",hostfwd=tcp:127.0.0.1:${OSMOSE_SSH_PORT:-2222}-:22"
NET+=",hostfwd=udp:127.0.0.1:${OSMOSE_WG_PORT:-51820}-:51820"
NET+=",hostfwd=tcp:127.0.0.1:${OSMOSE_RDP_PORT:-13389}-:3389"

args=(
    "${MACHINE[@]}" "${ACCEL[@]}" -cpu "$CPU" -smp "$CPUS" -m "$MEM"
    "${FIRMWARE[@]}"
    -drive "if=none,id=disk0,file=$DISK,format=qcow2,discard=unmap"
    -device virtio-blk-pci,drive=disk0,bootindex=0
    -drive "if=none,id=seed0,file=$SEED,format=raw,readonly=on"
    -device virtio-blk-pci,drive=seed0
    -netdev "$NET" -device "$NIC"
    -device virtio-rng-pci
    -nodefaults -display none -vga none
)

: > "$SERIAL"
log "démarrage $ARCH ($( [ "${ACCEL[1]}" = kvm ] && echo KVM || echo TCG ), ${MEM} Mio, $CPUS vCPU) ; console : ${SERIAL#"$ROOT"/}"
if [ "$DETACH" = 1 ]; then
    rm -f "$PIDFILE"
    "$QEMU" "${args[@]}" \
        -chardev "file,id=ser0,path=$SERIAL" -serial chardev:ser0 \
        -monitor none -daemonize -pidfile "$PIDFILE"
    log "VM en arrière-plan (pid $(cat "$PIDFILE")) ; SSH : ssh -i $KEY -p ${OSMOSE_SSH_PORT:-2222} osmose@127.0.0.1"
else
    exec "$QEMU" "${args[@]}" \
        -chardev "stdio,id=ser0,logfile=$SERIAL" -serial chardev:ser0 \
        -monitor none -pidfile "$PIDFILE"
fi
