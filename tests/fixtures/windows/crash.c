/* Programme Windows qui plante volontairement (écriture à l'adresse 0) :
 * sert à vérifier la détection de plantage d'osmose-winrun (« Unhandled page fault »). */
#include <stdio.h>

int main(void)
{
    volatile int *p = (volatile int *)0;
    fputs("osmose-crash: writing to NULL\n", stderr);
    fflush(stderr);
    *p = 42;
    return 0;
}
