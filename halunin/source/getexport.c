// Minimal PE export lookup (used by HalInitializeHPT for NT 3.51 compatibility).
#define DEVL 1
#include <windef.h>
#include <winnt.h>
#include <string.h>

PVOID PeGetExport(PVOID ImageBase, const char *ExportName) {
    PIMAGE_DOS_HEADER mz = (PIMAGE_DOS_HEADER)ImageBase;
    PIMAGE_NT_HEADERS pe = (PIMAGE_NT_HEADERS)((ULONG)ImageBase + mz->e_lfanew);
    PIMAGE_DATA_DIRECTORY dir = &pe->OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_EXPORT];
    PIMAGE_EXPORT_DIRECTORY exp;
    PULONG names, funcs;
    PUSHORT ords;
    USHORT ord = 0;
    ULONG i;

    if (dir->VirtualAddress == 0) {
        return NULL;
    }

    exp = (PIMAGE_EXPORT_DIRECTORY)((ULONG)ImageBase + dir->VirtualAddress);
    funcs = (PULONG)((ULONG)ImageBase + exp->AddressOfFunctions);

    if (((ULONG)ExportName & 0xFFFF0000u) == 0u) {
        ord = (USHORT)(ULONG)ExportName;
    } else {
        BOOLEAN found = FALSE;
        names = (PULONG)((ULONG)ImageBase + exp->AddressOfNames);
        ords = (PUSHORT)((ULONG)ImageBase + exp->AddressOfNameOrdinals);
        for (i = 0; i < exp->NumberOfNames; i++) {
            const char *name = (const char *)((ULONG)ImageBase + names[i]);
            if (strcmp(name, ExportName) == 0) {
                ord = ords[i];
                found = TRUE;
                break;
            }
        }
        if (!found) {
            return NULL;
        }
    }

    return (PVOID)((ULONG)ImageBase + funcs[ord]);
}
