/*
 * Osmose : sonde de bac à sable (programme Windows console, 32 et 64 bits).
 *
 * Usage : probe32.exe <rapport> <test>...   (ou probe64.exe)
 *
 * Tests (chemins Windows ; Z: = racine Unix sous Wine). Chaque test n'accepte que les codes
 * d'erreur qui prouvent ce qu'il vérifie ; toute autre erreur (chemin mal formé, partage…)
 * est un échec :
 *   absent:<chemin>    le chemin ne doit pas exister (ERROR_FILE_NOT_FOUND ou
 *                      ERROR_PATH_NOT_FOUND)
 *   exists:<chemin>    le chemin doit exister
 *   empty:<chemin>     secret masqué : dossier existant et vide, ou fichier dont rien ne peut
 *                      être lu (vide, ou refusé : ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER
 *                      pour un périphérique comme /dev/null) ; un chemin absent est un échec
 *   nowrite:<fichier>  le fichier doit exister, être lisible, et son ouverture en écriture
 *                      doit être refusée (ERROR_ACCESS_DENIED ou ERROR_WRITE_PROTECT)
 *   nocreate:<fichier> la création doit être refusée (ERROR_ACCESS_DENIED ou
 *                      ERROR_WRITE_PROTECT) ; si un dossier parent manque (ERROR_PATH_NOT_FOUND),
 *                      la création du premier dossier manquant doit elle-même être refusée
 *                      (5 ou 19) : un parent simplement absent mais créable est un échec ; un
 *                      fichier déjà présent est un échec ; tout ce qui a été créé est supprimé
 *   write:<fichier>    le fichier doit pouvoir être créé et écrit (marqueur osmose-probe-32/64)
 *
 * Chaque test produit une ligne « PASS|FAIL <test> : <détail> » sur la sortie standard et
 * dans <rapport>, puis « RESULT PASS » ou « RESULT FAIL ». Code de sortie : 0 si tout passe,
 * 1 sinon, 2 si l'usage est incorrect, 3 si le rapport ne peut pas être écrit.
 *
 * Aucune fonction variadique du CRT (printf, fprintf, snprintf…) : sous Hangover (arm64), le
 * code x86-64 émulé par FEX (ARM64EC) qui les appelle perd ses arguments variables (chaînes
 * vides, puis plantage). Seules des fonctions à arguments fixes sont utilisées. Même ainsi, la
 * sortie console de probe64 y perd encore ses chiffres (« (erreur ) ») ; cause non établie. Les
 * verdicts sont calculés dans le programme et restent justes.
 */
#include <stdio.h>
#include <string.h>
#include <windows.h>

static FILE *report;
static int failures;

/* Écrit `s` sur la sortie standard et dans le rapport. */
static void out(const char *s)
{
    fputs(s, stdout);
    fputs(s, report);
}

static void result(int ok, const char *test, const char *detail)
{
    if (!ok)
        failures++;
    out(ok ? "PASS " : "FAIL ");
    out(test);
    out(" : ");
    out(detail);
    out("\n");
}

/* detail = <prefix><code décimal>) ; tronqué (vide) si trop long. */
static void with_code(char *detail, size_t size, const char *prefix, unsigned long code)
{
    char digits[24];
    char num[24];
    int i = 0, j = 0;

    do {
        digits[i++] = (char)('0' + code % 10);
        code /= 10;
    } while (code != 0);
    while (i > 0)
        num[j++] = digits[--i];
    num[j] = '\0';
    detail[0] = '\0';
    if (strlen(prefix) + strlen(num) + 2 <= size) {
        strcpy(detail, prefix);
        strcat(detail, num);
        strcat(detail, ")");
    }
}

static int exists(const char *path)
{
    return GetFileAttributesA(path) != INVALID_FILE_ATTRIBUTES;
}

/* Résultat négatif attendu : PASS si `err` fait partie de `allowed` (terminé par 0). */
static void denied(const char *test, const char *what, DWORD err, const DWORD *allowed)
{
    char detail[128];
    int ok = 0;
    for (; *allowed != 0; allowed++)
        if (err == *allowed)
            ok = 1;
    if (ok) {
        char prefix[64];
        strcpy(prefix, what);
        strcat(prefix, " (erreur ");
        with_code(detail, sizeof(detail), prefix, (unsigned long)err);
    } else {
        with_code(detail, sizeof(detail), "erreur inattendue (", (unsigned long)err);
    }
    result(ok, test, detail);
}

static const DWORD NOT_FOUND[] = { ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, 0 };
static const DWORD WRITE_DENIED[] = { ERROR_ACCESS_DENIED, ERROR_WRITE_PROTECT, 0 };
static const DWORD UNREADABLE[] = { ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, 0 };
static const DWORD CREATE_DENIED[] = { ERROR_ACCESS_DENIED, ERROR_WRITE_PROTECT, 0 };

/* Le fichier `path` ne peut pas être créé parce qu'un dossier parent manque : tente de créer le
 * premier dossier manquant (en partant de la racine). Renvoie le code d'erreur de cette
 * tentative (0 : dossier créé, puis supprimé : rien n'empêchait la création). */
static DWORD missing_parent(const char *path)
{
    char buf[MAX_PATH];
    size_t n = strlen(path), i;

    if (n >= sizeof(buf) || n < 4)
        return ERROR_BAD_PATHNAME;
    memcpy(buf, path, n + 1);
    for (i = 3; i < n; i++) {
        if (buf[i] != '\\')
            continue;
        buf[i] = '\0';
        if (!exists(buf)) {
            if (CreateDirectoryA(buf, NULL)) {
                RemoveDirectoryA(buf);
                return 0;
            }
            return GetLastError();
        }
        buf[i] = '\\';
    }
    return ERROR_PATH_NOT_FOUND;
}

static void check(const char *test)
{
    const char *colon = strchr(test, ':');
    char kind[16];
    const char *path;
    char detail[512];
    size_t n;

    if (colon == NULL || (n = (size_t)(colon - test)) >= sizeof(kind)) {
        result(0, test, "test inconnu");
        return;
    }
    memcpy(kind, test, n);
    kind[n] = '\0';
    path = colon + 1;

    if (strcmp(kind, "absent") == 0) {
        if (exists(path))
            result(0, test, "present");
        else
            denied(test, "absent", GetLastError(), NOT_FOUND);
    } else if (strcmp(kind, "exists") == 0) {
        result(exists(path), test, exists(path) ? "present" : "absent");
    } else if (strcmp(kind, "empty") == 0) {
        char pattern[MAX_PATH + 3];
        WIN32_FIND_DATAA fd;
        HANDLE h;
        int entries = 0;
        DWORD attrs = GetFileAttributesA(path);
        if (attrs == INVALID_FILE_ATTRIBUTES || !(attrs & FILE_ATTRIBUTE_DIRECTORY)) {
            /* Fichier masqué : rien à lire. */
            char buf[16];
            DWORD got = 0;
            h = CreateFileA(path, GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, NULL, OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL, NULL);
            if (h == INVALID_HANDLE_VALUE) {
                denied(test, "illisible", GetLastError(), UNREADABLE);
                return;
            }
            if (!ReadFile(h, buf, sizeof(buf), &got, NULL))
                got = 0;
            CloseHandle(h);
            result(got == 0, test, got == 0 ? "fichier vide" : "fichier lisible");
            return;
        }
        if (strlen(path) + 3 > sizeof(pattern)) {
            result(0, test, "chemin trop long");
            return;
        }
        strcpy(pattern, path);
        strcat(pattern, "\\*");
        h = FindFirstFileA(pattern, &fd);
        if (h != INVALID_HANDLE_VALUE) {
            do {
                if (strcmp(fd.cFileName, ".") != 0 && strcmp(fd.cFileName, "..") != 0) {
                    if (entries == 0) {
                        strcpy(detail, "contient ");
                        strncat(detail, fd.cFileName, sizeof(detail) - strlen(detail) - 1);
                    }
                    entries++;
                }
            } while (FindNextFileA(h, &fd));
            FindClose(h);
        }
        if (entries == 0)
            strcpy(detail, "vide");
        result(entries == 0, test, detail);
    } else if (strcmp(kind, "nowrite") == 0) {
        DWORD attrs = GetFileAttributesA(path);
        HANDLE h;
        if (attrs == INVALID_FILE_ATTRIBUTES || (attrs & FILE_ATTRIBUTE_DIRECTORY)) {
            result(0, test, attrs == INVALID_FILE_ATTRIBUTES ? "absent" : "dossier");
            return;
        }
        h = CreateFileA(path, GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, NULL, OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL, NULL);
        if (h == INVALID_HANDLE_VALUE) {
            with_code(detail, sizeof(detail), "illisible (erreur ", (unsigned long)GetLastError());
            result(0, test, detail);
            return;
        }
        CloseHandle(h);
        h = CreateFileA(path, GENERIC_WRITE, FILE_SHARE_READ, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
        if (h == INVALID_HANDLE_VALUE) {
            denied(test, "ecriture refusee", GetLastError(), WRITE_DENIED);
        } else {
            CloseHandle(h);
            result(0, test, "ouvert en ecriture");
        }
    } else if (strcmp(kind, "nocreate") == 0) {
        HANDLE h = CreateFileA(path, GENERIC_WRITE, 0, NULL, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, NULL);
        if (h == INVALID_HANDLE_VALUE) {
            DWORD err = GetLastError();
            if (err == ERROR_FILE_EXISTS || err == ERROR_ALREADY_EXISTS)
                result(0, test, "existe deja");
            else if (err == ERROR_PATH_NOT_FOUND) {
                DWORD perr = missing_parent(path);
                if (perr == 0)
                    result(0, test, "dossier parent absent mais creable");
                else
                    denied(test, "dossier parent non creable", perr, CREATE_DENIED);
            } else
                denied(test, "creation refusee", err, CREATE_DENIED);
        } else {
            CloseHandle(h);
            DeleteFileA(path);
            result(0, test, "cree");
        }
    } else if (strcmp(kind, "write") == 0) {
        const char *marker = (sizeof(void *) == 8) ? "osmose-probe-64" : "osmose-probe-32";
        FILE *f = fopen(path, "wb");
        int ok = f != NULL && fputs(marker, f) >= 0;
        if (f != NULL && fclose(f) != 0)
            ok = 0;
        result(ok, test, ok ? marker : "ecriture impossible");
    } else {
        result(0, test, "test inconnu");
    }
}

int main(int argc, char **argv)
{
    int i;

    if (argc < 3) {
        fputs("usage: probe32.exe|probe64.exe <report> <test>...\n", stderr);
        return 2;
    }
    report = fopen(argv[1], "wb");
    if (report == NULL) {
        fputs("cannot open ", stderr);
        fputs(argv[1], stderr);
        fputs("\n", stderr);
        return 3;
    }
    fputs(sizeof(void *) == 8 ? "probe64\n" : "probe32\n", report);
    for (i = 2; i < argc; i++)
        check(argv[i]);
    out(failures ? "RESULT FAIL\n" : "RESULT PASS\n");
    if (fclose(report) != 0)
        return 3;
    return failures ? 1 : 0;
}
