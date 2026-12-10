# Feuille de route

L'ordre des jalons est indicatif. Chaque étape doit tenir les principes d'Osmose : légèreté mesurée,
sécurité par défaut, aucune action de l'IA sans confirmation, compte IA de l'utilisateur facturé
directement.

## Jalon 1 : image VPS amd64 / arm64 (en cours)

Image Debian 13 minimale pour VPS (qcow2/raw) : bureau à distance WireGuard → RDP, agent IA avec cinq
modes de compte, broker système, applications Linux (apt) et Windows (Wine/Hangover à la demande),
CLI `osm`. Tests de bout en bout dans QEMU.

Fait et vérifié dans QEMU, sans accélération (détails dans
[l'état du projet](../README.md#project-status)) : démarrage, premier démarrage, accès SSH, RDP en
TLS 1.3, session graphique et porte d'accès (amd64), serveur WireGuard, pas de `sudo` sans mot de
passe (hors `osmose-passwd`), budgets de ressources, Wine 32 et 64 bits dans un bac à sable en liste
blanche sur amd64 (Wine 10.0 de Debian) et sur arm64 (Hangover 11.0, VM émulée), y compris la
préparation du préfixe quand elle dépasse les 5 minutes d'attente de Wine (arm64 émulé). Les écrans
requis par OpenAI existent et ont été vérifiés avec un agent factice (voir
[conformite-ia.md](conformite-ia.md#marque-et-interface)). Dépôt public choisi :
<https://github.com/osaighi/osmose>.

Reste à faire pour clore le jalon :

- **Wine sur arm64** : essais sur une **vraie machine arm64**, dont la durée du premier lancement
  (environ 14 minutes en émulation, préparation du préfixe comprise, voir
  [applications-windows.md](applications-windows.md#arm64--préparation-du-préfixe)) ; texte affiché
  incomplet dans les programmes x86-64 sous Hangover 11.0 (arguments de `printf` vides, nombres
  manquants), à comprendre puis à signaler en amont ou à contourner par une autre version ;
- session RDP, bureau et porte d'accès à vérifier aussi sur **arm64** ;
- **tunnel WireGuard réel** testé de bout en bout (client → RDP), et le verrouillage SSH avec lui.
  L'hôte de test actuel n'a pas de module WireGuard : RDP n'est vérifié qu'à travers un tunnel SSH ;
- essais avec de **vrais comptes** pour chacun des cinq modes, dont les écrans ChatGPT avec un vrai
  forfait ;
- vérifier dans un vrai gestionnaire de fichiers (pcmanfm) qu'un lanceur `.desktop` neutralisé par
  le bac à sable ne s'exécute plus ;
- publication des images (*Releases*) : automatisée par la CI pour les étiquettes `vX.Y.Z`
  (empreintes, manifestes, provenance et sources correspondantes dans la même release, voir
  [CONTRIBUTING.md](../CONTRIBUTING.md#publier-une-version)) ; reste à publier la première version
  et à faire des essais chez plusieurs hébergeurs ;
- actions des mainteneurs (voir [conformite-ia.md](conformite-ia.md#actions-pour-les-mainteneurs)) :
  accepter les Commercial Terms d'Anthropic, choisir l'adresse du mainteneur des paquets
  (aujourd'hui factice), vérifier l'identité git du premier commit, activer le signalement privé des
  vulnérabilités.

## Jalon 2 : distribution et mises à jour

- **Dépôt apt Osmose signé** : les paquets `osmose` et `osmose-base` reçoivent des mises à jour comme
  le reste de Debian (`unattended-upgrades`, avec une origine dédiée). La clé de signature est hors
  ligne et les publications sont reproductibles. Aujourd'hui, ces paquets n'évoluent qu'en
  reconstruisant l'image.
- **Petit agent de métadonnées en Rust** à la place de cloud-init. Il prendrait en charge les clés
  SSH, le nom d'hôte, le réseau et l'agrandissement de la racine pour les sources courantes (NoCloud,
  ConfigDrive, OpenStack, EC2 et hébergeurs compatibles). But : retirer Python de l'image de base et
  gagner en RAM, en disque et en temps de démarrage.

## Jalon 3 : Osmose sur PC

- **ISO de bureau + installateur** pour PC physiques et machines virtuelles locales. Bureau local,
  sans passer par RDP, avec le même assistant et le même broker.
- **Secure Boot** : chaîne shim → grub → noyau signés par Debian. Les composants propres à Osmose
  seront signés, et les mises à jour de l'ESP (`update-esp`) adaptées.

## Jalon 4 : plateforme graphique, sécurité du bureau et applications

- **Passage à Wayland** avec le compositeur **labwc** (proche d'Openbox), si l'accès distant reste
  aussi léger et sûr qu'aujourd'hui. Il faudra valider un serveur de bureau à distance compatible
  Wayland. C'est aussi une mesure de sécurité : sous X11, tout programme de la session peut lire le
  clavier et simuler des clics dans les autres fenêtres, y compris dans les dialogues de
  confirmation (voir [securite.md](securite.md#risques-résiduels)).
- **Agent polkit dans la session** : aujourd'hui, polkit accorde sans mot de passe les actions du
  broker aux membres d'`osmose-admin`, donc à tout programme natif lancé par l'utilisateur, dans la
  limite des actions typées. Avec un agent polkit, les actions sensibles (accès distant d'abord)
  demanderaient le mot de passe, gardé quelques minutes (`auth_self_keep`).
- **Confirmation vérifiable par le broker** : que le broker puisse vérifier lui-même qu'une action a
  été confirmée dans l'interface, au lieu de faire confiance à l'appelant.
- **Wine WoW64** : un Wine 64 bits capable de lancer les programmes 32 bits sans paquets i386. Plus
  besoin d'activer l'architecture i386, et environ deux fois moins de disque pour Wine.
- **Bac à sable de Wine plus complet** : filtrage des appels système (seccomp), taille maximale des
  tmpfs (`~/.cache`, `/tmp`), son, neutralisation des lanceurs déposés dès leur création (et pas
  seulement à la fin du programme), et mise à jour des préfixes existants quand Wine change de
  version.
- **Contrat D-Bus plus précis** : état de chaque fournisseur, type d'échec structuré (au lieu du début
  du message, pour la limite d'utilisation), distinction entre un refus et une confirmation restée
  sans réponse, et oubli explicite de l'enregistrement ChatGPT (aujourd'hui automatique seulement).
- Logo ChatGPT sur le bouton « Continuer avec ChatGPT », si OpenAI fournit une ressource approuvée et
  redistribuable.
- **Flatpak et distrobox à la demande** : des applications de Flathub et d'autres distributions,
  installées seulement si besoin, toujours par des actions typées et confirmées.
- **Interface adaptative** : le bureau s'ajuste au profil (niveau, usages, accessibilité) au-delà du
  thème, de la taille du texte et des favoris d'aujourd'hui. L'utilisateur garde la main sur ce qui
  est mémorisé.

## Jalon 5 : autonomie et accès

- **Petit modèle local hors ligne** pour les tâches simples : diagnostic de base, classement,
  réponses courtes sans réseau ou quand le compte IA est indisponible. Il serait facultatif et
  installé à la demande, dans le respect des budgets de RAM et de disque.
- **Accès web HTTPS optionnel** : ouvrir le bureau depuis un navigateur, sans client RDP. Désactivé
  par défaut, avec une authentification forte et le même niveau d'exigence que le tunnel WireGuard.

## Hors champ (pour l'instant)

- Rendu 3D accéléré sur VPS (pas de GPU chez la plupart des hébergeurs).
- Offre hébergée ou payante d'Osmose avec connexion ChatGPT : elle demanderait un accord préalable
  avec OpenAI (voir [conformite-ia.md](conformite-ia.md)).
