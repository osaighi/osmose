# Osmose VPS image (mkosi)

Build: `sudo env OSMOSE_STRICT=1 scripts/build.sh <amd64|arm64>` (the `.deb` packages from
`packaging/`, then `mkosi -C image build`). Output: `dist/osmose-vps-<arch>.raw`,
`dist/osmose-vps-<arch>.qcow2` (compressed, with its `.sha256`),
`dist/osmose-vps-<arch>.manifest.json` (the image's packages and versions) and
`dist/osmose-vps-<arch>.sources.tsv` (the source package of each installed package, with its
`Built-Using`; `scripts/release-sources.sh` uses it to publish the matching Debian sources with
the image). The build fails if the manifest or the source list is missing. Latest measurements,
on the development machine without KVM: amd64 in 324 s (raw: 794 MiB used, qcow2: 325.5 MiB),
arm64 in 1,602 s while an amd64 e2e test was running (797 MiB, 314.4 MiB). For arm64 from an
x86-64 host, see `scripts/arm64-sysroot.sh` and `OSMOSE_ARM64_SYSROOT`.

Tests: `sudo scripts/test-static.sh` (no VM: shellcheck, nftables, RDP probe, apply-desktop,
sudo, `osmose-passwd`, dpkg diversions, systemd units, publishing, licenses, `dist/` packages
up to date), `sudo scripts/test-e2e.sh <arch> [--quick] [--sections …]` (QEMU VM: boot,
security, budgets, RDP, desktop, Wine, AI account). Manual start:
`scripts/run-qemu.sh <arch> [--detach] [--bios] [--keep-disk]` (stop: `--stop`), then
`ssh -i tests/out/vm-<arch>/id_ed25519 -p 2222 osmose@127.0.0.1`. Without KVM, QEMU 8.x
mis-emulates an instruction when SMAP protection is active, which killed Wine: `run-qemu.sh`
therefore starts amd64 with `-cpu max,smap=off` under emulation (no effect on a real server).

## Contents of this directory

| File | Role |
|---|---|
| `mkosi.conf` | Debian 13 "trixie", GPT disk, grub, packages (no Recommends, no documentation), files to exclude. |
| `mkosi.conf.d/10-x86-64.conf`, `10-arm64.conf` | `linux-image-cloud-*` kernel, grub BIOS+UEFI (amd64) or UEFI (arm64), consoles, local packages from `dist/pkgs-<arch>/`. |
| `repart/<arch>/` | partitions: 512 MiB ESP (grub, kernels), 1 MiB "BIOS boot" (amd64), ext4 root shrunk to its contents (`Minimize=guess`). |
| `mkosi.skeleton/` | the image's APT sources (HTTPS, no `deb-src`). |
| `mkosi.sandbox/` | APT sources used during the build (same repositories; they replace the ones mkosi generates). |
| `mkosi.postinst.chroot` | fr/en languages, locked root, check of `/etc/nftables.conf`, udev hardware database compiled into `/usr/lib/udev/hwdb.bin` (nothing to recompile on first boot), Debian initrd handed to mkosi, source package list (`osmose-vps-<arch>.sources.tsv`, see below). |
| `mkosi.finalize` | cleanup: translations other than fr/en, documentation, caches, everything machine-specific (keys, identifiers). |

## Source package list

`mkosi.postinst.chroot` reads the image's own dpkg database with `dpkg-query` and writes
`osmose-vps-<x86-64|arm64>.sources.tsv` to mkosi's output directory; `scripts/build.sh` copies it
to `dist/osmose-vps-<arch>.sources.tsv`. One line per package, no header, 8 tab-separated
columns: `db:Status-Status`, `Package`, `Architecture`, `Version`, `source:Package`,
`source:Version`, `Built-Using`, `Osmose-Sources` (digest of the Rust sources of the `osmose`
package, empty for the other packages). The list is written before mkosi records its manifest,
and no package is installed or removed in between as long as `RemovePackages=` stays unset:
`scripts/release-sources.sh check` requires both lists to match. `Built-Using` is needed because
some sources appear only there: the kernel packages, for instance, come from `linux-signed-*`
and name the `linux` source they were built from in that field.

## Boot and kernels

- grub is installed on the ESP (FAT) and reads only the ESP: kernels and initrds are in
  `/osmose-vps/` on the ESP, the menu in `/grub/grub.cfg`.
- The initrd is Debian's (`initramfs-tools`, `MODULES=most`, xz), generated during the build
  and handed to mkosi through `$ARTIFACTDIR/io.mkosi.initrd`. mkosi 25 always adds a
  `kernel-modules.initrd` to type 1 entries: it is reduced to metadata
  (`KernelModulesInitrdExclude=.*`).
- Kernel updates: the Debian packages install into `/boot` (root partition); the hooks
  `/etc/kernel/postinst.d/zz-osmose-esp`, `/etc/kernel/postrm.d/zz-osmose-esp` and
  `/etc/initramfs/post-update.d/zz-osmose-esp` (package `osmose-base`) call
  `/usr/libexec/osmose/update-esp`, which mounts the ESP, copies the kernels and initrds to it,
  removes uninstalled kernels (never the running one) and regenerates the menu (newest by
  default, the previous one as fallback), keeping the kernel command line.
- Command line: `tty0` + serial consoles, `transparent_hugepage=never` (otherwise khugepaged
  reserves ~45 MiB of `min_free_kbytes` on a 1 GiB VPS).

## First boot

cloud-init (NoCloud, ConfigDrive, OpenStack, EC2…; network rendered by systemd-networkd) creates
the `osmose` user (the provider's SSH keys, locked password) and grows the root filesystem
(`growpart` + `resize2fs`). `osmose-firstboot.service` then generates the host SSH keys, the
xrdp ECDSA P-256 TLS certificate, the WireGuard keys (`wg0`, `10.77.0.1/24`), the broker's
nftables fragment and, last, `/var/lib/osmose/agent-host-id` (no trailing newline), then prints
a banner on the serial console: the SHA-256 fingerprints of the ED25519 and ECDSA SSH keys
(after cloud-init has created them) and of the RDP certificate, to compare on the first
connection. The message can be read later with `journalctl -u osmose-firstboot`.

The home directory of new accounts comes from `/etc/skel` (package `osmose-base`): the data
folders `Documents`, `Téléchargements`, `Bureau`, `Images`, `Musique`, `Vidéos` (French names for
Documents, Downloads, Desktop, Pictures, Music, Videos), declared in `~/.config/user-dirs.dirs`
(Wine places the user's Windows folders in them).

## sudo and the first password

The `osmose` account runs the graphical session, `osmosed` and the Windows applications
(isolated by bubblewrap, but this sandbox can be disabled in `/etc/osmose/osmose.toml`): it does
**not** have passwordless `sudo`. cloud-init writes no rule (`sudo: null` in
`cloud.cfg.d/50-osmose.cfg`, which replaces Debian's default `NOPASSWD:ALL`); `sudo` goes
through the `sudo` group and asks for the password. Osmose's system actions go through
`osmose-broker`.

The account is created without a password (key-based SSH). The first one is set over SSH with
`sudo osmose-passwd`: it is the only passwordless sudo command (`/etc/sudoers.d/50-osmose`,
members of `osmose-admin`, no arguments). The script acts only on the calling account and
refuses as soon as a password exists: a program in the session cannot use it to replace the
password. After that: `passwd`.

## Design choices and known limitations

- Configuration files of other packages (xrdp, nftables, openbox, tint2): replaced with
  `dpkg-divert` in `osmose-base` (xrdp reads no drop-in directory and `xrdp-chansrv` reads
  `/etc/xrdp/sesman.ini` from a hard-coded path); the originals stay as `.distrib` and come
  back when `osmose-base` is purged. The `preinst` handles the two cases where dpkg would
  otherwise lose either the Debian version or ours (owner unpacked but not yet configured, as
  during the build; owner already configured): see its comments, `scripts/test-static.sh`
  (throwaway dpkg database, three installation orders) and the check in
  `mkosi.postinst.chroot`, which fails the build if a `.distrib` is missing.
- APT lists are not included in the image: `apt-get update` is needed before any
  installation. They stay compressed, without translations or `srcpkgcache.bin`
  (`/etc/apt/apt.conf.d/51-osmose-lists`): without this, the first `apt-get update` on a VPS
  added ~200 MiB to `/`. `scripts/test-e2e.sh` measures the disk after an `apt-get update`
  (`disk.apt-update`).
- `xserver-xorg-core` (required by xorgxrdp) depends on Mesa, and therefore on LLVM: it is the
  largest item in the image (`libllvm19` and `mesa-libgallium`, about 165 MiB installed). See
  `scripts/test-e2e.sh` (base section) for the list of the largest packages.
- The udev hardware database is compiled at build time: without this, the first boot compiled
  it into `/etc` (13 MiB), which exceeded the 90 s timeout under arm64 emulation and would have
  masked updates to `/usr/lib/udev/hwdb.bin`.
