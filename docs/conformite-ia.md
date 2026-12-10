# Conformité des comptes IA

Osmose exige que l'utilisateur lie **son propre** compte IA. Ce document rassemble les règles des
fournisseurs qui s'appliquent à chaque mode de connexion, avec leurs sources. Il explique comment
Osmose les respecte et liste les **actions qui incombent aux mainteneurs**.

> Ceci n'est pas un avis juridique. Les pages citées ont été consultées le **3 décembre 2026**, dans
> leur version Markdown (`<url>.md`). Elles évoluent, surtout « Sign in with ChatGPT », qui est en
> préversion. Relisez-les à chaque version d'Osmose et mettez ce document à jour, avec la date.

## Principes communs

- **Un compte par personne, facturé directement.** Chaque utilisateur se connecte lui-même, par le
  flux officiel du fournisseur. L'usage est facturé par le fournisseur à l'utilisateur, selon son
  propre contrat. Le projet Osmose ne paie pas, ne revend pas et n'intermédie aucun usage.
- **Pas de serveur Osmose entre l'utilisateur et le fournisseur.** Les requêtes partent du VPS de
  l'utilisateur, directement vers l'API du fournisseur. Il n'y a pas de télémétrie.
- **Les identifiants restent sur la machine** : fichiers 0600 écrits atomiquement, chiffrés avec
  `systemd-creds --user` quand c'est possible, jamais journalisés (voir [securite.md](securite.md)).
- **Aucune action système sans confirmation**, quel que soit le fournisseur.

| Mode (libellé Osmose) | Flux de connexion | Facturation | Règles applicables |
|---|---|---|---|
| Continuer avec ChatGPT | OAuth « Sign in with ChatGPT » (flux open source : enregistrement dynamique, PKCE, retour loopback) | Forfait ChatGPT de l'utilisateur | [OpenAI](#openai--sign-in-with-chatgpt) |
| Claude (abonnement Pro/Max) | `claude auth login` (Claude Code officiel) | Abonnement Claude de l'utilisateur | [Anthropic](#anthropic--claude-code-et-abonnement-claude) |
| Claude (compte Console, facturation à l'usage) | `ant auth login --no-browser` (CLI officielle) | Organisation Console de l'utilisateur | [Anthropic](#claude-console-ant) |
| Clé API OpenAI | Clé saisie par l'utilisateur | Compte OpenAI Platform de l'utilisateur | [Clés API](#clés-api) |
| Clé API Anthropic | Clé saisie par l'utilisateur | Compte Anthropic de l'utilisateur | [Clés API](#clés-api) |

---

## Anthropic : Claude Code et abonnement Claude

### Sources

- Claude Code, *Legal and compliance* : <https://code.claude.com/docs/en/legal-and-compliance>
- Commercial Terms of Service : <https://www.anthropic.com/legal/commercial-terms>
- Consumer Terms of Service : <https://www.anthropic.com/legal/consumer-terms>
- Usage Policy : <https://www.anthropic.com/legal/aup>
- Trademark Guidelines : <https://www.anthropic.com/legal/trademark-guidelines>

### Règles (citations)

**Faire tourner Claude Code dans un produit** (*Can customers offer Claude Code in their products?*) :

> Unless we've mutually agreed otherwise, preinstalling or running Claude Code in your products or
> services (e.g. in hosted sandboxes or other agent infrastructure) requires agreeing to our
> Commercial Terms of Service and complying with the conditions below:
>
> - **The Claude Code binary must not be modified.** Claude Code must be installed and run as
>   published by Anthropic, and customers may not remove, disable, or restrict any authentication
>   method built into it (including methods that permit signing in with a Claude account or the
>   user's own API key).
> - **Customers may not pay for, resell, or intermediate Claude usage on their end users' behalf.**
>   Each end user must authenticate with their own Anthropic API key, Claude subscription plan
>   credentials, or 3P inference provider credential (Amazon Bedrock, Google Cloud's Agent Platform,
>   Microsoft Foundry). That usage is billed directly to the end user under their own agreement with
>   Anthropic or, for third-party inference providers, with the applicable provider.

**Nom et logo** :

> You can accurately say, in plain text, that your product has Claude Code preinstalled or that it
> runs Claude Code. But you can't use the Claude Code or Anthropic names or logos as part of your own
> product, feature, or company name, in your own logo, or in a way that suggests Anthropic built,
> endorses, or is partnered with your product. Any other use of Anthropic's names or logos is
> governed by our Trademark Guidelines and requires our written permission.

**OAuth et identifiants** (*Authentication and credential use*) :

> **OAuth authentication** is intended exclusively for purchasers of Claude Free, Pro, Max, Ultra,
> Team, and Enterprise subscription plans and is designed to support ordinary use of Claude Code and
> other native Anthropic applications.

> Anthropic does not permit third-party developers to offer Claude.ai login into their own
> applications, or to route requests through Free, Pro, Max, or Ultra plan credentials on behalf of
> their users. Moreover, developers may not collect, store, or intermediate Claude.ai credentials or
> session tokens — sign-in to a Claude account must complete through Anthropic's own flow.

> […] Nor does it prevent an end user from signing in to the unmodified Claude Code binary with their
> own Claude subscription, including where a platform hosts Claude Code as described under *Can
> customers offer Claude Code in their products?* above.

**Limites d'usage** (*Acceptable use*) :

> Advertised usage limits for Pro, Max, and Ultra plans assume ordinary, individual usage of Claude
> Code and the Agent SDK.

**Application des règles** :

> Anthropic reserves the right to take measures to enforce these restrictions and may do so without
> prior notice.

### Mise en œuvre dans Osmose

| Règle | Ce que fait Osmose | Où |
|---|---|---|
| Conditions commerciales pour faire tourner Claude Code dans un produit | `osmosed` lance `claude -p` comme moteur de l'assistant : c'est « running Claude Code in your products ». Les mainteneurs doivent donc accepter les Commercial Terms (voir [Actions](#actions-pour-les-mainteneurs)) | `crates/osmose-ai/src/claude_code.rs` |
| Binaire non modifié | `osm claude install` affiche les conditions puis lance **l'installeur officiel** d'Anthropic (`https://claude.ai/install.sh`), à la demande de l'utilisateur, dans `~/.local/bin/claude`. Osmose ne livre pas Claude Code dans l'image et ne le modifie, ne l'enveloppe ni ne le re-signe jamais. Il ne l'appelle qu'avec ses options officielles : `-p` (la demande arrive sur l'entrée standard), `--output-format stream-json`, `--verbose`, `--strict-mcp-config`, `--mcp-config`, `--tools ""`, `--allowedTools "mcp__osmose__*"`, `--append-system-prompt-file` (copie privée 0600 des consignes), `--system-prompt-snapshot off` et `--resume`. S'y ajoutent `claude --version` et `claude auth status`, `login`, `logout`. Version minimale : **2.1.257** (première à offrir `--system-prompt-snapshot`) ; plus ancienne, l'assistant demande `claude update` | `crates/osm/src/install.rs`, `crates/osmose-ai/src/claude_code.rs` |
| Aucune méthode d'authentification retirée ou bridée | La connexion lance `claude auth login` tel quel. Toutes les méthodes du binaire restent disponibles : l'utilisateur peut lancer `claude` directement, avec son compte Claude, une clé API ou un fournisseur tiers. Les options `--tools ""` et `--strict-mcp-config` restreignent les **outils** (sécurité), pas l'authentification | `crates/osmose-ai/src/claude_code.rs` |
| Connexion par le flux d'Anthropic ; ni collecte ni stockage d'identifiants | Osmose ne lit **jamais** `~/.claude*` ni aucun jeton Claude. L'état de connexion vient de `claude auth status` (code de sortie + JSON) | `crates/osmose-ai/src/claude_code.rs` |
| Ni paiement, ni revente, ni intermédiation | L'utilisateur se connecte avec son abonnement, qui lui est facturé directement. Osmose ne fournit aucun compte ni aucune clé | — |
| Nom et logo | Le libellé du mode est « Claude (abonnement Pro/Max) ». Des tests garantissent qu'aucun libellé de mode de compte (`Provider::label_fr`, `provider_roundtrip`) ni le libellé du demandeur dans le dialogue de confirmation (`external_requester_label_follows_naming_rules`) ne contient « Claude Code ». Osmose n'affiche aucun logo d'Anthropic. La documentation dit simplement qu'Osmose « peut exécuter Claude Code » | `crates/osmose-proto/src/assistant.rs` |
| Usage individuel ordinaire | Chaque utilisateur Unix a ses propres identifiants (répertoire personnel). La documentation demande un compte par personne | — |

### Claude Console (`ant`)

Source : *CLI authentication options*,
<https://platform.claude.com/docs/en/cli-sdks-libraries/cli/authentication>.

> `ant auth login` lets you call the API without creating or managing an API key. It opens a
> browser-based OAuth flow against the Claude Console […]. On a remote host or in any environment
> without a local browser, pass `--no-browser` to print the authorize URL and paste the returned code
> back into the terminal.

> Interactive sign-in is intended for local development and scripting on your own machine. For
> non-interactive workloads such as CI, servers, and containers, use Workload Identity Federation
> instead.

Osmose installe `ant` depuis ses publications GitHub officielles (`osm claude-console install`, somme
SHA-256 vérifiée, licence Apache-2.0). La connexion lance `ant auth login --no-browser`, et le jeton
s'obtient à la demande avec `ant auth print-credentials --access-token`. L'usage relève des Commercial
Terms et est facturé à l'organisation Console de l'utilisateur.

**Point d'attention** : la connexion interactive vise « your own machine ». Osmose s'en sert pour
l'assistant personnel et interactif de l'utilisateur, sur son propre VPS. Pour un usage proche d'une
charge de serveur (automatisations sans personne derrière), préférez le mode « Clé API Anthropic ».

---

## OpenAI : Sign in with ChatGPT

### Sources

- Vue d'ensemble (flux open source) : <https://developers.openai.com/siwc/token-sharing-open-source>
- Enregistrement et connexion : <https://developers.openai.com/siwc/token-sharing-open-source/sign-in>
- Comptes et sessions : <https://developers.openai.com/siwc/token-sharing-open-source/profiles-and-sessions>
- VM auto-hébergées : <https://developers.openai.com/siwc/token-sharing-open-source/self-hosted-vms>
- Limites de la préversion : <https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations>
- Erreurs et reprise : <https://developers.openai.com/siwc/token-sharing-open-source/errors-and-recovery>
- Référence des jetons : <https://developers.openai.com/siwc/token-sharing-open-source/token-reference>
- Interface : <https://developers.openai.com/siwc/ui-ux-guidelines> ; libellés des boutons :
  <https://developers.openai.com/siwc/website>
- Formulaire partenaires : <https://openai.com/form/sign-in-with-chatgpt-interest/>

### Champ d'application : open source et auto-hébergé

> These docs explain ChatGPT plan usage for open-source and locally hosted apps. If you're interested
> in offering it in a paid or remotely hosted app, complete the interest form.

Osmose est un logiciel libre que l'utilisateur installe et fait tourner lui-même, sur sa propre
machine virtuelle. C'est le cas « self-hosted VM » que la documentation décrit explicitement.

**Hors de ce champ** : toute offre **payante ou hébergée** où un tiers fait tourner Osmose pour des
utilisateurs avec la connexion ChatGPT. Par exemple, un hébergeur qui vendrait des VPS Osmose
préconfigurés, ou un service Osmose géré. Une telle offre doit d'abord passer par le formulaire
partenaires d'OpenAI et obtenir son accord. Le projet Osmose ne propose aucune offre de ce type.

### Identifiant d'hôte (`ext_agent_host_id`)

> Generate and persist a stable `ext_agent_host_id` for each host separately. Choose and persist the
> host ID before its first sign-in. Use an opaque value, not an email, user ID, or other
> user-identifying value. A host ID is not an authentication credential.

> An issued `client_id` can be reused across different agent hosts for the same user and workspace,
> but each host must have its own distinct host identifier.

Ce que fait Osmose :

- `osmose-firstboot` génère `urn:uuid:<UUID v4>` **au premier démarrage de chaque VPS**, dans
  `/var/lib/osmose/agent-host-id` (0644, sans saut de ligne final). La valeur n'est jamais figée dans
  l'image : les tests le vérifient (`image.not-baked`, et `agent-host-id.unique` entre deux
  instances).
- Un VPS **cloné** depuis un instantané garde l'identifiant de l'original. Après un clonage, lancez
  `sudo rm /var/lib/osmose/agent-host-id` puis redémarrez : le premier démarrage est rejoué et crée
  un nouvel identifiant.
- `agent_name_hint` vaut toujours `Osmose` (`osmose_proto::AGENT_NAME_HINT`).

### VPS : le retour loopback

> A `127.0.0.1` callback reaches the computer running the browser, not the remote VM. Complete OAuth
> locally with the same tool/client for the same user and workspace you will use on the VM.

> Preserve the host ID assigned to the VM when importing the credentials so a copied laptop ID does
> not overwrite it.

> This procedure transfers an existing credential session. Host-specific usage attribution and
> revocation of ChatGPT plan access for transferred sessions are not yet available.

Osmose propose trois chemins. Le pas-à-pas est dans
[acces-distant.md](acces-distant.md#connexion-chatgpt-depuis-un-vps).

1. **Tunnel SSH** (`ssh -N -L 1455:127.0.0.1:1455 osmose@IP`) : le navigateur de l'ordinateur revient
   sur `http://127.0.0.1:1455/auth/callback`, transmis à l'écoute du VPS. L'autorisation se fait
   alors **directement pour le VPS**, avec son propre identifiant d'hôte. L'URI de retour reste
   conforme : loopback `127.0.0.1`, chemin `/auth/callback`, seul le port peut varier, jamais
   `localhost`.
2. **Adresse de retour collée** : après l'autorisation, le navigateur affiche une erreur sur
   `http://127.0.0.1:…/auth/callback?…`. L'utilisateur colle cette adresse dans Osmose, qui vérifie
   `state` puis échange le code avec son vérificateur PKCE, que seul le VPS connaît.
3. **Import d'identifiants** (`osm login chatgpt --import <fichier>`) : c'est la procédure de
   transfert de la documentation. L'`ext_agent_host_id` local du VPS est conservé.

### Exigences techniques de la préversion

Selon les *Preview limitations*, Osmose envoie `POST /v1/responses` avec `store: false`,
`stream: true`, l'historique complet dans `input` (sans `previous_response_id`), et les consignes dans
`instructions` (aucun élément `role: system`). Les outils sont regroupés dans un `namespace`
`osmose`. Osmose n'envoie aucun des champs non pris en charge (`background`, `conversation`,
`max_output_tokens`, `max_tool_calls`, `metadata`, `moderation`, `prompt`, `prompt_cache_retention`,
`safety_identifier`, `temperature`, `top_logprobs`, `top_p`, `truncation`, `user`…) et aucun outil
hébergé. Une réponse ne compte comme réussie que sur `response.completed`. Les détails sont dans
[architecture.md](architecture.md).

Côté jetons : Osmose vérifie l'ID token (signature JWKS, `iss`, `aud`, `exp`, `nonce`) et la présence
de la portée `chatgpt.tokens.use.direct`. Le stockage est un fichier 0600 atomique. Les
rafraîchissements sont sérialisés, avec remplacement conjoint des jetons. Les erreurs terminales
effacent les jetons et gardent le `client_id`. Si le serveur rejette le `client_id` lui-même
(`invalid_client`, `unauthorized_client`), l'enregistrement est oublié et refait à la connexion
suivante. La déconnexion appelle le `revocation_endpoint`.
Durées de vie : jeton d'accès 1 h, jeton de rafraîchissement 30 jours, renouvelé à chaque
rafraîchissement (*Token reference*).

### Limites d'usage

> For ChatGPT Plus users, the five-hour usage limit is shared across all apps where they use their
> ChatGPT plan, including private and open-source clients. Usage in one app contributes to the same
> five-hour usage total, and no app receives a separate allowance. The five-hour usage limit does not
> apply for Pro users.

L'utilisateur peut aussi fixer, dans ses réglages ChatGPT, une limite propre à chaque application.
Les erreurs `subscription_sharing_*` (forfait non éligible, limite atteinte, service indisponible,
fonction non prise en charge…) sont traduites en messages français. Ceux-ci renvoient à
<https://chatgpt.com/settings/usage> (`crates/osmose-ai/src/responses.rs`).

### Marque et interface

> The recommended labels are **Continue with ChatGPT** and **Sign in with ChatGPT**.

> Use approved OpenAI branding and assets, with a clear, accessible label such as **Continue with
> ChatGPT**.

Le libellé d'Osmose est **« Continuer avec ChatGPT »** (`ProviderKind::Chatgpt.label_fr()`).
Recommandations des *UI/UX guidelines* et leur mise en œuvre dans l'interface graphique
(`osmose-shell`) :

- [x] bouton **« Continuer avec ChatGPT »**, en premier dans la liste des comptes de la porte
  d'accès, sous forme de bouton noir (blanc en thème sombre) au libellé exact. **Sans logo, par
  choix** : nous n'avons trouvé aucune ressource ChatGPT approuvée, téléchargeable et accompagnée de
  conditions de redistribution (les logos n'apparaissent que dans les illustrations des
  recommandations). Le bouton reste donc en texte seul, ce que les recommandations permettent
  (« a clear, accessible label »). Voir l'action 4 ci-dessous ;
- [x] après la **première** liaison ChatGPT seulement, la fenêtre **« Vous utilisez votre forfait
  ChatGPT »** explique que les requêtes d'Osmose utilisent le forfait et se gèrent dans les réglages
  ChatGPT, avec un bouton **« Compris »**. Elle s'affiche une fois par compte Unix (indicateur
  `~/.local/state/osmose/chatgpt-plan-intro-seen`, 0600), y compris par-dessus la porte d'accès ;
- [x] sous la zone de saisie de l'assistant : **« Utilise le forfait ChatGPT »** et **« Gérer
  l'utilisation »**. Le bureau n'a pas de navigateur : « Gérer l'utilisation » ouvre une fenêtre qui
  affiche <https://chatgpt.com/settings/usage>, la copie dans le presse-papiers (partagé avec le
  client RDP) et la propose en code QR ;
- [x] limite atteinte : carte **« Limite d'utilisation atteinte »**, avec « Gérer l'utilisation »
  comme action principale, et bandeau d'avertissement sous la zone de saisie ;
- [x] les modes sont distingués : chaque choix de compte de la porte d'accès décrit sa facturation,
  et le compte relié s'affiche, dans la porte d'accès comme dans l'assistant, avec son mode :
  « Forfait ChatGPT », « Abonnement Claude Pro/Max », « Claude Console · facturation à l'usage »,
  « Clé API OpenAI · facturation à l'usage », « Clé API Anthropic · facturation à l'usage ». Un test
  vérifie qu'ils sont tous différents (`account_modes_are_distinct`).

Ces écrans ont été vérifiés à l'œil avec un agent factice
(`crates/osmose-shell/examples/mock_assistant.rs`, variables `MOCK_PROVIDER` et
`MOCK_USAGE_LIMIT=1`) sur un bus de session privé (`dbus-run-session`) sous Xvfb. Les captures
d'écran de cette vérification ne sont pas dans le dépôt (le dossier `tests/out/` n'est pas versionné) :
pour les refaire, lancer l'exemple (`cargo run -p osmose-shell --example mock_assistant`) puis
`osmose-shell` sur ce bus, et capturer l'écran. Ils n'ont pas encore été vus avec un vrai compte
ChatGPT. La détection de la limite repose sur le début du
message d'échec (`osmose_proto::assistant::USAGE_LIMIT_PREFIX`), faute de code d'erreur structuré
dans le contrat D-Bus.

La page des recommandations n'a pas pu être relue le 4 décembre 2026 (page de contrôle anti-robot à
la place du texte) : les citations ci-dessus datent du 3 décembre 2026.

---

## Clés API

Pour les modes « Clé API OpenAI » et « Clé API Anthropic », l'utilisateur fournit sa propre clé. Les
conditions de son contrat avec le fournisseur s'appliquent (OpenAI : conditions de la plateforme API
et politiques d'usage ; Anthropic : Commercial Terms et Usage Policy). Anthropic le confirme :

> This does not restrict how customers provision and manage their own API keys or third-party
> inference provider credentials […] provided the resulting usage is billed to the key owner under
> their agreement with Anthropic (or the applicable provider) and is not resold or intermediated as
> described above.

Dans Osmose, la clé se saisit masquée. Elle n'est jamais acceptée en argument de commande et ne passe
pas par la conversation. Elle est stockée dans un fichier 0600, chiffré quand c'est possible.

---

## Actions pour les mainteneurs

À faire (sauf mention *fait*), et à vérifier à chaque version :

1. **Anthropic : accepter les Commercial Terms.** Dans le mode « Claude (abonnement Pro/Max) »,
   Osmose fait tourner Claude Code dans son produit (`osmosed` lance `claude -p`). Les mainteneurs doivent accepter les Commercial Terms of Service au
   nom du projet et garder une trace de la date et de la version. En cas de doute sur le cadre, ou
   pour un accord spécifique, contacter Anthropic : <https://www.anthropic.com/contact-sales>.
2. **Anthropic : binaire intact.** Toujours installer Claude Code par l'installeur officiel, à la
   demande de l'utilisateur. Ne jamais le modifier, ne jamais retirer ni bloquer une méthode de
   connexion. À chaque version de Claude Code, vérifier que les options utilisées existent toujours
   (`claude --help`).
3. **Anthropic : nommage.** « Claude Code » n'apparaît qu'en texte factuel (« Osmose peut exécuter
   Claude Code »), jamais dans un nom de produit ou de fonction, ni avec un logo. Vérifier le libellé
   « Claude (abonnement Pro/Max) » au regard des Trademark Guidelines. Toute autre utilisation des
   noms ou logos d'Anthropic demande une autorisation écrite.
4. **OpenAI : marque.** Garder le libellé « Continuer avec ChatGPT ». Le bouton est aujourd'hui en
   texte seul. N'y ajouter un logo ChatGPT que s'il provient de ressources **approuvées par OpenAI**
   avec des conditions qui autorisent sa redistribution dans un logiciel libre (à demander à OpenAI
   si besoin). Garder cochée la liste de contrôle des *UI/UX guidelines* ci-dessus et la revérifier
   avec un vrai compte ChatGPT.
5. **OpenAI : périmètre.** Osmose reste open source et auto-hébergé. Aucune offre payante ou hébergée
   avec « Sign in with ChatGPT », par le projet ou par des partenaires, sans passer par le formulaire
   <https://openai.com/form/sign-in-with-chatgpt-interest/> et sans accord d'OpenAI. Le rappeler aux
   hébergeurs qui voudraient distribuer Osmose.
6. **OpenAI : identifiants d'hôte.** Ne jamais figer `agent-host-id` dans une image (le test e2e
   `image.not-baked` le vérifie ; la CI le lancera aussi). Garder `agent_name_hint = "Osmose"` constant.
7. **Suivi des sources.** Relire les pages citées avant chaque version : la préversion ChatGPT, les
   règles d'authentification et les limites d'usage changent. Mettre à jour ce document et sa date.
8. **Usage individuel.** La documentation utilisateur doit continuer de dire « un compte par
   personne », et le partage d'un abonnement entre plusieurs personnes ne doit pas être facilité.
9. **Dépôt officiel** — *fait* : le dépôt du projet est <https://github.com/osaighi/osmose>. Le code
   et la documentation y renvoient (`Cargo.toml`, paquets Debian, actions polkit, unité du broker,
   `SECURITY.md`, formulaires d'*issue*). En cas de déménagement (par exemple vers une organisation
   dédiée), changer l'adresse partout d'un coup.

Avant la première publication du dépôt, puis à chaque version :

10. **Adresse du mainteneur des paquets.** Le champ `Maintainer` de
    `packaging/debian/osmose.control.in` et `osmose-base.control.in` porte aujourd'hui une adresse
    factice (`maintainers@example.com`). La remplacer par une adresse que le projet contrôle (par
    exemple l'adresse *noreply* GitHub du propriétaire, de la forme `<id>+<compte>@users.noreply.github.com`,
    ou une adresse dédiée), dans les deux fichiers, ajouter cette adresse précise aux exceptions du
    contrôle « adresses électroniques factices » de `scripts/test-static.sh` (sinon il échoue), puis
    reconstruire `dist/`. Ne jamais utiliser la
    forme `<compte>@users.noreply.github.com` sans identifiant numérique : elle désigne le compte
    GitHub `<compte>`, qui peut appartenir à quelqu'un d'autre (`scripts/test-static.sh` la refuse).
11. **Identité des commits.** Avant le premier commit, vérifier `git config --show-origin --list` :
    l'auteur, l'adresse et la signature des commits deviennent publics et permanents à la
    publication. Ne pas hériter de l'identité ou de la configuration de signature d'une machine de
    construction ; passer au besoin l'identité confirmée par le propriétaire à chaque commande
    (`git -c user.name=… -c user.email=… commit`).
12. **Signalement privé des vulnérabilités.** Activer *Private vulnerability reporting* dans les
    réglages du dépôt (*Settings → Code security*) : il est désactivé par défaut, et
    [SECURITY.md](../SECURITY.md) ainsi que les formulaires d'*issue* y renvoient.
13. **Sources des images publiées** — *fait* (automatisé par le job `release`). Les images
    contiennent des paquets Debian sous GPL, dont le noyau (GPLv2). Pour chaque étiquette `vX.Y.Z`,
    la CI publie dans la même release que les images : leurs manifestes et listes de paquets
    sources (`osmose-vps-<arch>.manifest.json`, `osmose-vps-<arch>.sources.tsv`), les paquets
    sources Debian aux versions exactes installées (`Source` et `Built-Using` de chaque paquet,
    noyau compris) dans `osmose-<tag>-debian-sources-<N>.tar`, les sources d'Osmose à l'étiquette
    avec leurs crates (`osmose-<tag>-sources.tar.xz`), `SOURCES.md` et `SHA256SUMS` (voir
    [CONTRIBUTING.md](../CONTRIBUTING.md#publier-une-version)). La GPLv2 (section 3) n'accepte pas
    un simple renvoi vers un serveur tiers comme <https://snapshot.debian.org>, et le manifeste ne
    liste que les paquets binaires : le noyau n'y apparaît que par `Built-Using`. Règles à tenir :
    - jamais de publication sans les sources complètes : le job échoue avant toute écriture si une
      seule source manque ou ne se vérifie pas ; ne jamais contourner ce contrôle ni publier une
      image à la main ;
    - garder les fichiers de sources d'une release aussi longtemps que ses images : ne jamais les
      supprimer seuls ;
    - les images ne deviennent des artefacts de CI que pour une étiquette `v*` dont la
      construction et les tests de bout en bout ont réussi, pour un jour, le temps de passer au job
      de publication ; les branches et les *pull requests* n'en produisent pas (vérifié par
      `scripts/test-static.sh`) ;
    - ne jamais republier une image ailleurs (hébergeur, autre dépôt, miroir) sans ses sources ;
      le rappeler aux hébergeurs et aux redistributeurs.

    Les archives de Hangover republiées par la CI (`wine-sources`) sont accompagnées de l'archive
    de leurs sources ; garder les deux ensemble.
14. **Licences des dépendances.** Vérifier à chaque version que `packaging/third-party-notices.py`
    produit les avis sans erreur (une dépendance sans licence déclarée fait échouer la construction
    des paquets), que Slint reste utilisé sous GPL-3.0-only (voir le README, section License), et
    que les avis et licences de la bibliothèque standard de Rust (liée statiquement dans chaque
    binaire, ajoutés par `packaging/build-deb.sh` depuis la chaîne Rust utilisée) figurent à la fin
    de `/usr/share/osmose/licences/dependances-rust.txt.gz`.
