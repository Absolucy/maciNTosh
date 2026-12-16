// HAL initialization (HalInitializeProcessor and HalInitSystem Phase 0 / Phase 1).
#include "halp.h"

ULONG HalpInitPhase = 0;

NTHALAPI VOID HalInitializeProcessor(IN ULONG Number) {
    UNREFERENCED_PARAMETER(Number);
    // Signal Uni-North big-endian bus via IBAT3L bit 0 as early as possible.
    HalpSetIbat3lBigEndianBus();
}

NTHALAPI BOOLEAN HalInitSystem(
    IN ULONG Phase,
    IN PLOADER_PARAMETER_BLOCK LoaderBlock
    )
{
    PKPRCB prcb = PCR->Prcb;

    HalpInitPhase = Phase;

    if (Phase == 0u || prcb->Number != 0) {
        if (prcb->MajorVersion != PRCB_MAJOR_VERSION) {
            if (Phase == 0u && prcb->Number == 0) {
                KeInitializeSpinLock(&HalpDisplayAdapterLock);
                HalpInitializeDisplay0(LoaderBlock);
            }
            KeBugCheck(MISMATCHED_HAL);
        }

        if (prcb->Number == 0) {
            HalpSetIbat3lBigEndianBus();

            HalpCurrentTimeIncrement = MAXIMUM_INCREMENT;
            HalpNewTimeIncrement = MAXIMUM_INCREMENT;
            KeSetTimeIncrement(MAXIMUM_INCREMENT, MINIMUM_INCREMENT);

            KeInitializeSpinLock(&HalpDisplayAdapterLock);
            KeInitializeSpinLock(&HalpSystemInterruptLock);

            if (!HalpInitializeDisplay0(LoaderBlock)) {
                return FALSE;
            }
            if (!HalpEnsureCompatibleSystem(LoaderBlock)) {
                return FALSE;
            }
        }

        HALPCR->PhysicalProcessor = prcb->Number;

        if (!HalpInitMacIo0()) {
            return FALSE;
        }
        HalpCalibrateStall();
        if (!HalpInitialiseInterrupts()) {
            return FALSE;
        }
        return TRUE;
    }

    if (Phase == 1u) {
        PCONFIGURATION_INFORMATION cfg;

        if (!HalpMapIoSpace()) {
            HalDisplayString((PUCHAR)"HAL: HalpMapIoSpace failed\n");
            return FALSE;
        }
        if (!HalpCreateSioStructures()) {
            HalDisplayString((PUCHAR)"HAL: HalpCreateSioStructures failed\n");
            return FALSE;
        }
        if (!HalpPxiInit()) {
            HalDisplayString((PUCHAR)"HAL: HalpPxiInit failed\n");
            return FALSE;
        }

        // Prevent legacy x86 atdisk.sys from touching unmapped ISA IDE ports.
        cfg = IoGetConfigurationInformation();
        cfg->AtDiskPrimaryAddressClaimed = TRUE;
        cfg->AtDiskSecondaryAddressClaimed = TRUE;

        HalpRegisterCrashInfo();

        // Re-assert IBAT3L bit 0 after MM/phase 1 init.
        HalpSetIbat3lBigEndianBus();
        return TRUE;
    }

    return FALSE;
}
