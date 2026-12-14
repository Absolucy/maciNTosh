// Disk partitioning & drive letter thunks to ntoskrnl.
#include "halp.h"
#include <ntdddisk.h>

NTHALAPI VOID IoAssignDriveLetters(
    PLOADER_PARAMETER_BLOCK LoaderBlock,
    PSTRING NtDeviceName,
    OUT PUCHAR NtSystemPath,
    OUT PSTRING NtSystemPathString
    )
{
#ifdef HAL_DIAG
    RouteReport();
#endif
    NvpInitNvram();
    HalIoAssignDriveLetters(LoaderBlock, NtDeviceName, NtSystemPath, NtSystemPathString);
}

NTHALAPI NTSTATUS IoReadPartitionTable(
    IN PDEVICE_OBJECT DeviceObject,
    IN ULONG SectorSize,
    IN BOOLEAN ReturnRecognizedPartitions,
    OUT PDRIVE_LAYOUT_INFORMATION *PartitionBuffer
    )
{
    return HalIoReadPartitionTable(
        DeviceObject,
        SectorSize,
        ReturnRecognizedPartitions,
        PartitionBuffer
        );
}

NTHALAPI NTSTATUS IoSetPartitionInformation(
    IN PDEVICE_OBJECT DeviceObject,
    IN ULONG SectorSize,
    IN ULONG PartitionNumber,
    IN ULONG PartitionType
    )
{
    return HalIoSetPartitionInformation(
        DeviceObject,
        SectorSize,
        PartitionNumber,
        PartitionType
        );
}

NTHALAPI NTSTATUS IoWritePartitionTable(
    IN PDEVICE_OBJECT DeviceObject,
    IN ULONG SectorSize,
    IN ULONG SectorsPerTrack,
    IN ULONG NumberOfHeads,
    IN PDRIVE_LAYOUT_INFORMATION PartitionBuffer
    )
{
    return HalIoWritePartitionTable(
        DeviceObject,
        SectorSize,
        SectorsPerTrack,
        NumberOfHeads,
        PartitionBuffer
        );
}
