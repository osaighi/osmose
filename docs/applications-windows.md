# Applications Windows sur Osmose

Osmose lance des programmes Windows (`.exe`, `.msi`, `.bat`) avec **Wine**. Wine n'est pas dans
l'image de base, pour la garder légère : il s'installe **à la demande**, une fois. Chaque programme
tourne ensuite dans un **bac à sable** et dans son propre **préfixe** (son « disque C: » et son
registre). L'assistant aide quand un programme refuse de démarrer. Il propose des correctifs pris dans
une **liste fermée**, et vous les confirmez un par un.

> **État (jalon 1)**
> - **amd64** : vérifié dans une VM de test (QEMU sans accélération). `osm wine install` installe
>   Wine 10.0 de Debian ; des programmes 32 et 64 bits s'exécutent dans le bac à sable, et deux
>   programmes sondes confirment l'isolement (30 vérifications chacun).
> - **arm64** : vérifié dans une VM émulée (QEMU sans accélération). `osm wine install` installe
>   Hangover 11.0 ; des programmes 32 et 64 bits s'exécutent dans le bac à sable, et les deux sondes
>   confirment l'isolement (30 vérifications chacune). Le premier lancement, préparation du préfixe
>   comprise, y a pris environ 14 minutes (voir [arm64 : préparation du préfixe](#arm64--préparation-du-préfixe)). Rien
>   n'a été essayé sur une vraie machine arm64.
> - Sur les deux architectures, les dossiers Windows (Bureau, Téléchargements, Documents…) sont bien
>   ceux de l'utilisateur.
> - **Limite constatée avec Hangover 11.0** (VM émulée) : les programmes **x86-64** affichent un
>   texte incomplet. `printf` y reçoit des arguments vides (le programme de test affiche
>   « (Windows .) » au lieu de « osmose-ok-64 (Windows 6.2) »), et la sonde 64 bits, qui n'appelle
>   pas `printf`, affiche ses codes d'erreur sans leurs chiffres. Les fichiers que ces programmes
>   écrivent sont corrects et leurs vérifications passent ; les programmes 32 bits ne sont pas
>   touchés. La cause n'est pas établie (émulation x86-64 par FEX en mode ARM64EC, elle-même sous
>   QEMU) et n'a pas été recherchée sur une vraie machine.

## Installer Wine

Au choix :

- demandez à l'assistant (« je voudrais lancer un programme Windows ») : il propose l'outil
  `install_wine`, que vous confirmez ;
- ou, en terminal : `osm wine install` ;
- ou lancez directement un programme Windows : s'il manque, Osmose propose d'installer Wine.

L'installation est faite par `osmose-broker` (root). Elle suit `/usr/share/osmose/wine-sources.toml`,
qui fixe la source pour chaque architecture. Ni l'assistant ni l'utilisateur ne peuvent passer une
autre source ou une URL. Trois méthodes existent :

```toml
[amd64]
method = "apt"                       # paquets des dépôts Debian
packages = ["wine", "wine64", "wine32:i386", "bubblewrap"]
foreign_architectures = ["i386"]     # facultatif ; « i386 » seulement, et seulement sur amd64

[arm64]
method = "archive"                   # archive tar épinglée, dont on extrait certains .deb
packages = ["bubblewrap"]            # paquets des dépôts installés en même temps
[arm64.archive]
url = "https://github.com/AndreRH/hangover/releases/download/hangover-11.0/hangover_11.0_debian13_trixie_arm64.tar"
sha256 = "…"                         # empreinte de l'archive
max_bytes = 268435456                # taille maximale acceptée
[[arm64.archive.members]]            # un bloc par .deb à extraire
name = "hangover-wine_11.0~trixie_arm64.deb"
sha256 = "…"
package = "hangover-wine"

# method = "debs" : .deb épinglés un par un
# [[<arch>.debs]]
# url = "https://…"                  # HTTPS uniquement
# sha256 = "…"
```

Dans tous les cas, le broker :

- active l'architecture i386 si elle est demandée et absente (`dpkg --add-architecture i386`), puis
  rafraîchit les index APT. Si l'installation échoue, il la retire, sauf si un paquet i386 est déjà
  installé (il le dit alors) ;
- pour une archive ou des `.deb` : télécharge en HTTPS uniquement, avec une taille plafonnée, **vérifie
  les SHA-256**, puis n'extrait de l'archive que les `.deb` listés (fichiers ordinaires aux noms exacts,
  chacun avec son propre SHA-256 ; un chemin absolu ou `..` fait refuser toute l'archive) ;
- **simule** l'installation, refuse toute installation qui retirerait un paquet, puis installe avec
  `apt-get install --no-remove`.

**Espace disque** (mesures dans les VM de test) :

| | amd64 | arm64 |
|---|---|---|
| Wine (une fois pour la machine) | +1 604 Mio (Wine 10.0 de Debian, 64 et 32 bits, 175 paquets i386) | +2 244 Mio (Hangover 11.0) |
| Modèle de préfixe (une fois par utilisateur et par version de Wine) | ~1,36 Gio | ~2,0 Gio |
| Chaque application | ~3 Mio, plus ce qu'elle installe | ~3 Mio, plus ce qu'elle installe |

Prévoyez aussi de la mémoire : 2 Gio de RAM sont conseillés. Un petit programme a fait monter la
mémoire utilisée de la VM (1 Gio) à 217–233 Mio sur amd64 et 122–139 Mio sur arm64 ; le premier,
qui prépare le modèle de préfixe, à 244 Mio sur amd64 et 247 Mio sur arm64.

Durée de l'installation dans les VM de test, sans accélération : 738 s sur amd64, 1 167 s sur arm64.
Pendant l'installation, aucun programme n'a été arrêté par le filtre d'appels système du broker (les
scripts des paquets i386 s'exécutent normalement sur amd64).

## amd64 : Wine de Debian, 32 et 64 bits

Sur un VPS x86-64, Osmose utilise **Wine 10, le paquet de Debian 13**, mis à jour avec la
distribution. Chaque préfixe est en 64 bits (`WINEARCH=win64`). Le `wine64` de Debian 13 n'est pas
compilé en mode WoW64 : les programmes **32 bits** passent par `wine32`, qui vient de l'architecture
i386. Osmose n'active donc i386 (`dpkg --add-architecture i386`) qu'au moment d'installer Wine, et pas
avant. C'est ce qui pèse le plus lourd (175 paquets i386). Une version WoW64 de Wine, qui éviterait
i386, est prévue ([feuille de route](feuille-de-route.md)).

## arm64 : Hangover (Wine + émulation x86 ciblée)

Sur un VPS ARM (Ampere, Graviton…), les programmes Windows x86 doivent être émulés. Osmose utilise
**[Hangover](https://github.com/AndreRH/hangover)**. Wine y est compilé pour ARM64 et tourne
**nativement**. Seul le code de l'application est émulé, par des émulateurs fournis sous forme de
DLL Windows :

- programmes **x86-64** : FEX, en mode ARM64EC (`libarm64ecfex.dll`, par défaut) ;
- programmes **x86 32 bits** : par la couche WoW64 de Wine, avec FEX (`libwow64fex.dll`) ou Box64
  (`wowbox64.dll`).

Choix avancé de l'émulateur, avec les variables de Hangover : `HODLL64` pour le 64 bits, `HODLL`
pour le 32 bits, par exemple `HODLL=libwow64fex.dll`.

Hangover publie, pour chaque version, **une archive** par distribution :
`hangover_<version>_debian13_trixie_arm64.tar`. Osmose l'utilise directement (`method = "archive"`) :
`wine-sources.toml` épingle l'archive officielle et les quatre `.deb` utiles (`hangover-wine`,
`hangover-libarm64ecfex`, `hangover-libwow64fex`, `hangover-wowbox64`) par leurs SHA-256. DXVK, aussi
présent dans l'archive, n'est pas extrait : il ne sert pas sans GPU. La tâche `wine-sources` de la CI
(`.github/workflows/build.yml`, lancement manuel) prépare ce fragment pour une nouvelle version et peut
publier un miroir des `.deb`.

L'émulation a un coût : comptez une vitesse nettement inférieure à celle d'un processeur x86
équivalent, surtout pour les programmes 32 bits.

### arm64 : préparation du préfixe

Le premier programme Windows lancé par un utilisateur prépare le modèle de préfixe avec
`wineboot --init` (voir [Préfixes](#préfixes--un-modèle-partagé-une-couche-par-application)). Dans
la VM arm64 de test (QEMU sans accélération), le premier lancement, préparation du préfixe comprise,
a pris 842 s (environ 14 minutes), contre 137 s dans la VM amd64. Voici ce qui se passe sous
émulation :

1. Wine n'attend que 5 minutes la fin de la préparation : le `wineboot` lancé par Osmose se termine
   alors avec le code 53, alors que la préparation continue en arrière-plan.
2. `osmose-winrun` n'arrête pas les processus Wine qui restent : pour `wineboot --init`, il attend
   la fin de tous les processus Wine du bac à sable, dans la limite de 45 minutes sur arm64
   (20 minutes sur amd64).
3. Le préfixe est ensuite examiné. Il est complet (registre, `system32` et profil de l'utilisateur
   présents) : le modèle est gardé, avec un avertissement dans le journal du modèle
   (`~/.local/state/osmose/wine-logs/template-<version>-<arch>.log`) et sur la sortie d'erreur
   d'`osmose-winrun` : « wineboot a renvoyé le code 53, mais le préfixe est complet (…) : modèle
   conservé. »

Le premier programme (préparation comprise) a ainsi pris 842 s, et les suivants 66 à 74 s. Pendant
la préparation, le message affiché annonce « de quelques minutes à un quart d'heure sur une machine
lente » sur arm64 (« une à quelques minutes » sur amd64). Sur une vraie machine arm64, la préparation est probablement bien plus rapide,
mais ce n'est pas vérifié.

Dans le journal du modèle, la ligne `failed to start C:\windows\sysarm32\rundll32.exe: c0000135`
apparaît aussi quand la préparation réussit : Hangover n'a pas de partie ARM 32 bits, et elle est
sans conséquence.

## Lancer une application

- **Double-cliquez** sur un `.exe` ou un `.msi` dans le gestionnaire de fichiers : ces fichiers sont
  associés à `osmose-winrun`.
- **Demandez à l'assistant** (« lance l'installeur que j'ai téléchargé ») : il utilise
  `run_windows_app`, que vous confirmez. Le chemin doit se trouver dans votre dossier personnel.
- **En terminal** : `osmose-winrun run ~/Téléchargements/setup.exe`. `osmose-winrun list` affiche les
  applications connues.

Les dossiers de données `~/Documents`, `~/Téléchargements`, `~/Bureau`, `~/Images`, `~/Musique` et
`~/Vidéos` sont créés avec le compte et déclarés dans `~/.config/user-dirs.dirs` (`/etc/skel`, paquet
`osmose-base`). Pour un compte plus ancien, `osmose-winrun` les crée avant de préparer le premier
modèle, sans jamais suivre de lien symbolique : sans `~/.config/user-dirs.dirs`, il crée les dossiers
manquants et ce fichier ; si le fichier existe déjà, il ne le modifie pas et crée seulement
`Documents` et `Téléchargements` s'ils manquent (sous leur nom français ou anglais). Wine relie alors
les dossiers Windows de l'utilisateur (Bureau, Téléchargements, Documents, Musique, Images, Vidéos)
à ces dossiers, ce qui a été vérifié dans les VM de test : ce qu'un programme Windows y enregistre
arrive chez vous, pas dans son préfixe. Ce sont les seuls endroits de votre dossier personnel où un
programme Windows peut écrire (voir [Le bac à sable](#le-bac-à-sable)).

Le premier programme lancé par un utilisateur prépare le **modèle de préfixe**. Dans la VM amd64 de
test, sans accélération, ce premier lancement a pris 137 s (préparation comprise), puis les
suivants 11 à 15 s ; sur arm64 émulé, 842 s puis 66 à 74 s (voir
[arm64 : préparation du préfixe](#arm64--préparation-du-préfixe)). Un vrai serveur est nettement
plus rapide, mais n'a pas été mesuré. Pendant la préparation, un autre
programme Windows lancé par le même utilisateur l'annonce (« Wine est en cours de préparation pour
une autre application Windows… ») et attend.

Les programmes installés par un installeur **n'apparaissent pas dans le menu** : la création
d'entrées de menu par Wine est désactivée, car ces entrées lanceraient Wine hors du bac à sable.
Relancez-les en demandant à l'assistant, qui les retrouve (`list_installed_apps`), ou en ouvrant leur
`.exe` dans le dossier de l'application (`~/.local/share/osmose/wine/<app_id>/upper/drive_c/…`,
dossier masqué) : il s'exécute dans le préfixe de l'application qui l'a installé.

## Le bac à sable

Chaque processus Wine (programme, installeur, correctif, préparation du préfixe) tourne dans un bac à
sable **bubblewrap** :

- pas de bus D-Bus : un programme Windows ne peut appeler ni le broker système ni l'assistant ;
- système en lecture seule ; `/tmp` et `/run` privés et vides ;
- votre dossier personnel est vu en **liste blanche** : le programme n'y voit que les **dossiers de
  données** `~/Documents`, `~/Téléchargements`, `~/Bureau`, `~/Images`, `~/Musique`, `~/Vidéos` (ou
  `Downloads`, `Desktop`, `Pictures`, `Music`, `Videos`), modifiables s'ils sont de vrais dossiers et
  non des liens symboliques (lecteur `Z:`), vos polices et `~/.config/user-dirs.dirs` en lecture
  seule, un `~/.cache` vide et son propre préfixe. **Tout le reste est invisible** : fichiers de
  démarrage, programmes (`~/.local/bin`, Claude Code…), réglages du bureau, historiques, identifiants
  de tous vos logiciels (`~/.ssh`, `~/.gnupg`, Claude, `gh`, nuages, navigateurs, messageries…),
  configurations WireGuard des appareils, données d'Osmose (dont vos identifiants IA et les préfixes
  des autres applications), y compris les fichiers qu'Osmose ne connaît pas ;
- les liens symboliques ne contournent rien : si un fichier de démarrage ou de configuration est un
  lien vers un dossier de données (`~/.gitconfig` → `~/Documents/dotfiles/gitconfig`), sa cible y
  reste en lecture seule ; si c'est un lien depuis un dossier d'identifiants (`~/.aws/credentials` →
  `~/Documents/…`), sa cible y est masquée. Osmose cherche ces liens dans tout le dossier personnel
  hors dossiers de données, jusqu'à cinq niveaux de profondeur, à chaque lancement ;
- dans les dossiers de données, les métadonnées de dépôts que des outils exécutent d'eux-mêmes
  (`.git`, `.hg`, `.envrc`, `.vscode`, jusqu'à trois niveaux de profondeur) sont en lecture seule :
  un programme Windows ne peut pas y glisser un crochet git ou un `core.fsmonitor` ;
- après la fin du programme, Osmose rétablit les droits des dossiers de données, retire le droit
  d'exécution des fichiers modifiés pendant l'exécution et rend illisible tout lanceur Linux
  (`.desktop`) déposé (un gestionnaire de fichiers l'exécuterait hors du bac à sable) ; une
  notification le signale ;
- si votre dossier personnel est trop grand pour être entièrement examiné, Osmose ne prend pas de
  risque : les dossiers de données passent en lecture seule pour ce lancement, et un avertissement
  l'explique ;
- `~/.cache` est remplacé par un dossier vide, effacé à la fin du programme : le cache de vos autres
  applications n'est ni lu ni modifié ;
- un programme situé ailleurs dans votre dossier personnel est visible avec son dossier, en lecture
  seule (refusé s'il se trouve dans un dossier protégé, comme `~/.ssh`) ; hors du dossier personnel
  (clé USB, `/opt`…), son dossier ou le fichier seul est visible, en lecture seule ;
- l'affichage passe par le serveur X de la session : le programme reçoit le fichier d'autorisation X
  (`~/.Xauthority`), en lecture seule.

Le réseau reste accessible : installeurs, mises à jour et logiciels en ligne en ont besoin.

Le bac à sable est **activé par défaut**. Seul l'administrateur (root) peut le désactiver, ce qui est
déconseillé : `[wine] sandbox = false` dans `/etc/osmose/osmose.toml`, pris en compte seulement si ce
fichier appartient à root et n'est modifiable ni par le groupe ni par les autres. Si bubblewrap manque
ou si le noyau refuse les espaces de noms utilisateur, le programme n'est pas lancé et un message
l'explique.

## Préfixes : un modèle partagé, une couche par application

| Élément | Emplacement |
|---|---|
| Modèle de préfixe (une fois par utilisateur et par version de Wine, jamais modifié) | `~/.local/share/osmose/wine/template-<version>-<arch>/` |
| Couche propre à l'application (ce qu'elle installe ou modifie) | `~/.local/share/osmose/wine/<app_id>/upper/` (+ `work/`, `lower`) |
| Recette (correctifs mémorisés) | `~/.local/share/osmose/wine-recipes/<app_id>.toml` |
| Journal des exécutions (complété à chaque lancement ; renommé en `<app_id>.log.1` au-delà de 2 Mio) | `~/.local/state/osmose/wine-logs/<app_id>.log` |
| Journal de création du modèle (sortie de `wineboot --init`) | `~/.local/state/osmose/wine-logs/template-<version>-<arch>.log` |

Dans le bac à sable, le modèle et la couche de l'application sont superposés (overlayfs) : chaque
application voit un préfixe Wine complet, mais seules ses différences occupent de la place (environ
3 Mio pour un petit programme, au lieu de 1,36 Gio pour un préfixe complet). Un composant installé
pour une application ne touche pas les autres. Un modèle que plus aucune application n'utilise est
supprimé.

- Création du modèle : un préfixe est jugé complet s'il a `system.reg`, `user.reg`, `userdef.reg`,
  `drive_c/windows/system32` et le profil de l'utilisateur, que `wineboot` écrit dans le registre à la
  toute fin de la préparation. Si `wineboot --init` se termine normalement avec un code non nul mais
  que le préfixe est complet, le modèle est gardé et un avertissement est écrit dans son journal
  (c'est ce qui se passe sur arm64 émulé, avec le code 53 : voir
  [plus haut](#arm64--préparation-du-préfixe)) ; sinon (préfixe incomplet, plantage, processus tué
  par un signal), il est supprimé et le message d'erreur donne le journal, qui garde la sortie de
  `wineboot` et l'état du préfixe. Un modèle incomplet (préparation interrompue, version précédente
  d'Osmose) est reconstruit au lancement suivant.
- La préparation a une durée maximale (20 min sur amd64, 45 min sur arm64), qui court jusqu'à la fin
  de **tous** ses processus Wine : Osmose ne les arrête pas plus tôt, même quand le `wineboot` lancé
  se termine avant eux. Au-delà, la préparation est arrêtée avec son bac à sable et le modèle est
  supprimé. Un programme lancé pendant la préparation du modèle pour une autre application
  l'annonce (« Wine est en cours de préparation pour une autre application Windows… ») et attend au
  plus cette durée plus 5 minutes. Les commandes d'administration des correctifs (`reg`, `winecfg`,
  `winetricks`), elles, ne laissent que 60 s aux processus Wine qui leur survivent.
- Les préfixes **complets** créés auparavant (`<app_id>/drive_c`…) continuent de fonctionner. C'est
  aussi la seule disposition possible si le bac à sable est désactivé.
- Une seule exécution à la fois par application (« déjà en cours d'exécution »).
- Quand Wine est mis à jour, les applications existantes gardent leur ancien modèle et Wine met à jour
  leur préfixe dans leur propre couche, ce qui peut copier beaucoup de fichiers ; les nouvelles
  applications utilisent un nouveau modèle. Ce cas n'a pas encore été testé.

L'identifiant `<app_id>` vient du nom de l'exécutable, ou du nom de produit inscrit dans le
programme pour un nom générique comme `setup.exe` (minuscules, chiffres, tirets). Il est **stable** :
le même programme retrouve toujours son préfixe et sa recette. Il est réservé au premier fichier qui
l'utilise (empreinte SHA-256 enregistrée dans `~/.local/share/osmose/wine/.ids/`) : un autre fichier
au même nom, ou qui se donne le même nom de produit, reçoit un identifiant suivi de sa propre
empreinte (`setup-1a2b3c4d`), donc un préfixe séparé. Il ne peut ni lire les données d'une autre
application ni modifier son registre. Pour repartir de zéro avec une application, fermez-la, puis
supprimez sa couche et sa recette :

```sh
chmod -R u+rwX ~/.local/share/osmose/wine/<app_id>       # overlayfs laisse un dossier work/work en mode 000
rm -rf ~/.local/share/osmose/wine/<app_id> ~/.local/share/osmose/wine-recipes/<app_id>.toml
```

## Correctifs assistés par l'IA

Quand un programme échoue, `osmose-winrun` le signale par une notification. Il cherche dans le
journal de Wine des signatures connues : exception non gérée, faute de page, débordement de pile,
**DLL manquante**, échec de chargement. Il demande ensuite un diagnostic à l'assistant. Le journal
lui est transmis comme une **donnée non fiable** : il est nettoyé, tronqué (80 lignes) et placé dans
un bloc délimité. L'assistant ne peut agir que par l'outil `apply_wine_fix`, et seulement avec l'un
de ces correctifs :

| Type | Valeurs autorisées |
|---|---|
| Composant winetricks | `corefonts`, `tahoma`, `vcrun2005`, `vcrun2008`, `vcrun2010`, `vcrun2012`, `vcrun2013`, `vcrun2022`, `dotnet40`, `dotnet48`, `dotnetdesktop8`, `d3dx9`, `d3dcompiler_47`, `gdiplus`, `msxml3`, `msxml6`, `riched20`, `mfc42`, `vb6run`, `quartz`, `xact`, `msls31`, `comctl32` |
| Remplacement de DLL | nom de DLL (`[a-z0-9_]`, 32 caractères au plus) ; mode `native`, `builtin`, `native,builtin`, `builtin,native` ou désactivée |
| Version de Windows simulée | `winxp`, `win7`, `win8`, `win81`, `win10`, `win11` |
| Bureau virtuel | activé (fenêtre de 1280×800, utile sous RDP pour certains programmes) ou désactivé |

Chaque correctif est **confirmé** par vous, appliqué au seul préfixe de l'application (dans le bac à
sable), puis **mémorisé dans sa recette**. Il est réappliqué aux lancements suivants. L'assistant
n'exécute jamais de commande libre. Cette liste est définie dans `crates/osmose-proto/src/wine.rs`.

**winetricks n'est pas disponible par défaut** : il est dans la section `contrib` de Debian, que
l'image n'active pas. Les correctifs « composant winetricks » répondent alors que winetricks n'est
pas installé. Les autres correctifs (DLL, version de Windows, bureau virtuel) fonctionnent ; le
changement de version de Windows et le remplacement de DLL ont été vérifiés dans le bac à sable.
Activer `contrib` pour installer winetricks est possible mais n'a pas été testé avec Osmose.

## Limites

- **Pas de GPU sur un VPS.** Le rendu 3D passe par le processeur (Mesa, en logiciel), et le bac à
  sable ne donne pas accès à `/dev/dri`. Les jeux récents, les logiciels de CAO ou de montage vidéo
  lourds et tout ce qui exige DirectX 11/12 ou Vulkan avec de bonnes performances ne sont pas
  réalistes. Les applications de bureautique, de gestion, les utilitaires et les anciens logiciels
  sont la cible.
- **Pas de son** : le bac à sable masque le serveur de son, et la redirection audio RDP est
  désactivée. Pas de périphériques locaux non plus (redirection des disques désactivée).
- **Pas de pilotes ni d'anti-triche.** Ce qui installe un pilote Windows (matériel USB, dongles de
  protection, anti-triche, VPN Windows) ne fonctionne pas.
- **Écriture limitée aux dossiers de données** (voir [Le bac à sable](#le-bac-à-sable)) : un
  programme « portable » qui enregistre ses réglages à côté de son `.exe` ne peut le faire que s'il
  se trouve dans l'un de ces dossiers (copiez-le dans `~/Téléchargements`). Un dossier de données
  qui est un lien symbolique est en lecture seule. Les fichiers qu'un programme Windows écrit dans
  ces dossiers sont des fichiers ordinaires : les ouvrir ensuite avec une application Linux revient
  à ouvrir un fichier téléchargé. Un programme Windows peut aussi modifier ou supprimer les fichiers
  de ces dossiers. `~/.cache` est vidé à chaque lancement. Quand un dossier de données contient la
  cible d'un lien protégé (par exemple `~/.bashrc` qui mène à `~/Documents/dotfiles/bashrc`), cette
  cible est en lecture seule et les dossiers qui y mènent ne peuvent être ni renommés ni supprimés ;
  le reste du dossier reste modifiable. Un lanceur `.desktop` créé par un programme Windows est rendu
  illisible après son exécution : recréez-le vous-même si vous en avez besoin. **Tant que le
  programme tourne**, ce contrôle n'a pas encore eu lieu : n'ouvrez pas un lanceur ou un script
  apparu dans ces dossiers pendant son exécution. De même, le programme peut changer les droits
  d'un dossier de données pendant son exécution ; ils sont rétablis à la fin.
- **Pas d'entrées de menu** pour les programmes installés (voir plus haut).
- **Une exécution à la fois** par application.
- **Le bac à sable protège vos fichiers et les bus système, pas l'affichage.** Comme tout programme
  graphique sous X11, un programme Windows peut lire le clavier et simuler des saisies dans d'autres
  fenêtres de la session, y compris dans un dialogue de confirmation d'Osmose ou un terminal
  ouvert. Il garde aussi l'accès au réseau. Il n'y a pas de filtre seccomp. Ne lancez que des
  programmes de confiance (voir [securite.md](securite.md#risques-résiduels)).
- **arm64** : vérifié seulement dans une VM émulée, rien sur une vraie machine arm64 ; la première
  premier lancement, préparation du préfixe comprise, y a pris environ 14 minutes (voir
  [arm64 : préparation du préfixe](#arm64--préparation-du-préfixe)) ; les programmes x86-64 y
  affichent un texte incomplet (voir l'état en tête de page).
- **Compatibilité variable** : tout programme ne fonctionne pas, même avec des correctifs.
  L'assistant le dit honnêtement plutôt que d'essayer indéfiniment.
- **Licences** : les licences de vos logiciels Windows vous regardent. Les composants installés par
  winetricks (polices, runtimes Visual C++, .NET…) sont téléchargés depuis les sites de leurs
  éditeurs, sous leurs licences.
