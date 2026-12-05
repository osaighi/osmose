/*
 * Osmose : petit programme Windows graphique (boîte de message) pour les tests
 * manuels de Wine dans une session RDP. Se termine avec le code 0 après « OK ».
 */
#include <windows.h>

int WINAPI WinMain(HINSTANCE inst, HINSTANCE prev, LPSTR cmd, int show)
{
    (void)inst;
    (void)prev;
    (void)cmd;
    (void)show;
    MessageBoxW(NULL,
                L"Bonjour depuis Windows ! Ce programme fonctionne sous Osmose (Wine).",
                L"Osmose - test Wine",
                MB_OK | MB_ICONINFORMATION);
    return 0;
}
