# Osmose

**An ultra-light, AI-driven Linux system for your VPS.** Osmose is based on Debian 13 ("trixie").
It runs Linux (apt) and Windows (Wine, on demand) applications in a graphical desktop that you open
remotely through an encrypted tunnel. It works on both amd64 and arm64. An AI assistant, linked to
**your own account**, adapts the system to your needs and operates it for you, never changing anything
without your consent.

> **Status: milestone 1 in progress**, amd64 / arm64 VPS image. This is not a stable release yet.
> Images are published in [Releases](https://github.com/osaighi/osmose/releases) for `vX.Y.Z`
> version tags, as pre-releases while the version is 0.x; none has been published yet. See
> [Project status](#project-status).

## Why "Osmose"?

**OS** + **osmose** (French for "osmosis"). In biology, osmosis is the passage through a thin,
semi-permeable membrane that only lets through what should get through. Osmose aims to be that
membrane:

- **between you and the AI**: the assistant understands what you want and acts, but only through a
  closed catalog of typed, validated actions; you confirm the ones that modify the system, one by
  one. Nothing the model produces is executed as a shell command;
- **between Windows and Linux**: applications from both worlds are installed and launched the same
  way;
- **between x86 and ARM**: the same system exists for Intel/AMD and Ampere/Graviton VPSes, with one
  image per architecture. On ARM, x86 Windows programs are emulated (Hangover).

## Philosophy

- **Light first.** RAM, disk and image size have budgets measured by the tests
  ([Budgets](#resource-budgets)). Heavy components (Wine, applications) are installed only on
  demand.
- **The AI proposes, you decide.** Every action that modifies the system goes through a confirmation
  that Osmose displays itself, and the summary comes from the typed action, not from the model's
  text. The model has no shell.
- **Your account, your bill.** Osmose does not resell, pay for or broker any AI usage. You link your
  own account through each provider's official flow. Requests go straight from your machine to the
  provider, with no Osmose server in between.
- **Secure by default.** Only SSH (keys only) and WireGuard listen on the Internet. The remote
  desktop is reachable only through the tunnel. No passwordless `sudo` (the only exception:
  `sudo osmose-passwd`, which sets the first password and refuses to replace an existing one).
  Windows programs run in a sandbox.
- **Debian, simply.** Standard Debian packages, automatic Debian security updates. The Osmose layer
  fits in two packages (`osmose`, `osmose-base`).

## Features

- **Lightweight remote desktop**: Xorg + xorgxrdp, Openbox, tint2, PCManFM, LXTerminal.
- **Secure remote access**: WireGuard tunnel (QR code for phones), then RDP over TLS 1.3 with PAM
  authentication and a group check. Devices can be revoked, and SSH can be restricted to the tunnel
  (`osm remote lockdown on`).
- **Built-in AI assistant** (`Super+Space`, or `osm ask` in a terminal). It has 21 typed tools:
  system status, package search and installation, Windows applications, journal, services, remote
  devices, language, time zone, keyboard, cleanup, desktop preferences.
- **Personalized onboarding**: a short conversation on first launch sets the theme, text size and
  favorites, and can suggest applications. What the assistant remembers about you is subject to your
  approval.
- **Linux applications**: packages from Debian's `main` section (`osm app install gimp`, or by asking
  the assistant).
- **Windows applications on demand**: on amd64, Debian's Wine, 32- and 64-bit programs (the i386
  architecture is enabled only when Wine is installed); on arm64, Hangover (Wine + FEX/Box64),
  verified only under emulation. Each program runs in a **sandbox** (bubblewrap) that shows it only
  your data folders: your keys, credentials, settings and the system buses stay invisible to it. A
  shared prefix template limits the disk cost to a few MiB per application. AI-assisted fixes are
  taken from a closed list. See [Windows applications](#windows-applications).
- **Five ways to link an AI account**: ChatGPT, Claude subscription, Claude Console, OpenAI API key,
  Anthropic API key ([details](#linking-an-ai-account)).
- **`osm` command-line tool**: AI account, assistant, applications, remote access, profile,
  diagnostics (`osm doctor`).
- **Built for small VPSes**: zram swap, capped journal, compressed APT lists, no superfluous
  documentation or "recommended" packages, automatic security updates (Debian-Security origin
  only).
- **amd64** (BIOS and UEFI boot) and **arm64** (UEFI).

## Project status

**Milestone 1: amd64 / arm64 VPS image (in progress).**

| | Status |
|---|---|
| Boot, cloud-init, first boot: SSH keys, WireGuard, RDP certificate and machine ID generated on the machine, nothing baked into the image | ✅ verified (amd64, arm64) |
| Serial console banner: IP address, fingerprints of the SSH keys (ED25519, ECDSA) and of the RDP certificate | ✅ verified (amd64, arm64) |
| Key-only SSH, root locked, firewall (RDP unreachable outside the tunnel) | ✅ verified (amd64, arm64) |
| No passwordless `sudo`; first password via `sudo osmose-passwd` | ✅ verified (amd64, arm64) |
| RDP: TLS 1.3 only (TLS 1.2 and legacy RDP security refused), ECDSA certificate | ✅ verified through an SSH tunnel (amd64, arm64) |
| RDP session (PAM, `osmose-remote` group), desktop, `osmose-shell` and access gate | ✅ verified (amd64); ⏳ arm64 not tested |
| WireGuard server `wg0` active; adding a device with `osm remote add-device` | ✅ verified (amd64, arm64) |
| RAM, disk and qcow2 budgets | ✅ met (see [Budgets](#resource-budgets)) |
| Wine on amd64 (Debian's Wine 10.0): `osm wine install`, 32- and 64-bit programs, sandbox (30 isolation checks per probe program) | ✅ verified in a VM |
| Wine on arm64 (Hangover 11.0): `osm wine install`, 32- and 64-bit programs, sandbox (30 isolation checks per probe program) | ✅ verified in an emulated VM; the first prefix preparation takes about 13 min there ([details](docs/applications-windows.md#arm64--préparation-du-préfixe)). ⚠️ x86-64 programs display incomplete text there (empty `printf` arguments, missing numbers); the files they write are correct |
| Graphical interface: access gate, assistant, confirmations, ChatGPT elements | ✅ implemented; verified under Xvfb with a simulated agent, and the access gate in a real RDP session (amd64) |
| AI account linking | ⚠️ implemented and tested against simulated servers and tools; not yet with real accounts |
| Real end-to-end WireGuard tunnel (client → RDP) | ⚠️ not tested automatically: the test host has no WireGuard module |
| Real arm64 machine (Ampere, Graviton…) | ⚠️ not tested: arm64 has only run in QEMU, under emulation |
| Published images (*Releases*: checksums, manifests, provenance, corresponding sources) | ⚠️ automated by CI for `vX.Y.Z` tags; no version published yet |
| Osmose apt repository and Osmose package updates, Secure Boot | ⏳ upcoming ([roadmap](docs/feuille-de-route.md)) |

"Verified" means: `scripts/test-e2e.sh` passes in QEMU **without hardware acceleration** (1 GiB VM,
2 vCPUs). Last verification, on images built with `OSMOSE_STRICT=1` and fresh VMs:

- amd64, all sections: **61 PASS / 0 FAIL / 2 SKIP** (SKIP: real WireGuard tunnel, real AI
  accounts);
- arm64, `--quick`: **38 PASS / 0 FAIL / 1 SKIP** (real WireGuard tunnel);
- arm64, `base` and `wine` sections: **40 PASS / 0 FAIL / 1 SKIP** (real WireGuard tunnel),
  including the Hangover installation and the four Windows test programs: hello32, hello64 and the
  two probes probe32/probe64 (30 isolation checks each).

Without a VM: `cargo test --workspace` (437 tests) and `sudo scripts/test-static.sh` (37 checks)
pass.

## Architecture

```
  Your computer / phone                                         Your admin workstation
  ┌─────────────────────────────────────────────┐               ┌──────────────────────────┐
  │ WireGuard ──▶ RDP client (to 10.77.0.1)     │               │ ssh osmose@IP (keys)     │
  └──────────────────────┬──────────────────────┘               └────────────┬─────────────┘
                         │ UDP 51820                                         │ TCP 22
═════════════════════════╪═══════════════ Internet ══════════════════════════╪═══════════════
  Osmose VPS (Debian 13) │  nftables: everything is dropped except 22/tcp and 51820/udp;
                         ▼  3389/tcp is accepted only from wg0
  wg0 10.77.0.1 ──▶ xrdp (TLS 1.3, PAM, group osmose-remote) ───▶ Xorg/xorgxrdp
                                                                    openbox + tint2
                                                                    osmose-shell (access gate,
                                                                      assistant, confirmations)
                                                                         │ session D-Bus
  osm (CLI) ───────────── session D-Bus ──────────────────────▶  osmosed (AI agent) ──HTTPS──▶ AI provider
                                                                   │   ▲      (OpenAI / Anthropic)
           claude -p (official Claude Code, unmodified) ◀─launches─┘   │
                 └──stdio MCP──▶ osmose-mcp ──── D-Bus ────────────────┤
                                 osmose-winrun (Windows apps) ─────────┘
                                   └─ bubblewrap: Windows program, no D-Bus
                                                                         │ system D-Bus + polkit
                                                       osmose-broker (root): typed actions,
                                                       revalidated, authorized, logged
                                                                         │ no shell
                                                       apt · WireGuard · nftables · systemd · Wine
```

| Component | Role |
|---|---|
| `osmose-proto` | Shared contracts: paths, D-Bus interfaces, broker actions, tool catalog, profile, Wine fixes |
| `osmose-ai` | AI providers, OAuth/PKCE, SSE streams, tool loop, credential storage |
| `osmosed` | Session AI agent (`org.osmose.Assistant1`): conversations, confirmations, local tools |
| `osmose-broker` | Root service (`org.osmose.Broker1`), started on demand: the only entry point to system actions |
| `osmose-mcp` | MCP server launched by Claude Code: exposes the same tool catalog, same confirmations |
| `osmose-shell` | Graphical interface: access gate, assistant, dialogs |
| `osmose-winrun` | Windows application launcher: sandbox, prefixes, recipes, diagnostics |
| `osm` | Command-line tool |

All contracts between components, and the known residual risks, are described in
[docs/architecture.md](docs/architecture.md). The code in `crates/osmose-proto` is authoritative.

## Quick start on a VPS

**You need** a VPS with at least **1 GiB of RAM** (2 GiB recommended for Windows applications) and
10 GB of disk (Wine and its prefix take about 3 GiB more on amd64 and 4.2 GiB on arm64, see
[Budgets](#resource-budgets)). The hosting provider must accept a custom image (qcow2 or raw) or
offer a rescue mode. You also need an SSH key. On arm64, the VPS must boot in UEFI mode. On amd64,
both BIOS and UEFI work.

### 1. Get the image

- **Download** `osmose-vps-<arch>.qcow2` and its `.sha256` file from the repository's
  [*Releases*](https://github.com/osaighi/osmose/releases). CI publishes them for each version tag
  `vX.Y.Z`, only after the build and the end-to-end tests pass on both architectures, together with
  their corresponding sources (see [License](#license)). `0.x` versions and release candidates
  (`vX.Y.Z-rc.N`) are *pre-releases*: GitHub's "latest release" skips them, so always name the
  version. **No version has been published yet**: in the meantime, build the image (see below). CI
  offers the images as *Actions* artifacts only on version-tag runs whose build and tests passed,
  for one day, to hand them to the publishing job: they contain GPL-licensed packages and are only
  published with their sources.

  From the release page in a browser, or with the [GitHub CLI](https://cli.github.com) (replace
  `vX.Y.Z` with the version), then verify the checksum:
  ```sh
  gh release download vX.Y.Z --repo osaighi/osmose -p 'osmose-vps-amd64.qcow2*'
  sha256sum -c osmose-vps-amd64.qcow2.sha256
  ```
  Optionally, verify the image's provenance (built by this repository's workflow, at this tag,
  from the commit given in the release notes):
  ```sh
  gh attestation verify osmose-vps-amd64.qcow2 --repo osaighi/osmose \
      --cert-identity https://github.com/osaighi/osmose/.github/workflows/build.yml@refs/tags/vX.Y.Z \
      --source-digest <commit> --deny-self-hosted-runners
  ```
- **or build** the image yourself (see [Building from source](#building-from-source)).

### 2. Create the VPS from the image

- **Custom image**: upload the `.qcow2` to your provider's "custom images" area. If the provider
  requires the raw format, convert it first:
  `qemu-img convert -O raw osmose-vps-amd64.qcow2 osmose-vps-amd64.raw`. On an OpenStack cloud:
  ```sh
  openstack image create --disk-format qcow2 --container-format bare \
      --file osmose-vps-amd64.qcow2 osmose-vps-amd64
  ```
- **Rescue mode** (if the provider does not accept custom images): boot the VPS in rescue mode,
  then write the image to its disk. **This erases the whole disk.**
  ```sh
  lsblk                                    # find the VPS disk, e.g. /dev/sda
  qemu-img convert -p -O raw osmose-vps-amd64.qcow2 /dev/sda && sync
  ```
- **SSH key**: enter your public key in the provider's "SSH keys" field. cloud-init gives it to the
  `osmose` user. If your provider accepts *user-data*:
  ```yaml
  #cloud-config
  ssh_authorized_keys:
    - ssh-ed25519 AAAA… you@computer
  ```
  cloud-init recognizes NoCloud, ConfigDrive, OpenStack, EC2, Hetzner, DigitalOcean, Vultr and
  Scaleway metadata. Without any of these sources, the `osmose` user gets no key.
- On first boot (one to two minutes), the root filesystem grows to the size of the disk. The
  machine's keys and certificates are then generated. The **serial console** (the provider's web
  console) shows a banner with the IP address and the SHA-256 fingerprints of the SSH keys (ED25519,
  ECDSA) and of the RDP certificate.

### 3. Connect and authorize a device

```sh
ssh osmose@VPS_IP                     # compare the fingerprint shown with the one in the banner
osm remote add-device laptop          # shows the WireGuard configuration and a QR code
sudo osmose-passwd                    # first password (desktop and sudo); osm offers it too
```

The account has no password at first and `sudo` requires one: `sudo osmose-passwd` (no arguments, at
least 10 characters) is the only command allowed until then. To change it later: `passwd`.

`osm remote add-device laptop -o laptop.conf` also saves the configuration (mode 0600). Fetch it
with `scp osmose@VPS_IP:laptop.conf .`, then delete it from the server. This file contains the
device's private key.

### 4. Open the desktop

1. Import the configuration into the **WireGuard** app on your device, or scan the QR code, then
   activate the tunnel.
2. Open an **RDP client** to **`10.77.0.1`**: *Remote Desktop Connection* or *Windows App* on
   Windows, *Windows App* on macOS, iOS and Android, Remmina or `xfreerdp3` on Linux. User
   `osmose`, with the password chosen in step 3.
3. The certificate is self-signed. Compare its SHA-256 fingerprint with the one in the banner, or
   with `sudo openssl x509 -noout -fingerprint -sha256 -in /etc/xrdp/cert.pem`.

The step-by-step guide for each system, and troubleshooting, are in
[docs/acces-distant.md](docs/acces-distant.md).

### 5. Link your AI account and lock down SSH

- On your first desktop session, the **access gate** asks you to link an AI account. Over SSH, the
  command is `osm login chatgpt` (or `claude`, `claude-console`, `openai`, `anthropic`). See
  [Linking an AI account](#linking-an-ai-account).
- Once the tunnel is confirmed to work, restrict SSH to the tunnel with `osm remote lockdown on`.
  SSH then remains reachable at `ssh osmose@10.77.0.1`, with the tunnel up. Osmose refuses the
  lockdown as long as no device has connected through the tunnel.

## Linking an AI account

Osmose requires an AI account: the assistant is at the heart of the system. You link **your**
account, and billing happens **directly** between you and the provider. **One account per person.**

| Mode (label in Osmose) | Command | Billing (to you, by the provider) | Compliance notes |
|---|---|---|---|
| **"Continuer avec ChatGPT"** (Continue with ChatGPT) | `osm login chatgpt` | Included in your eligible ChatGPT plan, within its limits. With Plus, the 5-hour limit is shared among all applications that use the plan. Tracking: [chatgpt.com/settings/usage](https://chatgpt.com/settings/usage) | Official "Sign in with ChatGPT" flow for self-hosted open-source applications (preview). Host identifier unique to each VPS. No paid or hosted offering without OpenAI's agreement |
| **"Claude (abonnement Pro/Max)"** (Claude, Pro/Max subscription) | `osm claude install` then `osm login claude` | Your Claude subscription, within its limits (ordinary individual use) | Official Claude Code binary, **unmodified** (version 2.1.257 or later), installed by Anthropic's script. Sign-in through Anthropic's flow (`claude auth login`). Osmose never reads your Claude credentials |
| **"Claude (compte Console, facturation à l'usage)"** (Claude, Console account, usage-based billing) | `osm claude-console install` then `osm login claude-console` | Usage-based, on your Claude Console organization | Official `ant` tool (`ant auth login --no-browser`), downloaded from its GitHub releases, SHA-256 checksum verified |
| **"Clé API OpenAI"** (OpenAI API key) | `osm login openai` | Usage-based, on your OpenAI Platform account | Your key, entered masked, never on the command line, stored with mode 0600 |
| **"Clé API Anthropic"** (Anthropic API key) | `osm login anthropic` | Usage-based, on your Anthropic account | Same |

- `osm status` shows the active account, `osm use <provider>` switches between accounts that are
  already linked, and `osm logout [provider]` unlinks an account (with remote revocation where it
  exists).
- The interface always shows the account mode ("Forfait ChatGPT" (ChatGPT plan), "Abonnement Claude
  Pro/Max" (Claude Pro/Max subscription), "… · facturation à l'usage" (… · usage-based billing)).
  With ChatGPT, it reminds you below the input box that the plan is being used, offers "Gérer
  l'utilisation" (Manage usage) and clearly reports when a limit is reached.
- **On a VPS**, the ChatGPT sign-in redirects back to `127.0.0.1`: use
  `ssh -N -L 1455:127.0.0.1:1455 osmose@VPS_IP`, paste the redirect URL, or import credentials
  (`osm login chatgpt --import <file>`). See
  [docs/acces-distant.md](docs/acces-distant.md#connexion-chatgpt-depuis-un-vps).
- The exact rules of each provider, with their sources, and the actions they require from the
  maintainers are in [docs/conformite-ia.md](docs/conformite-ia.md).

## Windows applications

Wine is not in the image: it is installed once, on demand, by the broker (with your confirmation).

```sh
osm wine install                                  # or ask the assistant to do it
osmose-winrun run ~/Téléchargements/setup.exe     # or double-click the .exe / .msi
osmose-winrun list                                # known applications
```

- **amd64**: Debian's Wine 10.0, 32- and 64-bit programs. The i386 architecture, needed for 32-bit
  programs, is enabled only when Wine is installed.
- **arm64**: Hangover 11.0 (native ARM64 Wine, x86 code emulated by FEX or Box64), 32- and 64-bit
  programs. Verified only in an emulated VM, where the first launch, including prefix preparation,
  took about 14 minutes; not yet tried on a real arm64 machine (see
  [Project status](#project-status)).
- **Sandbox**: each Wine process runs in bubblewrap, without D-Bus, with an **allowlisted**
  home directory. The program sees only your data folders (`Documents`, `Téléchargements`, `Bureau`,
  `Images`, `Musique`, `Vidéos` and their English equivalents), where it can write, and its own
  prefix; read-only: your fonts, your XDG folder settings, the X11 cookie (`~/.Xauthority`) and the
  folder of the launched program; `~/.cache` is replaced by an empty, throwaway folder. Everything
  else (SSH keys, AI credentials, Claude Code, desktop settings, other prefixes…) is invisible to it.
  It keeps network access and the X11 display: only run programs you trust (see
  [docs/securite.md](docs/securite.md#risques-résiduels)).
- **Prefixes**: one shared template per user and per Wine version, plus a layer of about 3 MiB per
  application. On failure, the assistant suggests fixes taken from a closed list (winetricks
  components, DLLs, Windows version, virtual desktop), which you confirm.

Details, limits and removing a prefix: [docs/applications-windows.md](docs/applications-windows.md).

## Building from source

**Host**: Ubuntu 24.04 or Debian 13, root privileges (mkosi, binfmt_misc). Required tools: Rust ≥ 1.95
([rustup](https://rustup.rs); CI uses 1.100.1), mkosi 25.3, `qemu-utils`, `debian-archive-keyring`,
`grub-common` (+ `grub-pc-bin` on amd64), `dosfstools`, `mtools`, `xorriso` or `genisoimage`,
`bubblewrap`, `dpkg-dev`, `reprepro` (mkosi uses it to turn the locally built Osmose packages into
a package repository). For the tests: `qemu-system-x86` + `ovmf`, or `qemu-system-arm` +
`qemu-efi-aarch64`, plus `freerdp3-x11`, `xvfb`, `imagemagick`, `python3` (and `shellcheck` for
`test-static.sh`). To build arm64 on an x86-64 host: `qemu-user-static`, `gcc-aarch64-linux-gnu`,
`rustup target add aarch64-unknown-linux-gnu`, and the arm64 development libraries of fontconfig and
freetype for `osmose-shell` (or a *sysroot* given by `OSMOSE_ARM64_SYSROOT`, prepared by
`scripts/arm64-sysroot.sh` with `mmdebstrap`).

```sh
# mkosi 25.3 in an isolated Python environment
sudo python3 -m venv /opt/mkosi-venv
sudo /opt/mkosi-venv/bin/pip install "git+https://github.com/systemd/mkosi.git@v25.3"
sudo ln -sf /opt/mkosi-venv/bin/mkosi /usr/local/bin/mkosi

git clone https://github.com/osaighi/osmose && cd osmose

# Image: .deb packages (packaging/build-deb.sh), then mkosi
sudo env OSMOSE_STRICT=1 scripts/build.sh amd64   # → dist/osmose-vps-amd64.raw and .qcow2 (+ .sha256)
# (if cargo is installed for your user only:
#   packaging/build-deb.sh amd64 && sudo env OSMOSE_SKIP_DEB=1 scripts/build.sh amd64)

# arm64 from an x86-64 host: sysroot for osmose-shell, then the same command
scripts/arm64-sysroot.sh /path/to/sysroot-arm64
sudo env OSMOSE_STRICT=1 OSMOSE_ARM64_SYSROOT=/path/to/sysroot-arm64 scripts/build.sh arm64

# Boot the image as a small VPS (1 GiB, 2 vCPUs; KVM if available)
scripts/run-qemu.sh amd64          # --detach to run in the background, --stop to stop it
ssh -i tests/out/vm-amd64/id_ed25519 -p 2222 osmose@127.0.0.1

# Tests
cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
sudo scripts/test-static.sh        # scripts, nftables, sudo, osmose-passwd, packages, CI, publishing (no VM)
sudo scripts/test-e2e.sh amd64 --quick   # VM: base and remote sections (boot, security, budgets, RDP)
sudo scripts/test-e2e.sh amd64           # all sections: base, remote, desktop, wine, ai
sudo scripts/test-e2e.sh amd64 --sections base,wine   # only some sections
```

- `OSMOSE_STRICT=1` makes the build fail if a binary is missing. CI always sets it, together with
  `OSMOSE_CARGO_FLAGS=--locked` (dependencies exactly as in `Cargo.lock`).
- Durations measured on the development machine (4 shared cores, no KVM): amd64 build 324 s, arm64
  1,602 s (cross-compilation, then emulated mkosi, while the full amd64 test was running); full
  `test-e2e.sh` on amd64 1,629 s, `--quick` on arm64 777 s, `--sections base,wine` on arm64 3,208 s.
- `scripts/test-static.sh` also checks that the packages in `dist/` match the current sources
  (`Osmose-Sources` field): rebuild them after any change.
- For the test VM, ports on the host's `127.0.0.1` are forwarded: 2222 to SSH, 51820/udp to
  WireGuard, 13389 to RDP. The `OSMOSE_VM_MEM`, `OSMOSE_VM_CPUS` and `OSMOSE_VM_DISK` variables
  adjust the VM.
- The sections that install packages in the VM (`apt-get update`, `wine`) need network access.
  Behind a proxy, specify it as the VM sees it, along with its certificate authority:
  `sudo env OSMOSE_APT_PROXY=http://10.0.2.2:<port> OSMOSE_APT_CAINFO=<file.crt> scripts/test-e2e.sh amd64`.
- Without KVM, QEMU 8.x mis-emulates an instruction when SMAP protection is active, which killed
  Wine: `scripts/run-qemu.sh` therefore starts amd64 with `-cpu max,smap=off` under emulation. This
  only affects tests in QEMU.
- Image details are in [image/README.md](image/README.md).

## Resource budgets

Verified by `scripts/test-e2e.sh` (fresh 1 GiB VM, 2 vCPUs, 8 GiB disk, QEMU without KVM), on the
images from the last verification:

| Metric | Budget | amd64 measured | arm64 measured |
|---|---|---|---|
| RAM used without a session | ≤ 110 MiB | 99 MiB | 87 to 88 MiB |
| RAM used with an idle RDP session | ≤ 230 MiB | 168 MiB | not measured* |
| Disk used (without Wine) | ≤ 900 MiB | 784 MiB | 771 MiB |
| Disk used after `apt-get update` | ≤ 900 MiB | 837 MiB | 823 MiB |
| Compressed qcow2 image | ≤ 350 MiB | 325 MiB | 314 MiB |
| `osmosed` idle (RSS) | ≤ 15 MiB | 7 MiB | not measured* |

\* The `desktop` section has only run on amd64 (arm64: `base`, `remote` and `wine` sections).

The `osmose` package takes 39,924 KiB once installed on amd64 (36,388 KiB on arm64), and
`osmose-base` 388 KiB. The largest item in the image is still Mesa and LLVM (about 165 MiB), pulled
in by the xorgxrdp X server.

**Wine** is not included: it is installed on demand. Measurements in the test VMs (emulation without
KVM: a real server is much faster):

| | amd64 (Debian's Wine 10.0, i386 included) | arm64 (Hangover 11.0) |
|---|---|---|
| Installation time (`osm wine install`) | 738 s | 1,167 s |
| Installed size on the system disk | +1,604 MiB (175 i386 packages) | +2,244 MiB |
| Prefix template, once per user and per Wine version | ~1.36 GiB | ~2.0 GiB |
| Cost per Windows application | ~3 MiB | ~3 MiB |
| First launch (template creation included) | 137 s | 842 s** |
| Subsequent launches | 11 to 15 s | 66 to 74 s |
| Peak memory used while running a small program | 217 to 233 MiB (244 MiB on first launch) | 122 to 139 MiB (247 MiB on first launch) |

\*\* On emulated arm64, the `wineboot` started by Osmose exits with code 53 when Wine stops waiting
for the preparation to finish (5 minutes); the preparation goes on to completion and the template,
which is complete, is kept with a warning (see
[docs/applications-windows.md](docs/applications-windows.md#arm64--préparation-du-préfixe)).

After installing Wine and four small programs, the amd64 VM used 3,829 MiB of disk, and the arm64
VM 5,112 MiB. The idle memory measured at the end of the Wine tests was 153 MiB on amd64 (after the
`desktop` and `ai` sections; the RDP session left open is probably the cause, not verified) and
94 MiB on arm64.

## Roadmap

After milestone 1: desktop ISO and installer for PCs, move to Wayland (labwc) with a polkit agent,
WoW64 Wine without i386 multiarch, Flatpak and distrobox on demand, signed Osmose apt repository and
updates, small Rust metadata agent replacing cloud-init, Secure Boot, small offline local model,
adaptive interface, optional HTTPS web access. Details:
[docs/feuille-de-route.md](docs/feuille-de-route.md).

## Documentation

Apart from image/README.md, these documents are in French:

- [docs/architecture.md](docs/architecture.md): components, file ownership, contracts, residual risks
- [docs/securite.md](docs/securite.md): threat model, defenses, known limits
- [docs/conformite-ia.md](docs/conformite-ia.md): AI provider rules, maintainer actions
- [docs/acces-distant.md](docs/acces-distant.md): WireGuard + RDP for each system, ChatGPT sign-in, troubleshooting
- [docs/applications-windows.md](docs/applications-windows.md): Wine, Hangover, sandbox, prefixes, fixes
- [docs/feuille-de-route.md](docs/feuille-de-route.md): next steps
- [image/README.md](image/README.md): building the image (mkosi), boot, first boot
- [CONTRIBUTING.md](CONTRIBUTING.md): contributing; [SECURITY.md](SECURITY.md): reporting a vulnerability

## Contributing

Contributions are welcome: code, tests, documentation, feedback from hosting providers. The rules
(component ownership, languages, security, personal data, checks before a *pull request*) are in
[CONTRIBUTING.md](CONTRIBUTING.md).

**Vulnerabilities**: do not post them in an *issue*. Report them privately through GitHub's
private vulnerability reporting (the repository's *Security* tab, "Report a vulnerability"), see
[SECURITY.md](SECURITY.md).

## License

Osmose is distributed under the **GPL-3.0-or-later** license (see [LICENSE](LICENSE)).

The Osmose binaries include third-party Rust libraries, statically linked, under their own licenses
(MIT, Apache-2.0, BSD, ISC, Unicode-3.0…). The graphical shell `osmose-shell` uses **Slint**, which
is offered under several licenses: Osmose uses it under **GPL-3.0-only**, so the `osmose-shell`
binary is distributed under GPL-3.0 (version 3 only), which is compatible with the project's
license. On an Osmose system, the license notices are in `/usr/share/doc/osmose/copyright`,
`/usr/share/doc/osmose-base/copyright` and `/usr/share/osmose/licences/dependances-rust.txt.gz`
(list of the Rust libraries and their license texts, produced at build time by
`packaging/third-party-notices.py`, followed by the notices and license texts of the Rust standard
library).

The Debian packages included in the image keep their respective licenses. Wine and Hangover are
installed on demand, under their own licenses. Claude Code and the `ant` tool are **not**
distributed by Osmose: they are downloaded from Anthropic, at your request, under Anthropic's terms.
The images (qcow2, raw) contain Debian packages, many of them under the GPL (the Linux kernel, under
GPLv2, among them). Each Osmose release therefore publishes, in the same release as the images:

- the **Debian source packages** at the exact versions installed in the images: the source of every
  installed Debian package, plus the sources named in its `Built-Using` field (such as the
  kernel's, `linux`, which only appears there), in `osmose-<tag>-debian-sources-<N>.tar`, indexed by
  `osmose-<tag>-debian-sources.tsv`. For each image, `osmose-vps-<arch>.sources.tsv` maps every
  installed package to its source package;
- the **Osmose source** at the tag, with the Rust crates it uses (vendored), in
  `osmose-<tag>-sources.tar.xz`;
- `SOURCES.md`, which describes these files and how to unpack them and build Osmose offline, and
  `SHA256SUMS`.

Why in the same release: section 3 of the GPLv2 has no option for pointing to a third-party server
(such as snapshot.debian.org), and the package manifest (`osmose-vps-<arch>.manifest.json`) only
lists binary packages, so it cannot lead to sources such as the kernel's, which come in through
`Built-Using`. The release job publishes nothing if a single source is missing or fails
verification. **If you redistribute an image, keep these sources with it** (see the maintainer
actions in [docs/conformite-ia.md](docs/conformite-ia.md#actions-pour-les-mainteneurs)).

Osmose is neither affiliated with nor endorsed by OpenAI or Anthropic. ChatGPT, Claude and Claude
Code are trademarks of their respective owners.
