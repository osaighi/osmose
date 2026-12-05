# Contribuer à Osmose

Les contributions sont bienvenues : code, tests, documentation, retours d'hébergeurs.

- **Bogue, essai chez un hébergeur, documentation** : ouvrez une *issue* avec le formulaire adapté.
- **Vulnérabilité** : jamais dans une *issue*. Suivez [SECURITY.md](SECURITY.md) (signalement privé
  par l'onglet *Security* du dépôt).
- **Changement important** : décrivez-le d'abord dans une *issue*, pour en discuter avant d'écrire
  le code.

## Construire

Rust ≥ 1.95 (la CI utilise 1.100.1). Les binaires seuls :

```sh
cargo build --workspace --release
```

L'image VPS (root, mkosi 25.3 et les outils listés dans le [README](README.md#building-from-source)) :

```sh
sudo env OSMOSE_STRICT=1 scripts/build.sh amd64     # ou arm64 (voir OSMOSE_ARM64_SYSROOT)
```

## Tester

Avant une *pull request* :

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
sudo scripts/test-static.sh
```

Si l'image ou la configuration du système change, lancez aussi
`sudo scripts/test-e2e.sh <arch> --quick` ; si Wine, le bac à sable ou le broker changent,
`--sections base,wine`. Les tests de bout en bout tournent dans QEMU (une VM neuve par défaut) ;
`scripts/test-static.sh` signale des paquets de `dist/` construits avec d'anciennes sources :
reconstruisez-les. La CI (`.github/workflows/build.yml`) refait ces étapes et construit les deux
images.

Écrivez des tests qui vérifient vraiment un comportement. Dans la *pull request*, ne cochez que ce
que vous avez réellement lancé, et dites ce qui n'a pas pu être vérifié.

## Style du code

- `cargo fmt` (`rustfmt.toml` : édition 2024, lignes de 120 caractères) et clippy sans
  avertissement (`-D warnings`).
- Scripts shell : propres pour `shellcheck` (vérifié par `scripts/test-static.sh`).
- **Légèreté** : chaque dépendance compte (RAM et disque). Le profil *release* est optimisé pour la
  taille.

## Langues

- Fichiers **README** (`README.md` à la racine et dans les sous-répertoires) : **anglais**.
- Documentation détaillée (`docs/`), `CONTRIBUTING.md`, `SECURITY.md` et textes destinés à
  l'**utilisateur** (interface, messages d'erreur) : **français**.
- Textes destinés aux **modèles** (descriptions d'outils, prompts système) : **anglais**.
- Les noms d'Anthropic et d'OpenAI n'apparaissent qu'en texte factuel : jamais « Claude Code » dans un
  libellé d'Osmose, aucun logo tiers (voir [docs/conformite-ia.md](docs/conformite-ia.md)).

## Propriété des composants et contrats

- Chaque composant possède ses répertoires (tableau dans
  [docs/architecture.md](docs/architecture.md#composants-et-propriété-des-fichiers)). Un changement
  dans les fichiers d'un autre composant se demande à son propriétaire.
- **`crates/osmose-proto` est le contrat partagé** (chemins, interfaces D-Bus, actions du broker,
  catalogue d'outils, profil, correctifs Wine), avec l'API publique d'`osmose-ai`. Il ne se modifie
  qu'après accord dans une *issue* ; un changement incompatible incrémente `CONTRACT_VERSION`.

## Sécurité

- Jamais de `sh -c` avec une entrée interpolée : `std::process::Command` avec des arguments séparés,
  chemins absolus pour tout code privilégié, `--` avant les noms de paquets. Validez chaque entrée.
- Les secrets vont dans des fichiers 0600 écrits atomiquement ; ils ne sont jamais journalisés ni
  passés en argument de commande. La sortie d'un modèle n'est jamais exécutée.
- Toute action qui modifie le système passe par une action typée du broker et une confirmation de
  l'utilisateur. Aucune règle `sudo` sans mot de passe nouvelle.
- Le bac à sable de Wine ne doit pas être affaibli : un nouveau chemin visible ou modifiable par les
  programmes Windows se justifie dans la *pull request*.

## Données personnelles et licence

- Le dépôt est public. N'écrivez ni vrais noms, ni vraies adresses électroniques, ni vrais secrets,
  même dans les tests : utilisez `example.com` et des valeurs factices. `scripts/test-static.sh`
  refuse les adresses hors `example.com`, `example.org`, `example.net` et `.invalid`.
- Les contributions sont publiées sous **GPL-3.0-or-later**, la licence du projet. Une nouvelle
  dépendance Rust doit avoir une licence compatible avec la GPL-3.0-or-later (à vérifier soi-même :
  aucun outil ne le contrôle) et la déclarer (`license` ou `license-file` dans son `Cargo.toml`) :
  une licence non déclarée fait échouer la construction des paquets
  (`packaging/third-party-notices.py`).
