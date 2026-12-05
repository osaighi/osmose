# Image VPS d'Osmose (mkosi)

Construction : `sudo env OSMOSE_STRICT=1 scripts/build.sh <amd64|arm64>` (paquets `.deb` de
`packaging/` puis `mkosi -C image build`). Résultat : `dist/osmose-vps-<arch>.raw`,
`dist/osmose-vps-<arch>.qcow2` (compressé, avec son `.sha256`) et
`dist/osmose-vps-<arch>.manifest.json` (paquets et versions de l'image). Dernières mesures, sur
la machine de développement sans KVM : amd64 en 324 s (raw : 794 Mio occupés, qcow2 :
325,5 Mio), arm64 en 1 602 s, pendant un test e2e amd64 (797 Mio, 314,4 Mio). Pour arm64 depuis
un hôte x86-64, voir `scripts/arm64-sysroot.sh` et `OSMOSE_ARM64_SYSROOT`.

Tests : `sudo scripts/test-static.sh` (sans VM : shellcheck, nftables, sonde RDP,
apply-desktop, sudo, `osmose-passwd`, détournements dpkg, unités systemd, publication, licences,
paquets de `dist/` à jour), `sudo scripts/test-e2e.sh <arch> [--quick] [--sections …]` (VM
QEMU : démarrage, sécurité, budgets, RDP, bureau, Wine, compte IA). Démarrage manuel :
`scripts/run-qemu.sh <arch> [--detach] [--bios] [--keep-disk]` (arrêt : `--stop`), puis
`ssh -i tests/out/vm-<arch>/id_ed25519 -p 2222 osmose@127.0.0.1`. Sans KVM, QEMU 8.x émule mal
une instruction quand la protection SMAP est active, ce qui tuait Wine : `run-qemu.sh` lance
donc amd64 avec `-cpu max,smap=off` en émulation (sans effet sur un vrai serveur).

## Contenu de ce dossier

| Fichier | Rôle |
|---|---|
| `mkosi.conf` | Debian 13 « trixie », disque GPT, grub, paquets (sans Recommends ni documentation), fichiers à exclure. |
| `mkosi.conf.d/10-x86-64.conf`, `10-arm64.conf` | noyau `linux-image-cloud-*`, grub BIOS+UEFI (amd64) ou UEFI (arm64), consoles, paquets locaux `dist/pkgs-<arch>/`. |
| `repart/<arch>/` | partitions : ESP 512 Mio (grub, noyaux), « BIOS boot » 1 Mio (amd64), racine ext4 réduite au contenu (`Minimize=guess`). |
| `mkosi.skeleton/` | sources APT de l'image (HTTPS, sans `deb-src`). |
| `mkosi.sandbox/` | sources APT utilisées pendant la construction (mêmes dépôts ; remplacent celles que mkosi génère). |
| `mkosi.postinst.chroot` | langues fr/en, root verrouillé, contrôle de `/etc/nftables.conf`, base matérielle de udev compilée dans `/usr/lib/udev/hwdb.bin` (rien à recompiler au premier démarrage), initrd Debian transmis à mkosi. |
| `mkosi.finalize` | nettoyage : traductions hors fr/en, documentation, caches, tout ce qui est propre à une machine (clés, identifiants). |

## Démarrage et noyaux

- grub est installé sur l'ESP (FAT) ; il ne lit que l'ESP : noyaux et initrd sont dans
  `/osmose-vps/` sur l'ESP, menu dans `/grub/grub.cfg`.
- L'initrd est celui de Debian (`initramfs-tools`, `MODULES=most`, xz), généré pendant la
  construction et transmis à mkosi par `$ARTIFACTDIR/io.mkosi.initrd`. mkosi 25 ajoute
  toujours un `kernel-modules.initrd` aux entrées de type 1 : il est réduit aux métadonnées
  (`KernelModulesInitrdExclude=.*`).
- Mises à jour du noyau : les paquets Debian installent dans `/boot` (partition racine) ;
  les crochets `/etc/kernel/postinst.d/zz-osmose-esp`, `/etc/kernel/postrm.d/zz-osmose-esp`
  et `/etc/initramfs/post-update.d/zz-osmose-esp` (paquet `osmose-base`) appellent
  `/usr/libexec/osmose/update-esp`, qui monte l'ESP, y copie noyaux et initrd, retire les
  noyaux désinstallés (jamais celui en cours) et régénère le menu (le plus récent par
  défaut, le précédent en secours) en conservant la ligne de commande du noyau.
- Ligne de commande : consoles `tty0` + série, `transparent_hugepage=never` (sinon
  khugepaged réserve ~45 Mio de `min_free_kbytes` sur un VPS de 1 Gio).

## Premier démarrage

cloud-init (NoCloud, ConfigDrive, OpenStack, EC2… ; rendu réseau systemd-networkd) crée
l'utilisateur `osmose` (clés SSH du fournisseur, mot de passe verrouillé) et agrandit la
racine (`growpart` + `resize2fs`). `osmose-firstboot.service` génère ensuite les clés SSH
de l'hôte, le certificat TLS ECDSA P-256 de xrdp, les clés WireGuard (`wg0`,
`10.77.0.1/24`), le fragment nftables du broker et, en dernier,
`/var/lib/osmose/agent-host-id` (sans saut de ligne final), puis affiche une bannière sur
la console série : empreintes SHA-256 des clés SSH ED25519 et ECDSA (après leur création
par cloud-init) et du certificat RDP, à comparer lors de la première connexion. Le message
reste lisible ensuite avec `journalctl -u osmose-firstboot`.

Le dossier personnel des nouveaux comptes vient de `/etc/skel` (paquet `osmose-base`) : dossiers
de données `Documents`, `Téléchargements`, `Bureau`, `Images`, `Musique`, `Vidéos`, déclarés dans
`~/.config/user-dirs.dirs` (Wine y place les dossiers Windows de l'utilisateur).

## sudo et premier mot de passe

Le compte `osmose` fait tourner la session graphique, `osmosed` et les applications
Windows (isolées par bubblewrap, mais ce bac à sable peut être désactivé dans
`/etc/osmose/osmose.toml`) : il n'a **pas** de `sudo` sans mot de passe. cloud-init
n'écrit aucune règle (`sudo: null` dans `cloud.cfg.d/50-osmose.cfg`, qui remplace la
valeur par défaut `NOPASSWD:ALL` de Debian) ; `sudo` passe par le groupe `sudo` et
demande le mot de passe. Les actions système d'Osmose passent par `osmose-broker`.

Le compte est créé sans mot de passe (SSH par clé). Le premier se définit par SSH avec
`sudo osmose-passwd` : c'est la seule commande sudo sans mot de passe
(`/etc/sudoers.d/50-osmose`, membres d'`osmose-admin`, sans argument). Le script n'agit
que sur le compte appelant et refuse dès qu'un mot de passe existe : un programme de la
session ne peut pas s'en servir pour le remplacer. Ensuite : `passwd`.

## Choix et limites connus

- Fichiers de configuration d'autres paquets (xrdp, nftables, openbox, tint2) : remplacés
  par `dpkg-divert` dans `osmose-base` (xrdp ne lit pas de répertoire de fragments et
  `xrdp-chansrv` lit `/etc/xrdp/sesman.ini` en dur) ; les originaux restent en `.distrib`
  et reviennent à la purge d'`osmose-base`. Le `preinst` gère les deux cas où dpkg
  perdrait sinon la version Debian ou la nôtre (propriétaire dépaqueté mais pas encore
  configuré, cas de la construction ; propriétaire déjà configuré) : voir ses commentaires,
  `scripts/test-static.sh` (base dpkg jetable, trois ordres d'installation) et le contrôle
  de `mkosi.postinst.chroot`, qui fait échouer la construction si un `.distrib` manque.
- Les listes APT ne sont pas incluses dans l'image : `apt-get update` est nécessaire avant
  toute installation. Elles restent compressées, sans traductions ni `srcpkgcache.bin`
  (`/etc/apt/apt.conf.d/51-osmose-lists`) : sans cela, le premier `apt-get update` d'un
  VPS ajoutait ~200 Mio sur `/`. `scripts/test-e2e.sh` mesure le disque après un
  `apt-get update` (`disk.apt-update`).
- `xserver-xorg-core` (exigé par xorgxrdp) dépend de Mesa, donc de LLVM : c'est le plus
  gros poste de l'image (`libllvm19` et `mesa-libgallium`, environ 165 Mio installés). Voir
  `scripts/test-e2e.sh` (section base) pour la liste des paquets les plus volumineux.
- La base matérielle de udev est compilée à la construction : sans cela, le premier démarrage
  la compilait dans `/etc` (13 Mio), ce qui dépassait le délai de 90 s sous émulation arm64 et
  aurait masqué les mises à jour de `/usr/lib/udev/hwdb.bin`.
