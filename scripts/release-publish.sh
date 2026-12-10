#!/usr/bin/env bash
# Publication de la release GitHub d'une étiquette v* (images, empreintes, sources).
#
# Usage :
#   scripts/release-publish.sh state <dossier> <étiquette>
#   scripts/release-publish.sh publish <dossier> <étiquette>
#
#   state    affiche none (pas de release pour l'étiquette), draft (un brouillon que publish peut
#            reprendre) ou published (release publiée dont les fichiers sont exactement ceux de son
#            SHA256SUMS, avec les mêmes empreintes, et dont les images sont celles de <dossier>) ;
#            avec $GITHUB_OUTPUT, y ajoute « state=… ». Échoue s'il y a plus d'une release pour
#            l'étiquette, si la release publiée a un autre contenu (il faut alors une nouvelle
#            étiquette), ou si le brouillon ne peut pas être repris : déjà publié (published_at),
#            ou fichiers osmose-vps-* différents de ceux de <dossier> (release publiée puis remise
#            en brouillon, brouillon d'un autre run). Seule une relance du même run reprend donc un
#            brouillon qui contient déjà des images.
#   publish  scripts/release-sources.sh verify d'abord : aucun appel à gh avant qu'il réussisse.
#            Puis brouillon (création, ou mise à jour des notes), envoi de chaque fichier
#            (--clobber, 3 essais), suppression des fichiers en trop du brouillon, contrôle des
#            noms et des empreintes publiées, contrôle de l'étiquette distante (= $GITHUB_SHA), et
#            en dernier seulement : publication du brouillon (--draft=false). Avant chaque
#            écriture, la release de l'étiquette doit être encore le même brouillon : une release
#            publiée entre-temps (à la main) n'est jamais modifiée. Si la release manque à la liste
#            de GitHub (délai de GitHub, surtout juste après la création du brouillon), la liste
#            est lue jusqu'à 10 fois avant l'arrêt ; une autre release, ou une release publiée :
#            arrêt aussitôt. Juste après la création, l'unique brouillon de l'étiquette est le
#            nouveau brouillon (un seul run par étiquette à la fois : groupe de concurrence).
#            Pre-release pour une version 0.x ou une rc. Notes de version en anglais.
#
# Variables d'environnement : GH_TOKEN (gh), GITHUB_REPOSITORY, GITHUB_SHA (publish),
# GITHUB_RUN_ID et GITHUB_SERVER_URL (notes), GITHUB_OUTPUT, GITHUB_STEP_SUMMARY ;
# OSMOSE_RELEASE_RETRY_SLEEP : pause entre deux essais d'envoi, en secondes (défaut : 30) ;
# OSMOSE_RELEASE_LOOKUP_SLEEP : pause entre deux lectures de la liste des releases quand celle de
# l'étiquette en est absente, en secondes (défaut : 3).
set -euo pipefail

log() { printf '[release-publish] %s\n' "$*" >&2; }
die() { printf '[release-publish] ERREUR : %s\n' "$*" >&2; exit 1; }
usage() { echo "Usage : $0 state|publish <dossier> <étiquette>" >&2; exit 2; }

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
PY=(python3 -I "$ROOT/scripts/release_sources.py")
TAG_RE='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-rc\.(0|[1-9][0-9]*))?$'
RETRY_SLEEP=${OSMOSE_RELEASE_RETRY_SLEEP:-30}
LOOKUP_SLEEP=${OSMOSE_RELEASE_LOOKUP_SLEEP:-3}
LOOKUP_TRIES=10

[ $# -eq 3 ] || usage
CMD=$1
case "$CMD" in state | publish) ;; *) usage ;; esac
[[ $3 =~ $TAG_RE ]] || die "étiquette invalide : « ${3//[^A-Za-z0-9._-]/?} » (attendu : vX.Y.Z ou vX.Y.Z-rc.N)"
TAG=$3
PRERELEASE=false
if [ "${BASH_REMATCH[1]}" = 0 ] || [ -n "${BASH_REMATCH[4]}" ]; then PRERELEASE=true; fi
if [ ! -d "$2" ] || [ -L "$2" ]; then die "dossier introuvable : $2"; fi
DIR=$(cd "$2" && pwd -P)
REPO=${GITHUB_REPOSITORY:-}
[[ $REPO =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || die "GITHUB_REPOSITORY absent ou invalide"
[[ $RETRY_SLEEP =~ ^[0-9]+$ ]] || die "OSMOSE_RELEASE_RETRY_SLEEP invalide"
[[ $LOOKUP_SLEEP =~ ^[0-9]+$ ]] || die "OSMOSE_RELEASE_LOOKUP_SLEEP invalide"
command -v python3 >/dev/null 2>&1 || die "python3 introuvable"

W=$(mktemp -d "${TMPDIR:-/tmp}/osmose-publish.XXXXXX")
trap 'rm -rf -- "$W"' EXIT

# ------------------------------------------------------------------ lecture (gh api)

# REL_ID, REL_DRAFT, REL_PUBLISHED (published_at renseigné) : l'unique release de l'étiquette
# (REL_ID vide s'il n'y en a pas).
release_lookup() {
    local rels
    gh api --paginate "repos/$REPO/releases?per_page=100" > "$W/releases.json" ||
        die "liste des releases illisible"
    rels=$("${PY[@]}" gh-releases "$TAG" < "$W/releases.json")
    REL_ID=""
    REL_DRAFT=""
    REL_PUBLISHED=""
    [ -n "$rels" ] || return 0
    [ "$(printf '%s\n' "$rels" | wc -l)" -eq 1 ] ||
        die "plusieurs releases pour l'étiquette $TAG : supprimer les brouillons en trop"
    IFS=$'\t' read -r REL_ID REL_DRAFT REL_PUBLISHED <<< "$rels"
    [[ $REL_ID =~ ^[0-9]+$ ]] || die "identifiant de release invalide"
}

# Comme release_lookup, mais relit la liste tant que l'étiquette n'y a aucune release
# ($LOOKUP_TRIES lectures au plus) : la liste de GitHub peut omettre quelques secondes un brouillon
# qui vient d'être créé. Une release présente (quelle qu'elle soit) est rendue dès la lecture qui
# la voit ; plusieurs : arrêt (release_lookup).
release_lookup_present() {
    local i
    for ((i = 1; i < LOOKUP_TRIES; i++)); do
        release_lookup
        [ -z "$REL_ID" ] || return 0
        log "release $TAG absente de la liste (lecture $i/$LOOKUP_TRIES, délai de GitHub ?) : nouvelle lecture dans $LOOKUP_SLEEP s"
        sleep "$LOOKUP_SLEEP"
    done
    release_lookup
}

# Avant chaque écriture : la release de l'étiquette est toujours le brouillon $1, jamais publié.
# Absente de la liste, elle y est cherchée de nouveau (délai de GitHub, ou supprimée : arrêt après
# $LOOKUP_TRIES lectures) ; autre identifiant, plus un brouillon ou publiée : arrêt immédiat.
still_draft() {
    local id=$1
    release_lookup_present
    if [ "$REL_ID" != "$id" ] || [ "$REL_DRAFT" != true ] || [ "$REL_PUBLISHED" = true ]; then
        die "le brouillon $id a changé (publié, supprimé ou remplacé) : arrêt avant $2"
    fi
}

list_assets() {
    gh api --paginate "repos/$REPO/releases/$REL_ID/assets?per_page=100" > "$W/assets.json" ||
        die "fichiers de la release illisibles"
}

# STATE : none, draft ou published (release publiée identique) ; échoue sinon.
get_state() {
    local sums_id
    release_lookup
    if [ -z "$REL_ID" ]; then
        STATE=none
    elif [ "$REL_DRAFT" = true ]; then
        # Un brouillon n'est repris que s'il ne peut rien remplacer de déjà publié.
        [ "$REL_PUBLISHED" != true ] ||
            die "la release $TAG a déjà été publiée puis remise en brouillon : ne rien écraser, publier une nouvelle étiquette"
        list_assets
        "${PY[@]}" gh-draft "$DIR" < "$W/assets.json" >/dev/null ||
            die "brouillon $TAG non repris : vérifier ce brouillon ; s'il n'a jamais été publié, le supprimer (gh release delete $TAG) puis relancer, sinon publier une nouvelle étiquette"
        STATE=draft
    else
        list_assets
        sums_id=$("${PY[@]}" gh-asset-id SHA256SUMS < "$W/assets.json")
        gh api -H 'Accept: application/octet-stream' "repos/$REPO/releases/assets/$sums_id" \
            > "$W/remote-SHA256SUMS" || die "SHA256SUMS de la release publiée illisible"
        "${PY[@]}" gh-published "$DIR" "$W/remote-SHA256SUMS" < "$W/assets.json" >/dev/null ||
            die "la release $TAG est déjà publiée avec un autre contenu : ne rien écraser, publier une nouvelle étiquette"
        STATE=published
    fi
}

# Commit pointé par l'étiquette distante (objets étiquette annotée déréférencés).
remote_tag_commit() {
    local obj type sha i
    gh api "repos/$REPO/git/ref/tags/$TAG" > "$W/ref.json" || die "étiquette $TAG introuvable sur GitHub"
    obj=$("${PY[@]}" gh-object < "$W/ref.json")
    read -r type sha <<< "$obj"
    for i in 1 2 3 4 5; do
        [ "$type" = tag ] || break
        gh api "repos/$REPO/git/tags/$sha" > "$W/tag-$i.json" || die "objet étiquette $sha illisible"
        obj=$("${PY[@]}" gh-object < "$W/tag-$i.json")
        read -r type sha <<< "$obj"
    done
    [ "$type" = commit ] || die "étiquette $TAG : objet inattendu"
    printf '%s\n' "$sha"
}

# ------------------------------------------------------------------ state

cmd_state() {
    command -v gh >/dev/null 2>&1 || die "gh introuvable"
    get_state
    printf '%s\n' "$STATE"
    if [ -n "${GITHUB_OUTPUT:-}" ]; then
        printf 'state=%s\n' "$STATE" >> "$GITHUB_OUTPUT"
    fi
    log "release $TAG : $STATE"
}

# ------------------------------------------------------------------ publish

upload() {
    local f=$1 i
    for i in 1 2 3; do
        still_draft "$DRAFT_ID" "l'envoi de $f"
        if gh release upload "$TAG" --repo "$REPO" --clobber -- "$DIR/$f" >&2 < /dev/null; then
            return 0
        fi
        log "envoi de $f échoué (essai $i/3)"
        if [ "$i" -lt 3 ]; then sleep "$RETRY_SLEEP"; fi
    done
    die "envoi de $f impossible : le brouillon reste, relancer le job"
}

cmd_publish() {
    local server run_id names f id ids commit url info draft
    DRAFT_ID=""
    [[ ${GITHUB_SHA:-} =~ ^[0-9a-f]{40}$ ]] || die "GITHUB_SHA absent ou invalide"
    server=${GITHUB_SERVER_URL:-https://github.com}
    run_id=${GITHUB_RUN_ID:-0}

    # 1. Barrière : rien n'est envoyé à GitHub sans sources complètes et vérifiées.
    "$ROOT/scripts/release-sources.sh" verify "$DIR" "$TAG" ||
        die "vérification échouée : rien n'est publié"
    command -v gh >/dev/null 2>&1 || die "gh introuvable"

    get_state
    if [ "$STATE" = published ]; then
        log "release $TAG déjà publiée, identique : rien à faire"
        return 0
    fi
    "${PY[@]}" notes "$DIR" "$TAG" "$REPO" "$server" "$run_id" "$GITHUB_SHA" > "$W/notes.md"

    # 2. Brouillon.
    if [ "$STATE" = none ]; then
        local args=(release create "$TAG" --repo "$REPO" --verify-tag --draft --title "Osmose $TAG"
            --notes-file "$W/notes.md")
        if [ "$PRERELEASE" = true ]; then args+=(--prerelease); fi
        gh "${args[@]}" >&2 < /dev/null || die "création du brouillon impossible"
        # Le brouillon créé peut manquer un moment à la liste des releases (délai de GitHub).
        release_lookup_present
        if [ -z "$REL_ID" ] || [ "$REL_DRAFT" != true ]; then die "brouillon introuvable après sa création"; fi
    else
        still_draft "$REL_ID" "la mise à jour des notes"
        gh release edit "$TAG" --repo "$REPO" --title "Osmose $TAG" --notes-file "$W/notes.md" \
            --prerelease="$PRERELEASE" >&2 < /dev/null || die "mise à jour du brouillon impossible"
    fi
    DRAFT_ID=$REL_ID
    log "brouillon $DRAFT_ID"

    # 3. Fichiers : envoi, fichiers en trop supprimés, noms et empreintes contrôlés.
    mapfile -t names < <(sed 's/^[0-9a-f]\{64\}  //' "$DIR/SHA256SUMS")
    names+=(SHA256SUMS)
    for f in "${names[@]}"; do
        upload "$f"
    done
    list_assets
    ids=$("${PY[@]}" gh-leftovers "$DIR" < "$W/assets.json")
    if [ -n "$ids" ]; then
        while IFS= read -r id; do
            [[ $id =~ ^[0-9]+$ ]] || die "identifiant de fichier invalide"
            still_draft "$DRAFT_ID" "la suppression du fichier $id"
            gh api -X DELETE "repos/$REPO/releases/assets/$id" >/dev/null < /dev/null ||
                die "suppression d'un fichier en trop impossible"
        done <<< "$ids"
        list_assets
    fi
    "${PY[@]}" gh-assets-check "$DIR" < "$W/assets.json" >&2

    # 4. L'étiquette distante n'a pas bougé depuis le début du run, et le brouillon est toujours
    #    l'unique release de l'étiquette.
    commit=$(remote_tag_commit)
    [ "$commit" = "$GITHUB_SHA" ] ||
        die "l'étiquette distante $TAG pointe sur $commit et non sur $GITHUB_SHA : publication annulée (le brouillon reste)"
    still_draft "$DRAFT_ID" "la publication"

    # 5. Dernière écriture : publication.
    gh release edit "$TAG" --repo "$REPO" --draft=false >&2 < /dev/null || die "publication du brouillon impossible"
    gh api "repos/$REPO/releases/$REL_ID" > "$W/release.json" || die "release illisible après publication"
    info=$("${PY[@]}" gh-release "$TAG" < "$W/release.json")
    read -r draft url <<< "$info"
    [ "$draft" = false ] || die "la release $TAG est restée un brouillon"
    log "release publiée : $url"
    if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
        printf '## Osmose %s\n\nRelease publiée : %s\n' "$TAG" "$url" >> "$GITHUB_STEP_SUMMARY"
    fi
}

case "$CMD" in
    state) cmd_state ;;
    publish) cmd_publish ;;
esac
