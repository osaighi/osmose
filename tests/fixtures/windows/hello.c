/*
 * Osmose : programme Windows de test (console) pour vérifier Wine.
 *
 * Usage : hello32.exe <fichier>   (ou hello64.exe <fichier>)
 * Écrit "osmose-ok-32" (ou "osmose-ok-64") dans <fichier>, l'affiche sur la
 * sortie standard puis se termine avec le code 0. Sans argument : code 2.
 *
 * Le marqueur dépend de la taille d'un pointeur, ce qui prouve que le binaire
 * exécuté est bien celui de l'architecture attendue (32 bits via WoW64 ou 64 bits).
 */
#include <stdio.h>
#include <windows.h>

int main(int argc, char **argv)
{
    const char *marker = (sizeof(void *) == 8) ? "osmose-ok-64" : "osmose-ok-32";
    DWORD version = GetVersion();
    FILE *f;

    if (argc < 2) {
        fprintf(stderr, "usage: %s <output-file>\n", argv[0]);
        return 2;
    }
    f = fopen(argv[1], "wb");
    if (f == NULL) {
        fprintf(stderr, "cannot open %s\n", argv[1]);
        return 3;
    }
    if (fputs(marker, f) < 0) {
        fclose(f);
        fprintf(stderr, "cannot write %s\n", argv[1]);
        return 4;
    }
    if (fclose(f) != 0) {
        fprintf(stderr, "cannot write %s\n", argv[1]);
        return 4;
    }
    printf("%s (Windows %lu.%lu)\n", marker,
           (unsigned long)LOBYTE(LOWORD(version)),
           (unsigned long)HIBYTE(LOWORD(version)));
    return 0;
}
