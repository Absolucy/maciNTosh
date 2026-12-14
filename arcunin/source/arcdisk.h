#pragma once

typedef struct {
	char Model[41], Serial[21];
} ARC_DISK_IDENTITY;

const char* ArcDiskCheckIdentity(ULONG Id, ARC_DISK_IDENTITY* Identity);
bool ArcDiskFlush(ULONG Id);
ARC_STATUS ArcDiskTryEject(ULONG FileId);

void ArcDiskGetCounts(PULONG Disk, PULONG Cdrom);

ULONG ArcDiskGetPartitionCount(ULONG Disk);

ULONG ArcDiskGetSizeMb(ULONG Disk);

void ArcDiskInit(void);