// I/O buffer cache synchronization.
#include "halp.h"

extern VOID HalpSweepPhysicalRange(ULONG Page, ULONG Offset, ULONG Length, BOOLEAN AlsoFlushDcache);

NTHALAPI ULONG HalGetDmaAlignmentRequirement(VOID) {
    return 1u;
}

NTHALAPI VOID HalFlushIoBuffers(
    IN PMDL Mdl,
    IN BOOLEAN ReadOperation,
    IN BOOLEAN DmaOperation
    )
{
    ULONG length, offset, partial;
    BOOLEAN alsoFlushDcache;
    PULONG page;

    if (!ReadOperation || (Mdl->MdlFlags & MDL_IO_PAGE_READ) == 0) {
        return;
    }

    length = Mdl->ByteCount;
    if (length == 0u) {
        return;
    }

    alsoFlushDcache = (BOOLEAN)(!DmaOperation);
    offset = Mdl->ByteOffset;
    partial = PAGE_SIZE - offset;
    if (partial > length) {
        partial = length;
    }

    page = (PULONG)(Mdl + 1);
    HalpSweepPhysicalRange(*page, offset, partial, alsoFlushDcache);
    page++;
    length -= partial;

    while (length != 0u) {
        partial = (length < PAGE_SIZE) ? length : PAGE_SIZE;
        HalpSweepPhysicalRange(*page, 0u, partial, alsoFlushDcache);
        page++;
        length -= partial;
    }
}
