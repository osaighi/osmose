# Osmose

**Un système Linux ultra-léger, piloté par l'IA, pour votre VPS.** Osmose est basé sur Debian 13
(« trixie »). Il fait tourner les applications Linux (apt) et Windows (Wine, à la demande) dans un
bureau graphique que vous ouvrez à distance par un tunnel chiffré. Il fonctionne sur amd64 comme sur
arm64. Un assistant IA, relié à **votre propre compte**, adapte le système à vos besoins et le pilote
pour vous, sans jamais rien changer sans votre accord.

> **État : jalon 1 en cours**, image VPS amd64 / arm64. Ce n'est pas encore une version stable.
> Voir [État du projet](#état-du-projet).

## Pourquoi « Osmose » ?

**OS** + **osmose**. En biologie, l'osmose est le passage à travers une membrane fine et
semi-perméable, qui ne laisse passer que ce qui doit passer. Osmose veut être cette membrane :

- **entre vous et l'IA** : l'assistant comprend ce que vous voulez et agit, mais seulement à travers un
  catalogue fermé d'actions typées et validées ; celles qui modifient le système, vous les confirmez
  une par une. Rien de ce que produit le modèle n'est exécuté comme commande shell ;
- **entre Windows et Linux** : les applications des deux mondes s'installent et se lancent de la même
  façon ;
- **entre x86 et ARM** : le même système existe pour les VPS Intel/AMD et Ampere/Graviton, avec une
  image par architecture. Sur ARM, les programmes Windows x86 sont émulés (Hangover).

## Philosophie

- **Léger d'abord.** RAM, disque et taille d'image ont des budgets mesurés par les tests
  ([Budgets](#budgets-de-ressources)). Les composants lourds (Wine, applications) ne s'installent
  qu'à la demande.
- **L'IA propose, vous disposez.** Chaque action qui modifie le système passe par une confirmation
  qu'Osmose affiche lui-même, et le résumé vient de l'action typée, pas du texte du modèle. Le modèle
  n'a pas de shell.
- **Votre compte, votre facture.** Osmose ne revend, ne paie et n'intermédie aucun usage d'IA. Vous
  liez votre propre compte par le flux officiel de chaque fournisseur. Les requêtes partent
  directement de votre machine vers le fournisseur, sans serveur Osmose entre les deux.
- **Sûr par défaut.** Seuls SSH (clés uniquement) et WireGuard écoutent sur Internet. Le bureau à
  distance n'est joignable qu'à travers le tunnel. Pas de `sudo` sans mot de passe (seule exception :
  `sudo osmose-passwd`, qui définit le premier mot de passe et refuse d'en remplacer un). Les programmes
  Windows tournent dans un bac à sable.
- **Debian, simplement.** Paquets Debian standards, mises à jour de sécurité Debian automatiques. La
  couche Osmose tient en deux paquets (`osmose`, `osmose-base`).

## Fonctionnalités

- **Bureau à distance léger** : Xorg + xorgxrdp, Openbox, tint2, PCManFM, LXTerminal.
- **Accès distant sécurisé** : tunnel WireGuard (QR code pour les téléphones), puis RDP en TLS 1.3
  avec authentification PAM et contrôle de groupe. Les appareils se révoquent, et SSH peut être
  restreint au tunnel (`osm remote lockdown on`).
- **Assistant IA intégré** (`Super+Espace`, ou `osm ask` en terminal). Il dispose de 21 outils typés :
  état du système, recherche et installation de paquets, applications Windows, journal, services,
  appareils distants, langue, fuseau, clavier, nettoyage, préférences du bureau.
- **Accueil personnalisé** : une courte conversation au premier lancement règle le thème, la taille
  du texte et les favoris, et peut proposer des applications. Ce que l'assistant retient de vous est
  soumis à votre accord.
- **Applications Linux** : les paquets de la section `main` de Debian (`osm app install gimp`, ou en
  demandant à l'assistant).
- **Applications Windows à la demande** : sur amd64, Wine de Debian, programmes 32 et 64 bits
  (l'architecture i386 est activée seulement à l'installation de Wine) ; sur arm64, Hangover (Wine +
  FEX/Box64), vérifié seulement en émulation. Chaque programme tourne dans un **bac à sable**
  (bubblewrap) qui ne lui montre que vos dossiers de données : vos clés, vos identifiants, vos
  réglages et les bus système lui restent invisibles. Un modèle de préfixe partagé limite le coût
  disque à quelques Mio par application. Correctifs assistés par l'IA pris dans une liste fermée.
  Voir [Applications Windows](#applications-windows).
- **Cinq façons de lier un compte IA** : ChatGPT, abonnement Claude, Claude Console, clé API OpenAI,
  clé API Anthropic ([détails](#lier-un-compte-ia)).
- **Outil en ligne de commande `osm`** : compte IA, assistant, applications, accès distant, profil,
  diagnostic (`osm doctor`).
- **Pensé pour les petits VPS** : swap zram, journal borné, listes APT compressées, pas de
  documentation ni de paquets « recommandés » superflus, mises à jour de sécurité automatiques
  (origine Debian-Security uniquement).
- **amd64** (démarrage BIOS et UEFI) et **arm64** (UEFI).

## État du projet

**Jalon 1 : image VPS amd64 / arm64 (en cours).**

| | Statut |
|---|---|
| Démarrage, cloud-init, premier démarrage : clés SSH, WireGuard, certificat RDP et identifiant de machine générés sur place, rien de figé dans l'image | ✅ vérifié (amd64, arm64) |
| Bannière de la console série : adresse IP, empreintes des clés SSH (ED25519, ECDSA) et du certificat RDP | ✅ vérifié (amd64, arm64) |
| SSH par clés uniquement, root verrouillé, pare-feu (RDP injoignable hors du tunnel) | ✅ vérifié (amd64, arm64) |
| Aucun `sudo` sans mot de passe ; premier mot de passe par `sudo osmose-passwd` | ✅ vérifié (amd64, arm64) |
| RDP : TLS 1.3 seulement (TLS 1.2 et sécurité RDP historique refusés), certificat ECDSA | ✅ vérifié à travers un tunnel SSH (amd64, arm64) |
| Session RDP (PAM, groupe `osmose-remote`), bureau, `osmose-shell` et porte d'accès | ✅ vérifié (amd64) ; ⏳ arm64 non testé |
| Serveur WireGuard `wg0` actif ; ajout d'un appareil par `osm remote add-device` | ✅ vérifié (amd64, arm64) |
| Budgets RAM, disque et qcow2 | ✅ respectés (voir [Budgets](#budgets-de-ressources)) |
| Wine sur amd64 (Wine 10.0 de Debian) : `osm wine install`, programmes 32 et 64 bits, bac à sable (30 vérifications d'isolement par programme sonde) | ✅ vérifié dans une VM |
| Wine sur arm64 (Hangover 11.0) : `osm wine install`, programmes 32 et 64 bits, bac à sable (30 vérifications d'isolement par programme sonde) | ✅ vérifié dans une VM émulée ; la première préparation du préfixe y dure environ 13 min ([détails](docs/applications-windows.md#arm64--préparation-du-préfixe)). ⚠️ Les programmes x86-64 y affichent un texte incomplet (arguments de `printf` vides, nombres manquants) ; les fichiers qu'ils écrivent sont corrects |
| Interface graphique : porte d'accès, assistant, confirmations, éléments ChatGPT | ✅ implémentée ; vérifiée sous Xvfb avec un agent simulé, et la porte d'accès dans une vraie session RDP (amd64) |
| Liaison des comptes IA | ⚠️ implémentée et testée contre des serveurs et des outils simulés ; pas encore avec de vrais comptes |
| Tunnel WireGuard réel de bout en bout (client → RDP) | ⚠️ non testé automatiquement : l'hôte de test n'a pas de module WireGuard |
| Vraie machine arm64 (Ampere, Graviton…) | ⚠️ non testé : arm64 n'a tourné que dans QEMU, en émulation |
| Images publiées, dépôt apt Osmose et mises à jour des paquets Osmose, Secure Boot | ⏳ à venir ([feuille de route](docs/feuille-de-route.md)) |

« Vérifié » veut dire : `scripts/test-e2e.sh` passe dans QEMU **sans accélération matérielle** (VM de
1 Gio et 2 vCPU). Dernière vérification, sur des images construites avec `OSMOSE_STRICT=1` et des VM
neuves :

- amd64, toutes les sections : **61 PASS / 0 FAIL / 2 SKIP** (SKIP : tunnel WireGuard réel, vrais
  comptes IA) ;
- arm64, `--quick` : **38 PASS / 0 FAIL / 1 SKIP** (tunnel WireGuard réel) ;
- arm64, sections `base` et `wine` : **40 PASS / 0 FAIL / 1 SKIP** (tunnel WireGuard réel), dont
  l'installation de Hangover et les quatre programmes Windows de test : hello32, hello64 et les deux
  sondes probe32/probe64 (30 vérifications d'isolement chacune).

Sans VM : `cargo test --workspace` (437 tests) et `sudo scripts/test-static.sh` (32 vérifications)
passent.

## Architecture

```
  Votre ordinateur / téléphone                                  Votre poste d'administration
  ┌─────────────────────────────────────────────┐               ┌──────────────────────────┐
  │ WireGuard ──▶ client RDP (vers 10.77.0.1)   │               │ ssh osmose@IP (clés)     │
  └──────────────────────┬──────────────────────┘               └────────────┬─────────────┘
                         │ UDP 51820                                         │ TCP 22
═════════════════════════╪═══════════════ Internet ══════════════════════════╪═══════════════
  VPS Osmose (Debian 13) │  nftables : tout est refusé, sauf 22/tcp et 51820/udp ;
                         ▼  3389/tcp n'est accepté que depuis wg0
  wg0 10.77.0.1 ──▶ xrdp (TLS 1.3, PAM, groupe osmose-remote) ──▶ Xorg/xorgxrdp
                                                                    openbox + tint2
                                                                    osmose-shell (porte d'accès,
                                                                      assistant, confirmations)
                                                                         │ D-Bus de session
  osm (CLI) ───────────── D-Bus de session ───────────────────▶  osmosed (agent IA) ──HTTPS──▶ fournisseur IA
                                                                   │   ▲      (OpenAI / Anthropic)
             claude -p (Claude Code officiel, non modifié) ◀─lance─┘   │
                 └──stdio MCP──▶ osmose-mcp ──── D-Bus ────────────────┤
                                 osmose-winrun (applis Windows) ───────┘
                                   └─ bubblewrap : programme Windows, sans D-Bus
                                                                         │ D-Bus système + polkit
                                                       osmose-broker (root) : actions typées,
                                                       revalidées, autorisées, journalisées
                                                                         │ sans shell
                                                       apt · WireGuard · nftables · systemd · Wine
```

| Composant | Rôle |
|---|---|
| `osmose-proto` | Contrats partagés : chemins, interfaces D-Bus, actions du broker, catalogue d'outils, profil, correctifs Wine |
| `osmose-ai` | Fournisseurs IA, OAuth/PKCE, flux SSE, boucle d'outils, stockage des identifiants |
| `osmosed` | Agent IA de la session (`org.osmose.Assistant1`) : conversations, confirmations, outils locaux |
| `osmose-broker` | Service root (`org.osmose.Broker1`), démarré à la demande : seule porte d'entrée vers les actions système |
| `osmose-mcp` | Serveur MCP lancé par Claude Code : expose le même catalogue d'outils, mêmes confirmations |
| `osmose-shell` | Interface graphique : porte d'accès, assistant, dialogues |
| `osmose-winrun` | Lanceur d'applications Windows : bac à sable, préfixes, recettes, diagnostic |
| `osm` | Outil en ligne de commande |

Tous les contrats entre composants, et les risques résiduels connus, sont décrits dans
[docs/architecture.md](docs/architecture.md). Le code de `crates/osmose-proto` fait foi.

## Démarrage rapide sur un VPS

**Il vous faut** un VPS d'au moins **1 Gio de RAM** (2 Gio conseillés pour les applications Windows)
et 10 Go de disque (Wine et son préfixe occupent environ 3 Gio de plus sur amd64 et 4,2 Gio sur
arm64, voir [Budgets](#budgets-de-ressources)). L'hébergeur doit accepter une image personnalisée (qcow2 ou raw) ou
proposer un mode de secours (« rescue »). Il faut aussi une clé SSH. Sur arm64, le VPS doit démarrer en
UEFI. Sur amd64, BIOS et UEFI conviennent.

### 1. Obtenir l'image

- **Télécharger** `osmose-vps-<arch>.qcow2` et son fichier `.sha256`. Ils seront publiés dans les
  *Releases* du dépôt. La CI (`.github/workflows/build.yml`) fournira aussi des artefacts
  `osmose-vps-amd64` / `osmose-vps-arm64` (onglet *Actions*, compte GitHub requis, conservés 14 jours),
  mais elle n'a pas encore tourné sur GitHub : en attendant, construisez l'image (voir plus bas).
  Vérifiez l'empreinte :
  ```sh
  sha256sum -c osmose-vps-amd64.qcow2.sha256
  ```
- **ou construire** l'image vous-même (voir [Construire depuis les sources](#construire-depuis-les-sources)).

### 2. Créer le VPS à partir de l'image

- **Image personnalisée** : téléversez le `.qcow2` dans l'espace « images personnalisées » de votre
  hébergeur. Si l'hébergeur exige le format brut, convertissez d'abord :
  `qemu-img convert -O raw osmose-vps-amd64.qcow2 osmose-vps-amd64.raw`. Sur un cloud OpenStack :
  ```sh
  openstack image create --disk-format qcow2 --container-format bare \
      --file osmose-vps-amd64.qcow2 osmose-vps-amd64
  ```
- **Mode de secours** (si l'hébergeur ne prend pas d'image personnalisée) : démarrez le VPS en mode
  rescue, puis écrivez l'image sur son disque. **Cela efface tout le disque.**
  ```sh
  lsblk                                    # repérer le disque du VPS, par ex. /dev/sda
  qemu-img convert -p -O raw osmose-vps-amd64.qcow2 /dev/sda && sync
  ```
- **Clé SSH** : renseignez votre clé publique dans le champ « clés SSH » de l'hébergeur. cloud-init la
  donne à l'utilisateur `osmose`. Si votre hébergeur accepte des *user-data* :
  ```yaml
  #cloud-config
  ssh_authorized_keys:
    - ssh-ed25519 AAAA… vous@ordinateur
  ```
  cloud-init reconnaît les métadonnées NoCloud, ConfigDrive, OpenStack, EC2, Hetzner, DigitalOcean,
  Vultr et Scaleway. Sans aucune de ces sources, l'utilisateur `osmose` ne reçoit pas de clé.
- Au premier démarrage (une à deux minutes), la racine s'agrandit à la taille du disque. Les clés et
  certificats de la machine sont alors générés. La **console série** (console web de l'hébergeur)
  affiche une bannière avec l'adresse IP et les empreintes SHA-256 des clés SSH (ED25519, ECDSA) et du
  certificat RDP.

### 3. Se connecter et autoriser un appareil

```sh
ssh osmose@IP_DU_VPS                  # comparez l'empreinte affichée avec celle de la bannière
osm remote add-device laptop          # affiche la configuration WireGuard et un QR code
sudo osmose-passwd                    # premier mot de passe (bureau et sudo) ; osm le propose aussi
```

Le compte n'a pas de mot de passe au départ et `sudo` en exige un : `sudo osmose-passwd` (sans
argument, 10 caractères au moins) est la seule commande permise avant. Pour le changer ensuite :
`passwd`.

`osm remote add-device laptop -o laptop.conf` enregistre aussi la configuration (droits 0600).
Récupérez-la avec `scp osmose@IP_DU_VPS:laptop.conf .`, puis supprimez-la du serveur. Ce fichier
contient la clé privée de l'appareil.

### 4. Ouvrir le bureau

1. Importez la configuration dans l'application **WireGuard** de votre appareil, ou scannez le QR
   code, puis activez le tunnel.
2. Ouvrez un **client RDP** vers **`10.77.0.1`** : *Connexion Bureau à distance* ou *Windows App*
   sous Windows, *Windows App* sous macOS, iOS et Android, Remmina ou `xfreerdp3` sous Linux.
   Utilisateur `osmose`, avec le mot de passe choisi à l'étape 3.
3. Le certificat est auto-signé. Comparez son empreinte SHA-256 avec celle de la bannière, ou avec
   `sudo openssl x509 -noout -fingerprint -sha256 -in /etc/xrdp/cert.pem`.

Le pas-à-pas pour chaque système, et le dépannage, sont dans
[docs/acces-distant.md](docs/acces-distant.md).

### 5. Lier votre compte IA et verrouiller SSH

- Au premier bureau, la **porte d'accès** vous demande de lier un compte IA. En SSH, la commande est
  `osm login chatgpt` (ou `claude`, `claude-console`, `openai`, `anthropic`). Voir
  [Lier un compte IA](#lier-un-compte-ia).
- Une fois le tunnel validé, limitez SSH au tunnel avec `osm remote lockdown on`. SSH reste alors
  joignable par `ssh osmose@10.77.0.1`, tunnel actif. Osmose refuse le verrouillage tant qu'aucun
  appareil ne s'est connecté par le tunnel.

## Lier un compte IA

Osmose exige un compte IA : l'assistant est au cœur du système. Vous liez **votre** compte, et la
facturation se fait **directement** entre vous et le fournisseur. **Un compte par personne.**

| Mode (libellé dans Osmose) | Commande | Facturation (à vous, par le fournisseur) | Notes de conformité |
|---|---|---|---|
| **Continuer avec ChatGPT** | `osm login chatgpt` | Inclus dans votre forfait ChatGPT éligible, dans ses limites. Avec Plus, la limite sur 5 h est partagée entre toutes les applications qui utilisent le forfait. Suivi : [chatgpt.com/settings/usage](https://chatgpt.com/settings/usage) | Flux officiel « Sign in with ChatGPT » pour applications open source auto-hébergées (préversion). Identifiant d'hôte propre à chaque VPS. Pas d'offre payante ou hébergée sans accord d'OpenAI |
| **Claude (abonnement Pro/Max)** | `osm claude install` puis `osm login claude` | Votre abonnement Claude, dans ses limites (usage individuel ordinaire) | Binaire officiel Claude Code **non modifié** (version 2.1.257 ou plus récente), installé par le script d'Anthropic. Connexion par le flux d'Anthropic (`claude auth login`). Osmose ne lit jamais vos identifiants Claude |
| **Claude (compte Console, facturation à l'usage)** | `osm claude-console install` puis `osm login claude-console` | À l'usage, sur votre organisation Claude Console | Outil officiel `ant` (`ant auth login --no-browser`), téléchargé depuis ses publications GitHub, somme SHA-256 vérifiée |
| **Clé API OpenAI** | `osm login openai` | À l'usage, sur votre compte OpenAI Platform | Votre clé, saisie masquée, jamais sur la ligne de commande, stockée en 0600 |
| **Clé API Anthropic** | `osm login anthropic` | À l'usage, sur votre compte Anthropic | Idem |

- `osm status` affiche le compte actif, `osm use <fournisseur>` change de compte parmi ceux déjà liés,
  et `osm logout [fournisseur]` délie un compte (avec révocation distante quand elle existe).
- L'interface affiche toujours le mode du compte (« Forfait ChatGPT », « Abonnement Claude Pro/Max »,
  « … · facturation à l'usage »). Avec ChatGPT, elle rappelle sous la zone de saisie que le forfait
  est utilisé, propose « Gérer l'utilisation » et signale clairement une limite atteinte.
- **Sur un VPS**, la connexion ChatGPT revient vers `127.0.0.1` : utilisez
  `ssh -N -L 1455:127.0.0.1:1455 osmose@IP_DU_VPS`, collez l'adresse de retour, ou importez des
  identifiants (`osm login chatgpt --import <fichier>`). Voir
  [docs/acces-distant.md](docs/acces-distant.md#connexion-chatgpt-depuis-un-vps).
- Les règles exactes de chaque fournisseur, avec leurs sources, et les actions qu'elles imposent aux
  mainteneurs sont dans [docs/conformite-ia.md](docs/conformite-ia.md).

## Applications Windows

Wine n'est pas dans l'image : il s'installe une fois, à la demande, par le broker (avec votre
confirmation).

```sh
osm wine install                                  # ou demandez-le à l'assistant
osmose-winrun run ~/Téléchargements/setup.exe     # ou double-cliquez sur le .exe / .msi
osmose-winrun list                                # applications connues
```

- **amd64** : Wine 10.0 de Debian, programmes 32 et 64 bits. L'architecture i386, nécessaire aux
  programmes 32 bits, n'est activée qu'à l'installation de Wine.
- **arm64** : Hangover 11.0 (Wine natif ARM64, code x86 émulé par FEX ou Box64), programmes 32 et
  64 bits. Vérifié seulement dans une VM émulée, où le premier lancement, préparation du préfixe
  comprise, a pris environ 14 minutes ; pas encore essayé sur une vraie machine arm64 (voir [État du projet](#état-du-projet)).
- **Bac à sable** : chaque processus Wine tourne dans bubblewrap, sans bus D-Bus, avec un dossier
  personnel en **liste blanche**. Le programme ne voit que vos dossiers de données (`Documents`,
  `Téléchargements`, `Bureau`, `Images`, `Musique`, `Vidéos` et leurs équivalents anglais), où il
  peut écrire, et son propre préfixe ; en lecture seule : vos polices, vos réglages de dossiers XDG,
  le cookie X11 (`~/.Xauthority`) et le dossier du programme lancé ; `~/.cache` est remplacé par un
  dossier vide et jetable. Tout le reste (clés SSH,
  identifiants IA, Claude Code, réglages du bureau, autres préfixes…) lui est invisible. Il garde le réseau et l'affichage X11 : ne lancez que des programmes
  de confiance (voir [docs/securite.md](docs/securite.md#risques-résiduels)).
- **Préfixes** : un modèle partagé par utilisateur et par version de Wine, plus une couche d'environ
  3 Mio par application. En cas d'échec, l'assistant propose des correctifs pris dans une liste
  fermée (composants winetricks, DLL, version de Windows, bureau virtuel), que vous confirmez.

Détails, limites et suppression d'un préfixe : [docs/applications-windows.md](docs/applications-windows.md).

## Construire depuis les sources

**Hôte** : Ubuntu 24.04 ou Debian 13, droits root (mkosi, binfmt_misc). Outils nécessaires : Rust ≥ 1.95
([rustup](https://rustup.rs) ; la CI utilise 1.100.1), mkosi 25.3, `qemu-utils`, `debian-archive-keyring`, `grub-common`
(+ `grub-pc-bin` sur amd64), `dosfstools`, `mtools`, `xorriso` ou `genisoimage`, `bubblewrap`,
`dpkg-dev`. Pour les tests : `qemu-system-x86` + `ovmf`, ou `qemu-system-arm` + `qemu-efi-aarch64`,
ainsi que `freerdp3-x11`, `xvfb`, `imagemagick`, `python3` (et `shellcheck` pour `test-static.sh`).
Pour construire arm64 sur un hôte x86-64 : `qemu-user-static`, `gcc-aarch64-linux-gnu`,
`rustup target add aarch64-unknown-linux-gnu`, et les bibliothèques de développement arm64 de
fontconfig et freetype pour `osmose-shell` (ou un *sysroot* indiqué par `OSMOSE_ARM64_SYSROOT`,
préparé par `scripts/arm64-sysroot.sh` avec `mmdebstrap`).

```sh
# mkosi 25.3 dans un environnement Python isolé
sudo python3 -m venv /opt/mkosi-venv
sudo /opt/mkosi-venv/bin/pip install "git+https://github.com/systemd/mkosi.git@v25.3"
sudo ln -sf /opt/mkosi-venv/bin/mkosi /usr/local/bin/mkosi

git clone https://github.com/osaighi/osmose && cd osmose

# Image : paquets .deb (packaging/build-deb.sh) puis mkosi
sudo env OSMOSE_STRICT=1 scripts/build.sh amd64   # → dist/osmose-vps-amd64.raw et .qcow2 (+ .sha256)
# (si cargo n'est installé que pour votre utilisateur :
#   packaging/build-deb.sh amd64 && sudo env OSMOSE_SKIP_DEB=1 scripts/build.sh amd64)

# arm64 depuis un hôte x86-64 : sysroot pour osmose-shell, puis même commande
scripts/arm64-sysroot.sh /chemin/sysroot-arm64
sudo env OSMOSE_STRICT=1 OSMOSE_ARM64_SYSROOT=/chemin/sysroot-arm64 scripts/build.sh arm64

# Démarrer l'image comme un petit VPS (1 Gio, 2 vCPU ; KVM si disponible)
scripts/run-qemu.sh amd64          # --detach pour l'arrière-plan, --stop pour l'arrêter
ssh -i tests/out/vm-amd64/id_ed25519 -p 2222 osmose@127.0.0.1

# Tests
cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
sudo scripts/test-static.sh        # scripts, nftables, sudo, osmose-passwd, paquets, publication (sans VM)
sudo scripts/test-e2e.sh amd64 --quick   # VM : sections base et remote (démarrage, sécurité, budgets, RDP)
sudo scripts/test-e2e.sh amd64           # toutes les sections : base, remote, desktop, wine, ai
sudo scripts/test-e2e.sh amd64 --sections base,wine   # une partie seulement
```

- `OSMOSE_STRICT=1` fait échouer la construction s'il manque un binaire. La CI le pose toujours, avec
  `OSMOSE_CARGO_FLAGS=--locked` (dépendances exactement celles de `Cargo.lock`).
- Durées mesurées sur la machine de développement (4 cœurs partagés, sans KVM) : construction amd64
  324 s, arm64 1 602 s (compilation croisée puis mkosi émulé, pendant le test complet amd64) ;
  `test-e2e.sh` complet sur amd64 1 629 s, `--quick` sur arm64 777 s, `--sections base,wine` sur
  arm64 3 208 s.
- `scripts/test-static.sh` vérifie aussi que les paquets de `dist/` correspondent aux sources
  actuelles (champ `Osmose-Sources`) : reconstruisez-les après toute modification.
- Dans la VM de test, les ports de l'hôte `127.0.0.1` sont redirigés : 2222 vers SSH, 51820/udp vers
  WireGuard, 13389 vers RDP. Les variables `OSMOSE_VM_MEM`, `OSMOSE_VM_CPUS` et `OSMOSE_VM_DISK`
  modifient la machine.
- Les sections qui installent des paquets dans la VM (`apt-get update`, `wine`) ont besoin du réseau.
  Derrière un mandataire, indiquez-le tel que la VM le voit, avec son autorité de certification :
  `sudo env OSMOSE_APT_PROXY=http://10.0.2.2:<port> OSMOSE_APT_CAINFO=<fichier.crt> scripts/test-e2e.sh amd64`.
- Sans KVM, QEMU 8.x émule mal une instruction quand la protection SMAP est active, ce qui tuait Wine :
  `scripts/run-qemu.sh` lance donc amd64 avec `-cpu max,smap=off` en émulation. Cela ne concerne que les
  tests dans QEMU.
- Les détails de l'image sont dans [image/README.md](image/README.md).

## Budgets de ressources

Vérifiés par `scripts/test-e2e.sh` (VM neuve de 1 Gio, 2 vCPU, disque de 8 Gio, QEMU sans KVM), sur
les images de la dernière vérification :

| Mesure | Budget | amd64 mesuré | arm64 mesuré |
|---|---|---|---|
| RAM utilisée sans session | ≤ 110 Mio | 99 Mio | 87 à 88 Mio |
| RAM utilisée avec une session RDP au repos | ≤ 230 Mio | 168 Mio | non mesuré* |
| Disque utilisé (sans Wine) | ≤ 900 Mio | 784 Mio | 771 Mio |
| Disque utilisé après `apt-get update` | ≤ 900 Mio | 837 Mio | 823 Mio |
| Image qcow2 compressée | ≤ 350 Mio | 325 Mio | 314 Mio |
| `osmosed` au repos (RSS) | ≤ 15 Mio | 7 Mio | non mesuré* |

\* La section `desktop` n'a tourné que sur amd64 (arm64 : sections `base`, `remote` et `wine`).

Le paquet `osmose` occupe 39 924 Kio une fois installé sur amd64 (36 388 Kio sur arm64), et
`osmose-base` 388 Kio. Le plus gros poste de l'image reste Mesa et LLVM (environ 165 Mio), tirés par
le serveur X de xorgxrdp.

**Wine** n'est pas compris : il s'installe à la demande. Mesures dans les VM de test (émulation sans
KVM : un vrai serveur est nettement plus rapide) :

| | amd64 (Wine 10.0 de Debian, i386 compris) | arm64 (Hangover 11.0) |
|---|---|---|
| Durée de l'installation (`osm wine install`) | 738 s | 1 167 s |
| Installation sur le disque système | +1 604 Mio (175 paquets i386) | +2 244 Mio |
| Modèle de préfixe, une fois par utilisateur et par version de Wine | ~1,36 Gio | ~2,0 Gio |
| Coût par application Windows | ~3 Mio | ~3 Mio |
| Premier lancement (création du modèle comprise) | 137 s | 842 s** |
| Lancements suivants | 11 à 15 s | 66 à 74 s |
| Mémoire utilisée au plus pendant un petit programme | 217 à 233 Mio (244 Mio au premier lancement) | 122 à 139 Mio (247 Mio au premier lancement) |

\*\* Sur arm64 émulé, le `wineboot` lancé par Osmose se termine avec le code 53 quand Wine cesse
d'attendre la fin de la préparation (5 minutes) ; la préparation continue jusqu'au bout et le modèle,
complet, est gardé avec un avertissement (voir
[docs/applications-windows.md](docs/applications-windows.md#arm64--préparation-du-préfixe)).

Après l'installation de Wine et quatre petits programmes, la VM amd64 utilisait 3 829 Mio de disque,
et la VM arm64 5 112 Mio. La mémoire au repos mesurée à la fin des tests Wine était de 153 Mio sur
amd64 (après les sections `desktop` et `ai` ; la session RDP restée ouverte en est probablement la
cause, non vérifié) et de 94 Mio sur arm64.

## Feuille de route

Après le jalon 1 : ISO de bureau et installateur pour PC, passage à Wayland (labwc) avec un agent
polkit, Wine WoW64 sans multiarch i386, Flatpak et distrobox à la demande, dépôt apt Osmose signé et
mises à jour, petit agent de métadonnées en Rust à la place de cloud-init, Secure Boot, petit modèle
local hors ligne, interface adaptative, accès web HTTPS optionnel. Détails :
[docs/feuille-de-route.md](docs/feuille-de-route.md).

## Documentation

- [docs/architecture.md](docs/architecture.md) : composants, propriété des fichiers, contrats, risques résiduels
- [docs/securite.md](docs/securite.md) : modèle de menace, défenses, limites connues
- [docs/conformite-ia.md](docs/conformite-ia.md) : règles des fournisseurs IA, actions des mainteneurs
- [docs/acces-distant.md](docs/acces-distant.md) : WireGuard + RDP pour chaque système, connexion ChatGPT, dépannage
- [docs/applications-windows.md](docs/applications-windows.md) : Wine, Hangover, bac à sable, préfixes, correctifs
- [docs/feuille-de-route.md](docs/feuille-de-route.md) : prochaines étapes
- [image/README.md](image/README.md) : construction de l'image (mkosi), démarrage, premier démarrage
- [CONTRIBUTING.md](CONTRIBUTING.md) : contribuer ; [SECURITY.md](SECURITY.md) : signaler une vulnérabilité

## Contribuer

Les contributions sont bienvenues : code, tests, documentation, retours d'hébergeurs. Les règles
(propriété des composants, langues, sécurité, données personnelles, vérifications avant une *pull
request*) sont dans [CONTRIBUTING.md](CONTRIBUTING.md).

**Vulnérabilités** : ne les publiez pas dans une *issue*. Signalez-les en privé par le signalement
privé de GitHub (onglet *Security* du dépôt, « Report a vulnerability »), voir
[SECURITY.md](SECURITY.md).

## Licence

Osmose est distribué sous licence **GPL-3.0-or-later** (voir [LICENSE](LICENSE)).

Les binaires d'Osmose incluent des bibliothèques Rust tierces, liées statiquement, sous leurs
propres licences (MIT, Apache-2.0, BSD, ISC, Unicode-3.0…). Le shell graphique `osmose-shell`
utilise **Slint**, proposé sous plusieurs licences : Osmose l'utilise sous **GPL-3.0-only**, si bien
que le binaire `osmose-shell` est distribué sous GPL-3.0 (version 3 seulement), ce qui est
compatible avec la licence du projet. Sur un système Osmose, les avis de licence se trouvent dans
`/usr/share/doc/osmose/copyright`, `/usr/share/doc/osmose-base/copyright` et
`/usr/share/osmose/licences/dependances-rust.txt.gz` (liste des bibliothèques Rust et de leurs
textes de licence, produite à la construction par `packaging/third-party-notices.py`).

Les paquets Debian inclus dans l'image gardent leurs licences respectives. Wine et Hangover sont
installés à la demande, sous leurs propres licences. Claude Code et l'outil `ant` ne sont **pas**
distribués par Osmose : ils se téléchargent depuis Anthropic, à votre demande, selon les conditions
d'Anthropic. Les images (qcow2, raw) contiennent des paquets Debian, dont certains sous GPL : qui
redistribue une image doit, selon ces licences, donner aussi accès aux sources correspondantes. Le
manifeste des paquets (`osmose-vps-<arch>.manifest.json`) accompagne chaque image ; les sources
correspondantes se retrouvent sur <https://snapshot.debian.org> à partir des noms et versions qu'il
liste (voir les actions des mainteneurs dans
[docs/conformite-ia.md](docs/conformite-ia.md#actions-pour-les-mainteneurs)). Osmose n'est ni
affilié à OpenAI ni à Anthropic, ni approuvé par eux. ChatGPT, Claude et Claude Code sont des
marques de leurs propriétaires respectifs.
