#define WIN32_LEAN_AND_MEAN
#include <windows.h>

typedef void (*eu4h_attach_fn)(HMODULE);

static eu4h_attach_fn g_eu4h_attach = NULL;

void eu4h_register_attach(eu4h_attach_fn fn) {
    g_eu4h_attach = fn;
}

/*
 * Kept in a plain C translation unit without __declspec(dllexport) so MSVC
 * links _DllMainCRTStartup against DllMain without placing DllMain into the
 * DLL's PE export table. Rust registers g_eu4h_attach during .CRT$XCU before
 * _DllMainCRTStartup calls DllMain(DLL_PROCESS_ATTACH).
 */
BOOL WINAPI DllMain(HMODULE instance, DWORD reason, LPVOID reserved) {
    (void)reserved;
    if (reason == DLL_PROCESS_ATTACH && g_eu4h_attach != NULL) {
        g_eu4h_attach(instance);
    }
    return TRUE;
}
