// Bugcheck callback that says which image each STOP parameter points into.
// The PPC kernel's own "has base at" lines never show up on the G4, so this
// finds the image by walking back to its MZ header instead of using the
// loaded module list (PsLoadedModuleList isn't exported).
#include "halp.h"
#include <stdio.h>

extern __declspec(dllimport) ULONG KiBugCheckData[5];

static KBUGCHECK_CALLBACK_RECORD s_CrashRecord;

// raw PE offsets, peimage.h doesn't mix with nthal.h
#define PE_LFANEW_OFF       0x3Cu
#define PE_SIGNATURE        0x00004550u
#define PE_TIMESTAMP_OFF    8u
#define PE_OPT_OFF          24u
#define PE_SIZE_OF_IMAGE    56u
#define PE_EXPORT_DIR_RVA   96u
#define EXPORT_NAME_RVA_OFF 12u
#define CRASH_MAX_SCAN      (4u * 1024u * 1024u)

static BOOLEAN CrashValid(ULONG Va, ULONG Length) {
    return MmIsAddressValid((PVOID)Va) && MmIsAddressValid((PVOID)(Va + Length - 1u));
}

// returns the image base holding Va, or 0
static ULONG CrashFindImage(ULONG Va, PULONG SizeOfImage) {
    ULONG page = Va & ~(PAGE_SIZE - 1u);
    ULONG scanned;

    for (scanned = 0; scanned < CRASH_MAX_SCAN && page != 0u; scanned += PAGE_SIZE, page -= PAGE_SIZE) {
        ULONG lfanew, pe, size;

        if (!MmIsAddressValid((PVOID)page)) {
            return 0;
        }
        if (*(PUSHORT)page != 0x5A4Du) {
            continue;
        }
        lfanew = *(PULONG)(page + PE_LFANEW_OFF);
        if (lfanew >= PAGE_SIZE - PE_OPT_OFF - PE_EXPORT_DIR_RVA - 8u) {
            continue;
        }
        pe = page + lfanew;
        if (*(PULONG)pe != PE_SIGNATURE) {
            continue;
        }
        size = *(PULONG)(pe + PE_OPT_OFF + PE_SIZE_OF_IMAGE);
        if (Va - page >= size) {
            return 0;
        }
        *SizeOfImage = size;
        return page;
    }
    return 0;
}

static VOID CrashDescribe(ULONG Va) {
    char buf[160];
    ULONG base, size = 0, pe, stamp, exportRva, nameVa;
    const char *name = "?";

    base = CrashFindImage(Va, &size);
    if (base == 0u) {
        return;
    }
    pe = base + *(PULONG)(base + PE_LFANEW_OFF);
    stamp = *(PULONG)(pe + PE_TIMESTAMP_OFF);
    exportRva = *(PULONG)(pe + PE_OPT_OFF + PE_EXPORT_DIR_RVA);
    if (exportRva != 0u && exportRva < size && CrashValid(base + exportRva, 16u)) {
        nameVa = base + *(PULONG)(base + exportRva + EXPORT_NAME_RVA_OFF);
        if (nameVa - base < size && CrashValid(nameVa, 16u)) {
            name = (const char *)nameVa;
        }
    }

    _snprintf(buf, sizeof(buf) - 1, "*** %08X is %s+%X (base %08X size %X stamp %08X)\n",
              Va, name, Va - base, base, size, stamp);
    buf[sizeof(buf) - 1] = 0;
    HalDisplayString((PUCHAR)buf);

    if (CrashValid((Va & ~3u) - 8u, 16u)) {
        PULONG code = (PULONG)((Va & ~3u) - 8u);
        _snprintf(buf, sizeof(buf) - 1, "    code %08X %08X [%08X] %08X\n",
                  code[0], code[1], code[2], code[3]);
        buf[sizeof(buf) - 1] = 0;
        HalDisplayString((PUCHAR)buf);
    }
}

#define CRASH_SPR(n) ({ ULONG _v; __asm__ __volatile__("mfspr %0, " #n : "=r"(_v)); _v; })

// finds the hashed page table entry the CPU would use for Va. NT runs in
// little-endian mode, which swaps the two words of each 8-byte HPTE
static VOID CrashShowHpte(ULONG Va, ULONG Sr) {
    char buf[160];
    ULONG sdr1 = CRASH_SPR(25);
    ULONG vsid = Sr & 0x00FFFFFFu;
    ULONG pageIndex = (Va >> 12) & 0xFFFFu;
    ULONG mask = ((sdr1 & 0x1FFu) << 10) | 0x3FFu;
    ULONG hash = (vsid & 0x7FFFFu) ^ pageIndex;
    ULONG want = 0x80000000u | (vsid << 7) | (pageIndex >> 10);
    ULONG pass, slot, found = 0;

    for (pass = 0; pass < 2; pass++) {
        ULONG pteg = 0x80000000u | (sdr1 & 0xFFFF0000u) | ((((pass ? ~hash : hash)) & mask) << 6);
        for (slot = 0; slot < 8; slot++) {
            PULONG hpte = (PULONG)(pteg + slot * 8u);
            if (hpte[1] == (want | (pass << 6))) {
                _snprintf(buf, sizeof(buf) - 1, "    hpte %08X %08X at %08X\n", hpte[1], hpte[0], (ULONG)hpte);
                buf[sizeof(buf) - 1] = 0;
                HalDisplayString((PUCHAR)buf);
                found++;
            }
        }
    }
    if (found == 0u) {
        HalDisplayString((PUCHAR)"    hpte none\n");
    }
}

// reads Va again with the L1 D-cache off, so the load comes from L2/RAM
// instead of a dirty L1 line. disabling keeps the L1 contents
static ULONG CrashReadPastL1(ULONG Va) {
    ULONG hid0, value;

    __asm__ __volatile__("mfspr %0, 1008" : "=r"(hid0));
    __asm__ __volatile__(
        "sync\n\t"
        "mtspr 1008, %2\n\t"
        "isync\n\t"
        "lwz %0, 0(%1)\n\t"
        "sync\n\t"
        "mtspr 1008, %3\n\t"
        "isync"
        : "=&r"(value) : "b"(Va), "r"(hid0 & ~0x4000u), "r"(hid0) : "memory");
    return value;
}

// everything that decides where an instruction fetch comes from
static VOID CrashShowCpu(ULONG Va) {
    char buf[160];
    ULONG sr;
    PHYSICAL_ADDRESS pa = MmGetPhysicalAddress((PVOID)Va);

    _snprintf(buf, sizeof(buf) - 1, "    past-L1 word %08X\n", CrashReadPastL1(Va & ~3u));
    buf[sizeof(buf) - 1] = 0;
    HalDisplayString((PUCHAR)buf);

    __asm__ __volatile__("mfsrin %0, %1" : "=r"(sr) : "r"(Va));
    {
        ULONG pvr = CRASH_SPR(287);
        ULONG ver = pvr >> 16;
        // SPR 1014 (MSSCR0) only exists on MPC74xx/G4; reading it traps on PPC750/G3
        BOOLEAN hasMsscr0 = (ver == 0x000Cu || ver == 0x800Cu || (ver >= 0x8000u && ver <= 0x8004u));
        ULONG msscr0 = hasMsscr0 ? CRASH_SPR(1014) : 0u;
        _snprintf(buf, sizeof(buf) - 1,
                  "    pvr %08X hid0 %08X l2cr %08X msscr0 %08X%s iabr %08X\n"
                  "    sr %08X sdr1 %08X phys %08X\n",
                  pvr, CRASH_SPR(1008), CRASH_SPR(1017), msscr0, hasMsscr0 ? "" : " (n/a)",
                  CRASH_SPR(1010), sr, CRASH_SPR(25), pa.LowPart);
    }
    buf[sizeof(buf) - 1] = 0;
    HalDisplayString((PUCHAR)buf);
    _snprintf(buf, sizeof(buf) - 1, "    ibat %08X %08X %08X %08X %08X %08X %08X %08X\n",
              CRASH_SPR(528), CRASH_SPR(529), CRASH_SPR(530), CRASH_SPR(531),
              CRASH_SPR(532), CRASH_SPR(533), CRASH_SPR(534), CRASH_SPR(535));
    buf[sizeof(buf) - 1] = 0;
    HalDisplayString((PUCHAR)buf);
    _snprintf(buf, sizeof(buf) - 1, "    dbat %08X %08X %08X %08X %08X %08X %08X %08X\n",
              CRASH_SPR(536), CRASH_SPR(537), CRASH_SPR(538), CRASH_SPR(539),
              CRASH_SPR(540), CRASH_SPR(541), CRASH_SPR(542), CRASH_SPR(543));
    buf[sizeof(buf) - 1] = 0;
    HalDisplayString((PUCHAR)buf);
    CrashShowHpte(Va, sr);
}

static VOID CrashCallback(IN PVOID Buffer, IN ULONG Length) {
    ULONG i;

    UNREFERENCED_PARAMETER(Buffer);
    UNREFERENCED_PARAMETER(Length);

    HalDisplayString((PUCHAR)"\n");
    for (i = 1; i < 5; i++) {
        CrashDescribe(KiBugCheckData[i]);
    }
    // 0x1E's second parameter is the faulting PC
    if (KiBugCheckData[0] == KMODE_EXCEPTION_NOT_HANDLED) {
        CrashShowCpu(KiBugCheckData[2]);
    }
}

VOID HalpRegisterCrashInfo(VOID) {
    KeInitializeCallbackRecord(&s_CrashRecord);
    KeRegisterBugCheckCallback(&s_CrashRecord, CrashCallback, NULL, 0, (PUCHAR)"halunin");
}
