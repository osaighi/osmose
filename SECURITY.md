# Politique de sécurité

## Signaler une vulnérabilité

**Ne publiez pas de vulnérabilité dans une *issue*, une *pull request* ou une discussion publique.**

Signalez-la en privé par le signalement privé de GitHub (*private vulnerability reporting*) :

- onglet **Security** du dépôt, bouton **Report a vulnerability** ;
- ou directement : <https://github.com/osaighi/osmose/security/advisories/new>.

Seuls les mainteneurs du dépôt voient le rapport. Si le bouton n'apparaît pas (signalement privé
pas activé sur le dépôt), ouvrez une *issue* avec le formulaire « Documentation » (page :
`SECURITY.md`) qui signale seulement l'absence du bouton, **sans aucun détail sur la
vulnérabilité** ; un mainteneur l'activera. Il n'y a pas d'adresse électronique de sécurité.

Indiquez si possible :

- la version ou le commit, l'architecture (amd64 ou arm64) et l'hébergeur ;
- le composant (`osmose-broker`, bac à sable de Wine, `osmosed`, image…) ;
- les étapes pour reproduire, l'effet observé et l'effet attendu ;
- ce que vous pensez qu'un attaquant peut obtenir.

N'envoyez ni vrais secrets, ni données personnelles, ni identifiants de compte : remplacez-les par
des valeurs factices (`exemple@example.com`, `CLE-FACTICE`).

Osmose est un projet bénévole : les délais de réponse ne sont pas garantis. Les mainteneurs
accusent réception, évaluent le problème, préparent un correctif et publient un avis de sécurité
(*GitHub Security Advisory*) en vous créditant si vous le souhaitez.

*English: please report vulnerabilities privately through GitHub private vulnerability reporting
(Security tab, "Report a vulnerability"), never in a public issue.*

## Versions concernées

Seules la dernière version publiée (*Releases*) et la branche principale reçoivent des correctifs
de sécurité ; aucune version n'est encore publiée. Les paquets Debian de l'image reçoivent les
mises à jour de sécurité de Debian (`unattended-upgrades`) ; les paquets `osmose` et `osmose-base`
ne sont mis à jour qu'en reconstruisant l'image (voir
[docs/feuille-de-route.md](docs/feuille-de-route.md)).

## Périmètre

Sont dans le périmètre : le code de ce dépôt (crates, scripts, paquets `osmose` et `osmose-base`,
configuration de l'image) et la façon dont Osmose configure les logiciels tiers (xrdp, WireGuard,
SSH, nftables, polkit, bubblewrap).

Les vulnérabilités d'un logiciel tiers lui-même (Debian, Wine, Hangover, Claude Code, services
d'OpenAI ou d'Anthropic) se signalent à son projet ou à son éditeur. Signalez-nous aussi le problème
si Osmose aggrave son effet.

Le modèle de menace, les défenses et les risques connus sont décrits dans
[docs/securite.md](docs/securite.md).
