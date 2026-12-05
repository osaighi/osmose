## Objet

<!-- Ce que change cette pull request, et pourquoi. Référencez l'issue liée (« Corrige #123 »). -->

## Composant(s) concerné(s)

<!-- Voir le tableau de propriété dans docs/architecture.md. -->

## Vérifications

<!-- Cochez ce que vous avez réellement lancé et collez le résultat (PASS / FAIL / SKIP) plus bas. -->

- [ ] `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`
- [ ] `sudo scripts/test-static.sh` (scripts shell, nftables, sudo, APT, Wine ; sans root, une partie
      des vérifications donne SKIP)
- [ ] `sudo scripts/test-e2e.sh <arch> --quick` si l'image, les paquets ou la configuration du système
      changent ; `--sections base,wine` si Wine, le bac à sable ou le broker changent
- [ ] Textes destinés à l'utilisateur en français, textes destinés aux modèles en anglais
- [ ] Sécurité : pas de `sh -c` ni d'entrée interpolée dans une commande, arguments séparés, chemins
      absolus pour le code privilégié, entrées validées, aucun secret dans les journaux
- [ ] Broker : nouvelle action typée, validée et confirmée ; aucune règle `sudo` sans mot de passe
      ajoutée ; bac à sable de Wine non affaibli
- [ ] Aucune donnée personnelle ni vrai secret (noms, adresses électroniques, clés) : valeurs
      factices et `example.com` uniquement
- [ ] Contrats (`crates/osmose-proto`, API publique d'`osmose-ai`) inchangés, ou changement convenu
      et `CONTRACT_VERSION` incrémenté
- [ ] Documentation à jour (README, `docs/`), y compris les risques résiduels
      ([docs/architecture.md](../docs/architecture.md#risques-résiduels)) si la sécurité change

## Non vérifié / limites connues

<!-- Ce qui n'a pas pu être testé, et pourquoi. -->
