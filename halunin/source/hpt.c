// NT 3.51 compatibility: HalInitializeHPT (unused on NT 4.0, kept for export parity).
#include "halp.h"

typedef struct _LDR_DATA_TABLE_ENTRY {
    LIST_ENTRY InLoadOrderLinks;
    LIST_ENTRY InMemoryOrderLinks;
    LIST_ENTRY InInitializationOrderLinks;
    PVOID DllBase;
    PVOID EntryPoint;
    ULONG SizeOfImage;
} LDR_DATA_TABLE_ENTRY, *PLDR_DATA_TABLE_ENTRY;

typedef VOID (*tfpMmAllocateHPT)(ULONG Size, PLOADER_PARAMETER_BLOCK LoaderBlock);

static volatile ULONG s_HashPageTables = 0;

NTHALAPI VOID HalInitializeHPT(
    IN ULONG ProcessorNumber,
    IN PLOADER_PARAMETER_BLOCK LoaderBlock
    )
{
    if (ProcessorNumber == 0u) {
        PLDR_DATA_TABLE_ENTRY entry = (PLDR_DATA_TABLE_ENTRY)LoaderBlock->LoadOrderListHead.Flink;
        tfpMmAllocateHPT mmAllocHpt = (tfpMmAllocateHPT)PeGetExport(entry->DllBase, "MmAllocateHPT");
        ULONG pcrVal;

        if (mmAllocHpt == NULL) {
            KeBugCheck(MISMATCHED_HAL);
        }
        mmAllocHpt(0x10000u, LoaderBlock);
        LoaderBlock->u.Ppc.NumberCongruenceClasses = 64u;

        __asm__ __volatile__("mfsprg %0, 1" : "=r"(pcrVal));
        *(PULONG)(pcrVal + 0x484) = 0x8000u;
        *(PULONG)(pcrVal + 0x48C) = 0x8000u;
        *(PULONG)(pcrVal + 0x4AC) = 31u;
        *(PULONG)(pcrVal + 0x4B4) = 31u;

        s_HashPageTables = LoaderBlock->u.Ppc.HashedPageTable;
    } else {
        while (s_HashPageTables == 0u) { }
    }

    __asm__ __volatile__("mtspr 25, %0 ; isync" : : "r"(s_HashPageTables) : "memory");
}
