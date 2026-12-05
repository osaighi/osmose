# Accès distant au bureau Osmose

Le bureau d'Osmose s'ouvre en deux temps : d'abord un **tunnel WireGuard** chiffré vers le VPS, puis
une **connexion bureau à distance (RDP)** vers `10.77.0.1`, à l'intérieur du tunnel. Depuis Internet,
seuls SSH (clés uniquement) et WireGuard répondent. Le bureau à distance n'est jamais exposé.

```
 Appareil ──WireGuard (UDP 51820)──▶ wg0 (10.77.0.1) ──RDP, TLS 1.3──▶ xrdp ──▶ votre session
 Poste admin ──SSH (TCP 22, clés)──▶ sshd     (après « osm remote lockdown on » : SSH par le tunnel seulement)
```

## 1. Préparer le serveur

Au premier démarrage, Osmose affiche une **bannière** sur la console du VPS (console série ou console
web de l'hébergeur, souvent appelée « journal de la console » ou « console log »). Elle donne
l'adresse IP, les étapes suivantes et les **empreintes** des clés d'hôte SSH (ED25519 et ECDSA) et du
certificat RDP. Une fois connecté, vous la retrouvez dans le journal :
`journalctl -u osmose-firstboot`.

Connectez-vous en SSH avec la clé donnée à l'hébergeur. À la première connexion, `ssh` affiche
l'empreinte de la clé du serveur (`ED25519 key fingerprint is SHA256:…`) : comparez-la avec celle de
la bannière avant de répondre `yes`. Si elles diffèrent, ne vous connectez pas. Sans accès à la
console, vous ne pouvez que faire confiance à cette première connexion. Autorisez ensuite un
appareil :

```sh
ssh osmose@IP_DU_VPS
osm remote add-device laptop
```

- Le nom de l'appareil s'écrit en minuscules, chiffres et tirets, 32 caractères au plus (`laptop`,
  `telephone`, `pc-bureau`…). Chaque appareil reçoit sa propre adresse, de `10.77.0.2` à
  `10.77.0.254`, et sa propre paire de clés.
- La commande affiche la **configuration WireGuard** de l'appareil et son **QR code**, à scanner avec
  un téléphone (terminal à fond sombre, assez grand). Cette configuration contient la clé privée de
  l'appareil. Elle n'est montrée qu'à vous, jamais à l'assistant, et n'est pas conservée sur le
  serveur.
- Avec `-o laptop.conf`, elle est aussi enregistrée dans un fichier lisible par vous seul.
  Récupérez-le depuis votre ordinateur, puis effacez-le du serveur :
  ```sh
  scp osmose@IP_DU_VPS:laptop.conf .
  ssh osmose@IP_DU_VPS rm laptop.conf
  ```
- Depuis le bureau, quand l'assistant ajoute un appareil, la fenêtre de la configuration propose
  « Enregistrer dans mon dossier » : le fichier va dans `~/.config/osmose/appareils/` (dossier 0700,
  fichier 0600), invisible des programmes Windows. Effacez-le aussi une fois l'appareil configuré.
- **Mot de passe du bureau** : la connexion RDP demande le mot de passe de votre compte, qui n'en a
  pas au départ (connexion SSH par clé seulement). `osm remote add-device` propose de le définir.
  Sinon, lancez :
  ```sh
  sudo osmose-passwd
  ```
  C'est la seule commande que `sudo` lance sans mot de passe. Elle ne s'applique qu'à votre compte,
  demande le mot de passe deux fois (10 caractères au moins) et refuse d'agir si votre compte en a
  déjà un. Ce mot de passe sert aussi pour `sudo`. Pour le changer ensuite : `passwd`.
- **Empreinte du certificat RDP**, à comparer lors de la première connexion. Elle figure dans la
  bannière. Par SSH (le certificat n'est lisible que par root et xrdp) :
  ```sh
  sudo openssl x509 -noout -fingerprint -sha256 -in /etc/xrdp/cert.pem
  ```

La configuration du client utilise l'adresse publique du VPS (`Endpoint = IP:51820`) et ne fait
passer dans le tunnel que le trafic vers le serveur (`AllowedIPs = 10.77.0.1/32`) : votre navigation
ne passe pas par le VPS. Si le VPS est derrière un NAT, ou si vous préférez un nom de domaine,
renseignez le point d'accès dans `/etc/osmose/osmose.toml`, puis recréez l'appareil (révocation puis
ajout) :

```toml
[remote]
endpoint = "vps.example.org:51820"
```

Pensez aussi au **pare-feu de l'hébergeur** (groupes de sécurité), s'il existe : ouvrez-y `22/tcp` et
`51820/udp`.

## 2. Se connecter depuis chaque système

Dans tous les cas, la cible RDP est **`10.77.0.1`**, l'utilisateur est **`osmose`** (ou le compte que
vous avez créé, membre du groupe `osmose-remote`), et le mot de passe est celui défini plus haut.

### Windows 10 / 11

1. Installez **WireGuard pour Windows** (<https://www.wireguard.com/install/>).
2. *Importer un ou des tunnels depuis un fichier* → `laptop.conf` → **Activer**.
3. Ouvrez **Connexion Bureau à distance** (`mstsc`) ou **Windows App**. Ordinateur : `10.77.0.1`.
4. À l'avertissement de certificat, affichez-le et comparez l'empreinte SHA-256 avec celle du
   serveur. Si elles sont identiques, cochez « Ne plus me demander » et continuez.
5. L'écran de connexion d'Osmose s'affiche : saisissez l'utilisateur et le mot de passe.

xrdp n'accepte pas NLA (CredSSP). Si votre client l'exige, désactivez-la. Avec `mstsc`, enregistrez
la connexion (*Afficher les options* → *Enregistrer sous*), puis ajoutez ces lignes au fichier
`.rdp` :

```
full address:s:10.77.0.1
username:s:osmose
enablecredsspsupport:i:0
authentication level:i:2
```

### macOS

1. Installez **WireGuard** depuis le Mac App Store.
2. *Import Tunnel(s) from File…* → `laptop.conf` → **Activate**.
3. Installez **Windows App** (anciennement *Microsoft Remote Desktop*) depuis le Mac App Store.
4. **+** → *Add PC* : `10.77.0.1`, compte utilisateur `osmose`.
5. Au premier accès, *Show Certificate* : vérifiez l'empreinte SHA-256, puis acceptez.

### Linux

Tunnel avec `wg-quick` (paquet `wireguard-tools`) :

```sh
sudo apt install wireguard-tools
sudo install -m 600 laptop.conf /etc/wireguard/osmose.conf
sudo wg-quick up osmose                    # arrêt : sudo wg-quick down osmose
sudo systemctl enable --now wg-quick@osmose   # facultatif : au démarrage
```

Si vous utilisez NetworkManager : `nmcli connection import type wireguard file laptop.conf`.

Client RDP :

- **Remmina** (`sudo apt install remmina remmina-plugin-rdp`) : protocole RDP, serveur `10.77.0.1`,
  utilisateur `osmose`. Dans *Avancé*, mettez *Protocole de sécurité* sur **TLS**.
- **FreeRDP 3**, en épinglant l'empreinte du certificat (hexadécimal en minuscules, sans `:`) :
  ```sh
  xfreerdp3 /v:10.77.0.1 /u:osmose /sec:tls /dynamic-resolution \
      /cert:fingerprint:sha256:0123abcd…
  ```
  `/cert:tofu` accepte et mémorise le certificat à la première connexion.

### Android et iOS

1. Installez **WireGuard** (Google Play ou App Store).
2. **+** → *Scanner un QR code* : scannez le QR code affiché par `osm remote add-device telephone`.
   Vous pouvez aussi importer le fichier `.conf`. Activez le tunnel.
3. Installez **Windows App** (anciennement *Remote Desktop*).
4. Ajoutez un PC : `10.77.0.1`, compte `osmose`. Acceptez le certificat après avoir vérifié son
   empreinte.

## 3. Lier un compte IA depuis un VPS

Au premier bureau, la **porte d'accès** propose de lier un compte. En SSH, tout se fait aussi avec
`osm login <fournisseur>`. `osm status` affiche le résultat.

### Connexion ChatGPT depuis un VPS

« Sign in with ChatGPT » renvoie votre navigateur vers `http://127.0.0.1:1455/auth/callback`. Cette
adresse désigne la machine **qui fait tourner le navigateur**, pas le VPS. Trois solutions :

**A. Tunnel SSH (recommandé).** Sur votre ordinateur :

```sh
ssh -N -L 1455:127.0.0.1:1455 osmose@IP_DU_VPS
```

Dans une autre session SSH, lancez `osm login chatgpt`, puis ouvrez dans le navigateur de votre
ordinateur l'adresse affichée. Quand vous êtes connecté par SSH, `osm` affiche lui-même la commande de
tunnel adaptée. Si le port 1455 est déjà pris sur le VPS, Osmose en choisit un autre : reprenez le
port affiché. Le retour du navigateur traverse le tunnel jusqu'au VPS, et la connexion se termine
toute seule.

**B. Coller l'adresse de retour.** Sans tunnel, ou depuis la porte d'accès avec un téléphone :
ouvrez l'adresse (ou scannez le QR code) et autorisez Osmose. Le navigateur affiche alors une erreur
sur une adresse `http://127.0.0.1:…/auth/callback?code=…&state=…`. Copiez **toute l'adresse** et
collez-la dans `osm login chatgpt` (qui l'attend) ou dans la porte d'accès. Ne la collez nulle part
ailleurs : le code qu'elle contient ne sert qu'une fois et n'est utilisable qu'avec un secret (PKCE)
que seul le VPS possède.

**C. Importer des identifiants.** Si Osmose est déjà connecté sur une autre machine, transférez son
fichier d'identifiants par un canal sûr (`scp`), puis lancez
`osm login chatgpt --import fichier.json`. L'identifiant d'hôte du VPS est conservé. Supprimez
ensuite le fichier importé.

### Claude (abonnement) et Claude Console

- `osm login claude` lance la connexion officielle de Claude Code (`claude auth login`) dans le
  terminal. Si `claude` n'est pas encore installé, Osmose propose `osm claude install`. Suivez les
  consignes affichées par le programme : ouvrez l'adresse dans votre navigateur et, si on vous le
  demande, recopiez le code.
- `osm login claude-console` lance `ant auth login --no-browser` : ouvrez l'adresse affichée, puis
  collez le code renvoyé. Installez l'outil avant si besoin : `osm claude-console install`.
- Clés API : `osm login openai` ou `osm login anthropic`. La clé se saisit masquée.

## 4. Verrouiller SSH (recommandé)

Une fois qu'un appareil se connecte correctement par le tunnel :

```sh
osm remote lockdown on
```

SSH n'est alors plus joignable depuis Internet, seulement par le tunnel : `ssh osmose@10.77.0.1`,
tunnel actif. Pour éviter de vous enfermer dehors, Osmose **refuse** de verrouiller si aucun appareil
ne s'est encore connecté par le tunnel, ou si le tunnel n'est pas actif. Pour rouvrir SSH :
`osm remote lockdown off`, depuis le tunnel. `osm remote list` indique l'état du verrouillage.

## 5. Gérer et révoquer les appareils

```sh
osm remote list              # appareils, adresses, dernière connexion
osm remote revoke laptop     # révocation immédiate (retiré de wg0 et de la configuration)
```

- Révoquez **immédiatement** un appareil perdu ou volé. Changez aussi votre mot de passe (`passwd`),
  au cas où il aurait été enregistré dans le client RDP.
- Tant que SSH est verrouillé, le dernier appareil ne peut pas être révoqué : désactivez d'abord le
  verrouillage, ou ajoutez un autre appareil.
- Pour remplacer la configuration d'un appareil (nouvelles clés), révoquez-le puis ajoutez-le de
  nouveau.

## 6. Dépannage

| Symptôme | Causes probables | Que faire |
|---|---|---|
| Le tunnel ne s'établit pas (aucune « dernière poignée de main » dans l'application WireGuard ni dans `osm remote list`) | `51820/udp` bloqué par le pare-feu de l'hébergeur ; mauvaise adresse dans `Endpoint` (VPS derrière un NAT, adresse privée) ; appareil révoqué | Ouvrez `51820/udp` chez l'hébergeur. Si `osm remote add-device` a signalé une adresse privée, définissez `remote.endpoint` puis recréez l'appareil. Côté serveur : `sudo wg show` |
| Tunnel actif, mais RDP ne répond pas | Service xrdp arrêté ; mauvaise adresse RDP | Testez `ping 10.77.0.1`, puis le port : `nc -vz 10.77.0.1 3389` (Linux/macOS) ou `Test-NetConnection 10.77.0.1 -Port 3389` (Windows). Sur le serveur : `osm doctor`, `systemctl status xrdp xrdp-sesman` |
| « Échec de la connexion » à l'écran de connexion, ou session refermée aussitôt | Pas de mot de passe défini ; compte hors du groupe `osmose-remote` ; trop d'essais | Premier mot de passe : `sudo osmose-passwd` (ensuite : `passwd`) ; vérifiez `id` ; ajoutez un compte au groupe avec `sudo usermod -aG osmose-remote <compte>`. Journal : `journalctl -u xrdp-sesman -n 50` |
| Le client exige NLA / erreur CredSSP | xrdp ne propose que TLS | Désactivez NLA : `enablecredsspsupport:i:0` dans le `.rdp`, *TLS* dans Remmina, `/sec:tls` avec FreeRDP |
| L'empreinte du certificat a changé | Certificat régénéré (réinstallation) ou interception | **Arrêtez-vous.** Comparez avec `sudo openssl x509 -noout -fingerprint -sha256 -in /etc/xrdp/cert.pem` (par SSH) avant d'accepter |
| Écran noir ou affichage lent | Mémoire saturée ; résolution ou couleurs trop élevées pour la connexion | `free -m` sur le serveur ; baissez la résolution ou la profondeur de couleurs côté client. Une session déconnectée reste ouverte : la reconnexion la retrouve |
| Plus d'accès SSH après le verrouillage | Tunnel inactif ou appareil révoqué | Réactivez le tunnel et connectez-vous à `10.77.0.1`. Sinon, ouvrez une session sur la console web de l'hébergeur avec votre mot de passe, puis `osm remote lockdown off`. En dernier recours, en mode de secours, videz la table de `/etc/osmose/nftables.d/ssh.nft` (laissez `table inet osmose_ssh {` suivi de `}`) |
| `ssh -L 1455:…` : « Address already in use » | Un autre outil utilise déjà le port 1455 sur votre ordinateur | Fermez-le, ou utilisez la méthode B (adresse collée) |
| Connexion ChatGPT : « limite d'utilisation atteinte » | Limite du forfait ou limite propre à Osmose | Consultez <https://chatgpt.com/settings/usage> |
| Clavier incorrect dans la session | Disposition du système différente de la vôtre | Demandez à l'assistant de régler le clavier (par ex. « passe le clavier en français »), ou réglez la disposition dans votre client RDP |

`osm doctor` résume l'état des services, les erreurs récentes du journal et les tentatives de
connexion SSH refusées.
