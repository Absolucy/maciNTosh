#include <stddef.h>
#include <memory.h>
#include <string.h>
#include <stdlib.h>
#include <stdbool.h>
#include <stdio.h>
#include <unistd.h>
#include "arc.h"
#include "arcdevice.h"
#include "arcconfig.h"
#include "arcdisk.h"
#include "arcenv.h"
#include "arcio.h"
#include "arcfs.h"
#include "coff.h"
#include "lib9660.h"
#include "diskio.h"
#include "pff.h"

// Partition table parsing stuff.
typedef struct ARC_LE ARC_PACKED _PARTITION_ENTRY {
	BYTE Active;
	BYTE StartChs[3];
	BYTE Type;
	BYTE EndChs[3];
	ULONG SectorStart;
	ULONG SectorCount;
} PARTITION_ENTRY, *PPARTITION_ENTRY;

// Driver descriptor entry
typedef struct ARC_BE ARC_PACKED _DDT_DRIVER_ENTRY {
	ULONG SectorStart;
	USHORT SectorCount;
	USHORT OsType; // classic MacOS = 1, ptDR = 0x0701, wiki = 0xF8FF
} DDT_DRIVER_ENTRY, *PDDT_DRIVER_ENTRY;

enum {
	// This is very specific.
	// This is: (sizeof(MBR_SECTOR.MbrCode) - offsetof(DDT_ENTRY, Drivers)) / sizeof(DDT_DRIVER_ENTRY).
	// that is, enough DDT_DRIVER_ENTRY structures such that DDT_ENTRY structure can fit into MBR_SECTOR.MbrCode.
	DDT_DRIVER_COUNT_FOR_MBR = 0x34
};

// Driver descriptor table for APM, at sector 0.
typedef struct ARC_BE ARC_PACKED _DDT_ENTRY {
	USHORT Signature;
	USHORT SectorSize;
	ULONG SectorCount; // of whole disk
	USHORT DeviceType;
	USHORT DeviceId;
	ULONG Data;
	USHORT DriverCount;
	DDT_DRIVER_ENTRY Drivers[DDT_DRIVER_COUNT_FOR_MBR];
} DDT_ENTRY, *PDDT_ENTRY;

// Ensure at compile time that DDT_ENTRY can fit into MbrCode.
_Static_assert(sizeof(DDT_ENTRY) <= 0x1B8);

// MBR (sector 0)
typedef struct ARC_LE ARC_PACKED _MBR_SECTOR {
	union {
		BYTE MbrCode[0x1B8];
		DDT_ENTRY ApmDdt;
	};
	ULONG Signature;
	USHORT Reserved;
	PARTITION_ENTRY Partitions[4];
	USHORT ValidMbr;
} MBR_SECTOR, *PMBR_SECTOR;
_Static_assert(sizeof(MBR_SECTOR) == 0x200);

// APM partition table. (each entry starts at sector 1)
typedef struct ARC_BE ARC_PACKED _APM_SECTOR {
	ULONG Signature;
	ULONG ApmTableSectors; // aka partition count
	ULONG SectorStart;
	ULONG SectorCount;
	char Name[32];
	char Type[32];
	ULONG RelativeSectorStartData;
	ULONG SectorCountData;
	ULONG Status; // "only used by A/UX"
	ULONG RelativeSectorStartBoot;
	ULONG LengthBoot;
	ULONG BootCodeBaseAddress[2];
	ULONG BootCodeEntryPoint[2];
	ULONG BootCodeChecksum;
	char BootCodeArchitecture[16];
	BYTE UnusedData[0x178];
} APM_SECTOR, *PAPM_SECTOR;
_Static_assert(sizeof(APM_SECTOR) == 0x200);

enum {
	MBR_VALID_SIGNATURE = 0xAA55,
	APM_VALID_SIGNATURE = 0x504D0000,
	DDT_VALID_SIGNATURE = 0x4552,
	PARTITION_TYPE_FREE = 0,
	PARTITION_TYPE_EXTENDED_CHS = 5,
	PARTITION_TYPE_EXTENDED_LBA = 0xF
};

// Restrict backup writes to the exact map produced by tools/boot_usb.py.
// The optional installer starts after the recovery partition.
bool ArcFsRecoveryMap(PVOID Buffer, ULONG Capacity) {
	PMBR_SECTOR Header = Buffer;
	PAPM_SECTOR Map = (PAPM_SECTOR)(Header + 1);
	ULONG Count = Map->ApmTableSectors;
	if (Header->ApmDdt.Signature != DDT_VALID_SIGNATURE || Header->ApmDdt.SectorSize != 512 ||
		(Count != 3 && Count != 4) || Header->ApmDdt.SectorCount > Capacity) return false;
	const char* Types[] = { "Apple_partition_map", "Apple_HFS", "ArcPart_Recovery", "DOS_FAT_16" };
	ULONG Bounds[] = { 1, 64, ARC_RECOVERY_BASE, ARC_RECOVERY_BASE + ARC_RECOVERY_SECTORS, Header->ApmDdt.SectorCount };
	for (ULONG i = 0; i < Count; i++) {
		if (Map[i].Signature != APM_VALID_SIGNATURE || Map[i].ApmTableSectors != Count ||
			strncmp(Map[i].Type, Types[i], sizeof(Map[i].Type)) || Bounds[i + 1] <= Bounds[i] ||
			Map[i].SectorStart != Bounds[i] || Map[i].SectorCount != Bounds[i + 1] - Bounds[i]) return false;
	}
	if (Count == 3) return Header->ValidMbr != MBR_VALID_SIGNATURE && Bounds[3] == Bounds[4];
	PPARTITION_ENTRY Part = Header->Partitions;
	return Header->ValidMbr == MBR_VALID_SIGNATURE && Part->Type == 6 &&
		Part->SectorStart == Bounds[3] && Part->SectorCount == Map[3].SectorCount &&
		!Part[1].Type && !Part[2].Type && !Part[3].Type;
}

static bool AddExtent(ARCPLAN_RANGE* Ranges, ULONG Index, ULONG Start, ULONG Length, ULONG Capacity) {
	if (!Start || !Length || Start >= Capacity || Length > Capacity - Start) return false;
	for (ULONG i = 0; i < Index; i++) {
		if (Start < Ranges[i].Start + Ranges[i].Count && Ranges[i].Start < Start + Length) return false;
	}
	Ranges[Index] = (ARCPLAN_RANGE){ Start, Length };
	return true;
}

// The viewer has already reviewed the existing map. Independently reject
// unsafe boundaries, foreign aliases, extended chains and GPT remnants.
bool ArcFsCanReplace(PVOID Buffer, ULONG Capacity) {
	PMBR_SECTOR Header = Buffer;
	PAPM_SECTOR Map = (PAPM_SECTOR)(Header + 1);
	PPARTITION_ENTRY Part = Header->Partitions;
	ARCPLAN_RANGE Ranges[ARCPLAN_MAX_ENTRIES];
	bool Mbr = Header->ValidMbr == MBR_VALID_SIGNATURE;
	if (!memcmp((PUCHAR)Buffer + 512, "EFI PART", 8)) return false;
	if (Map->Signature != APM_VALID_SIGNATURE) {
		if (Header->ApmDdt.Signature == DDT_VALID_SIGNATURE) return false;
		if (!Mbr) {
			for (ULONG i = 0; i < 512; i++) if (((PUCHAR)Buffer)[i]) return false;
			return true;
		}
		ULONG Used = 0;
		for (ULONG i = 0; i < 4; i++) {
			ULONG Type = Part[i].Type;
			if (!Type) continue;
			if (Type == 5 || Type == 15 || Type == 0x85 || Type == 0xee ||
				!AddExtent(Ranges, Used, Part[i].SectorStart, Part[i].SectorCount, Capacity)) return false;
			Used++;
		}
		return true;
	}
	ULONG Count = Map->ApmTableSectors;
	if (!Count || Count > ARCPLAN_MAX_ENTRIES || Map->SectorStart != 1 || Map->SectorCount < Count ||
		strncmp(Map->Type, "Apple_partition_map", 32) ||
		(Header->ApmDdt.Signature == DDT_VALID_SIGNATURE && Header->ApmDdt.SectorSize != 512)) return false;
	for (ULONG i = 0; i < Count; i++) {
		if (Map[i].Signature != APM_VALID_SIGNATURE || Map[i].ApmTableSectors != Count ||
			!AddExtent(Ranges, i, Map[i].SectorStart, Map[i].SectorCount, Capacity)) return false;
	}
	if (!Mbr) return true;
	// An ARC hybrid intentionally aliases two of the Apple entries.
	if (Count < 8 || Header->ApmDdt.Signature != DDT_VALID_SIGNATURE ||
		Header->ApmDdt.SectorCount != Capacity || Map[1].SectorStart != 64 || Map[1].SectorCount != 1 ||
		Map[6].SectorStart != 1345 || Map[6].SectorCount + 1345 != Map[7].SectorStart ||
		Map[7].SectorStart <= 2048 || Map[7].SectorCount != 65536) return false;
	ULONG End = Map[7].SectorStart + Map[7].SectorCount;
	ULONG Limit = Capacity < ARCPLAN_GUARD_LIMIT ? Capacity : ARCPLAN_GUARD_LIMIT;
	return Part[0].Type == 0x41 && Part[0].SectorStart == 64 && Part[0].SectorCount == 1984 &&
		Part[1].SectorStart == 2048 && Part[1].SectorCount == Map[7].SectorStart - 2048 &&
		Part[2].SectorStart == Map[7].SectorStart && Part[2].SectorCount == 65536 &&
		Part[3].Type == 0xee && Part[3].Active == 0x7f && Part[3].SectorStart == End &&
		End <= Limit && Part[3].SectorCount == Limit - End;
}

// Reconstruct the proposed map from the target, never from submitted LBAs.
// Out, when supplied, receives the original Mac records including opaque bytes.
bool ArcFsPlanPreserve(PVOID Buffer, const ARCPART_REQUEST* Req, ARC_DISK_PLAN* Plan, PVOID Out) {
	PMBR_SECTOR Header = Buffer;
	PAPM_SECTOR Map = (PAPM_SECTOR)(Header + 1);
	PAPM_SECTOR Result = (PAPM_SECTOR)Out;
	ULONG Capacity = Req->CapacitySectors;
	if (Req->VolumeCount || !Req->NtMib ||
		!ArcPlanBuild(Req->CapacitySectors, Req->NtMib, NULL, 0, Plan) ||
		Header->ApmDdt.Signature != DDT_VALID_SIGNATURE || Header->ApmDdt.SectorSize != 512 ||
		Header->ApmDdt.SectorCount != Capacity || Map->Signature != APM_VALID_SIGNATURE ||
		!ArcFsCanReplace(Buffer, Capacity)) return false;

	ULONG Count = Map->ApmTableSectors;
	ULONG First = 1;
	if (Header->ValidMbr == MBR_VALID_SIGNATURE) {
		// ArcFsCanReplace checked the MBR aliases. Also require the exact
		// ARC boot prefix before treating entry 6 as replaceable boot media.
		static const char* Types[] = { "Apple_partition_map", "CD_partition_scheme",
			"Apple_Driver_ATA", "Apple_Driver_ATA", "Apple_Patches", "Apple_HFS",
			"CD_partition_scheme", "DOS_FAT_16" };
		for (ULONG i = 0; i < 8; i++) {
			if (i < 6 && (Map[i].SectorStart != Plan->Apm[i].Start ||
				Map[i].SectorCount != Plan->Apm[i].Count)) return false;
			if (strncmp(Map[i].Type, Types[i], 32) &&
				(i != 5 || strncmp(Map[i].Type, "Apple_Boot", 32))) return false;
		}
		First = 8;
	}

	// Follow contiguous extents in physical order, independently of APM order.
	ULONG Cursor = Map[First - 1].SectorStart + Map[First - 1].SectorCount;
	ULONG Next = Plan->Mbr[3].Start;
	ULONG Kept = 0;
	Plan->Count = 8;
	for (ULONG n = First; n < Count; n++) {
		ULONG i = First;
		while (i < Count && Map[i].SectorStart != Cursor) i++;
		if (i == Count) return false;
		PAPM_SECTOR Entry = &Map[i];
		Cursor += Entry->SectorCount;
		const char* Type = Entry->Type;
		if (!strncmp(Type, "Apple_Free", 32)) continue;
		if (First == 1 && Cursor <= 2048 &&
			(!strncmp(Type, "Apple_Driver43", 32) || !strncmp(Type, "Apple_Driver_ATA", 32) ||
			!strncmp(Type, "Apple_Driver_IOKit", 32) || !strncmp(Type, "Apple_FWDriver", 32) ||
			!strncmp(Type, "Apple_Patches", 32))) continue;
		if (strncmp(Type, "Apple_HFS", 32) && strncmp(Type, "Apple_HFSX", 32)) return false;
		if (Entry->SectorStart < Next || Entry->RelativeSectorStartData > Entry->SectorCount ||
			Entry->SectorCountData > Entry->SectorCount - Entry->RelativeSectorStartData) return false;
		if (Next < Entry->SectorStart) {
			if (Plan->Count >= ARCPLAN_MAX_ENTRIES) return false;
			Plan->Apm[Plan->Count++] = (ARCPLAN_RANGE){ Next, Entry->SectorStart - Next };
		}
		if (Plan->Count >= ARCPLAN_MAX_ENTRIES) return false;
		if (Result) Result[Plan->Count] = *Entry;
		Plan->Apm[Plan->Count++] = (ARCPLAN_RANGE){ Entry->SectorStart, Entry->SectorCount };
		Next = Cursor;
		Kept++;
	}
	if (!Kept || (Cursor != Capacity && !(First == 8 && Cursor == Capacity - Capacity % ARCPLAN_MIB_SECTORS)))
		return false;
	if (Next < Capacity) {
		if (Plan->Count >= ARCPLAN_MAX_ENTRIES) return false;
		Plan->Apm[Plan->Count++] = (ARCPLAN_RANGE){ Next, Capacity - Next };
	}
	return true;
}

// Boyer-Moore Horspool algorithm adapted from http://www-igm.univ-mlv.fr/~lecroq/string/node18.html#SECTION00180
static PBYTE mem_mem(PBYTE startPos, const void* pattern, size_t size, size_t patternSize)
{
	const BYTE* patternc = (const BYTE*)pattern;
	if (size < patternSize) return NULL;
	size_t table[256];

	// Preprocessing
	for (ULONG i = 0; i < 256; i++)
		table[i] = patternSize;
	for (size_t i = 0; i < patternSize - 1; i++)
		table[patternc[i]] = patternSize - i - 1;

	// Searching
	size_t j = 0;
	while (j <= size - patternSize)
	{
		BYTE c = startPos[j + patternSize - 1];
		if (patternc[patternSize - 1] == c && memcmp(pattern, startPos + j, patternSize - 1) == 0)
			return startPos + j;
		j += table[c];
	}

	return NULL;
}

static void ApmpInit(PAPM_SECTOR Apm, ULONG ApmPartitionCount, ULONG SectorStart, ULONG SectorCount) {
	Apm->Signature = APM_VALID_SIGNATURE;
	Apm->ApmTableSectors = ApmPartitionCount;
	Apm->SectorStart = SectorStart;
	Apm->SectorCount = SectorCount;
	Apm->SectorCountData = SectorCount;
	// osx disk utility does this for some reason??
	memset(&Apm->UnusedData[0x14C], 0xFF, 4);
}

/// <summary>
/// Gets the number of partitions in the Apple Partition Map.
/// </summary>
/// <param name="DeviceVectors">Device function table.</param>
/// <param name="DeviceId">Device ID.</param>
/// <param name="SectorSize">Sector size for the device.</param>
/// <returns>Partition count, 0 if error occurred or disk has no Apple Partition Map.</returns>
ULONG ArcFsApmPartitionCount(PDEVICE_VECTORS DeviceVectors, ULONG DeviceId, ULONG SectorSize) {
	ULONG CheckedPartitionCount = 0;

	do {
		// Read sector 1.
		int64_t Position64 = SectorSize;
		LARGE_INTEGER Position = INT64_TO_LARGE_INTEGER(Position64);

		ARC_STATUS Status = DeviceVectors->Seek(DeviceId, &Position, SeekAbsolute);
		if (ARC_FAIL(Status)) {
			//printf("Seek(1) fail %s\r\n", ArcGetErrorString(Status));
			break;
		}

		APM_SECTOR Apm = { 0 };
		ULONG Count;

		Status = DeviceVectors->Read(DeviceId, &Apm, sizeof(Apm), &Count);
		if (ARC_FAIL(Status)) {
			//printf("Read(1) fail %s\r\n", ArcGetErrorString(Status));
			break;
		}
		if (Count != sizeof(Apm)) {
			//printf("Read(1) fail %x!=%x\r\n", Count, sizeof(Apm));
			break;
		}
		if (Apm.Signature != APM_VALID_SIGNATURE) {
			//printf("Not APM(1), %x!=%x\r\n", Apm.Signature, APM_VALID_SIGNATURE);
			break;
		}

		ULONG PartitionCount = Apm.ApmTableSectors;

		// Double check the partition count we were provided.
		CheckedPartitionCount++;
		for (ULONG i = 1; i < PartitionCount; i++, CheckedPartitionCount++) {
			// Seek to sector.
			Position64 = SectorSize;
			Position64 *= (i + 1);
			Position = INT64_TO_LARGE_INTEGER(Position64);
			Status = DeviceVectors->Seek(DeviceId, &Position, SeekAbsolute);
			if (ARC_FAIL(Status)) {
				//printf("Seek(%d) fail %s\r\n", i+1, ArcGetErrorString(Status));
				break;
			}

			Status = DeviceVectors->Read(DeviceId, &Apm, sizeof(Apm), &Count); if (ARC_FAIL(Status)) {
				//printf("Read(%d) fail %s\r\n", i+1, ArcGetErrorString(Status));
				break;
			}
			if (Count != sizeof(Apm)) {
				//printf("Read(%d) fail %x!=%x\r\n", i+1, Count, sizeof(Apm));
				break;
			}
			if (Apm.Signature != APM_VALID_SIGNATURE) {
				//printf("Not APM(%d), %x!=%x\r\n", i+1, Apm.Signature, APM_VALID_SIGNATURE);
				break;
			}
			if (Apm.ApmTableSectors != PartitionCount) {
				//printf("Bad APM(%d), %x!=%x\r\n", i + 1, Apm.ApmTableSectors, PartitionCount);
				break;
			}

			// ok this partition looks good
		}
	} while (false);

	return CheckedPartitionCount;
}

/// <summary>
/// Gets the start and length of a partition.
/// </summary>
/// <param name="DeviceVectors">Device function table.</param>
/// <param name="DeviceId">Device ID.</param>
/// <param name="PartitionId">Partition number to obtain (1-indexed)</param>
/// <param name="SectorSize">Sector size for the device.</param>
/// <param name="SectorStart">On success obtains the start sector for the partition</param>
/// <param name="SectorCount">On success obtains the number of sectors of the partition</param>
/// <returns>ARC status code.</returns>
ARC_STATUS ArcFsPartitionObtain(PDEVICE_VECTORS DeviceVectors, ULONG DeviceId, ULONG PartitionId, ULONG SectorSize, PULONG SectorStart, PULONG SectorCount) {
	ULONG CurrentPartition = 0;

	// Seek to sector zero.
	ULONG PositionSector = 0;

	do {
		// Seek to MBR or extended partition position.
		int64_t Position64 = PositionSector;
		Position64 *= SectorSize;
		LARGE_INTEGER Position = INT64_TO_LARGE_INTEGER(Position64);
		ARC_STATUS Status = DeviceVectors->Seek(DeviceId, &Position, SeekAbsolute);
		if (ARC_FAIL(Status)) return Status;

		// Read single sector.
		MBR_SECTOR Mbr;
		ULONG Count;
		Status = DeviceVectors->Read(DeviceId, &Mbr, sizeof(Mbr), &Count);
		if (ARC_FAIL(Status)) return Status;
		if (Count != sizeof(Mbr)) return _EBADF;

		// Ensure MBR looks valid.
		if (Mbr.ValidMbr != MBR_VALID_SIGNATURE) return _EBADF;

		// Walk through all partitions in the MBR
		// Save off a pointer to the extended partition, if needed.
		PPARTITION_ENTRY ExtendedPartition = NULL;
		for (BYTE i = 0; i < sizeof(Mbr.Partitions) / sizeof(Mbr.Partitions[0]); i++) {
			BYTE Type = Mbr.Partitions[i].Type;
			if (Type == PARTITION_TYPE_EXTENDED_CHS || Type == PARTITION_TYPE_EXTENDED_LBA) {
				if (ExtendedPartition == NULL) ExtendedPartition = &Mbr.Partitions[i];
				else {
					// More than one extended partition is invalid.
					// No operation, for now, just only use the first extended partition.
				}
				continue;
			}
			if (Type == PARTITION_TYPE_FREE) continue;
			CurrentPartition++;
			if (CurrentPartition == PartitionId) {
				// Found the wanted partition.
				*SectorStart = PositionSector + Mbr.Partitions[i].SectorStart;
				*SectorCount = Mbr.Partitions[i].SectorCount;
				return _ESUCCESS;
			}
		}

		// Didn't find the partition.
		// If there's no extended partition, then error.
		if (ExtendedPartition == NULL) return _ENODEV;
		if (ExtendedPartition->SectorCount == 0) return _ENODEV;

		// Seek to extended partition.
		PositionSector += ExtendedPartition->SectorStart;
	} while (true);
	// should never reach here
	return _ENODEV;
}

/// <summary>
/// Gets the number of partitions on a disk (MBR only).
/// </summary>
/// <param name="DeviceId">Device ID.</param>
/// <param name="PartitionCount">On success obtains the number of partitions</param>
/// <returns>ARC status code</returns>
ARC_STATUS ArcFsPartitionCount(ULONG DeviceId, PULONG PartitionCount) {
	if (PartitionCount == NULL) return _EINVAL;
	// Get the device.
	PARC_FILE_TABLE Device = ArcIoGetFile(DeviceId);
	if (Device == NULL) return _EBADF;
	// Can't be a file.
	if (Device->DeviceId != FILE_IS_RAW_DEVICE) return _EBADF;
	if (Device->GetSectorSize == NULL) return _EBADF;
	ULONG SectorSize;
	if (ARC_FAIL(Device->GetSectorSize(DeviceId, &SectorSize))) return _EBADF;
	// Must have a sector size at least 512 bytes.
	if (SectorSize < sizeof(MBR_SECTOR)) return _EBADF;
	PDEVICE_VECTORS DeviceVectors = Device->DeviceEntryTable;

	//*PartitionCount = ArcFsApmPartitionCount(DeviceVectors, DeviceId, Device->u.DiskContext.SectorSize);
	*PartitionCount = ArcFsMbrPartitionCount(DeviceVectors, DeviceId, SectorSize);
	return _ESUCCESS;
}

/// <summary>
/// Gets the number of MBR partitions on a disk.
/// </summary>
/// <param name="DeviceVectors">Device function table.</param>
/// <param name="DeviceId">Device ID.</param>
/// <param name="SectorSize">Sector size for the device.</param>
/// <returns>Number of partitions or 0 on failure</returns>
ULONG ArcFsMbrPartitionCount(PDEVICE_VECTORS DeviceVectors, ULONG DeviceId, ULONG SectorSize) {
	ULONG MbrPartitionCount = 0;

	// Seek to sector zero.
	ULONG PositionSector = 0;

	do {
		// Seek to MBR or extended partition position.
		int64_t Position64 = PositionSector;
		Position64 *= SectorSize;
		LARGE_INTEGER Position = INT64_TO_LARGE_INTEGER(Position64);
		ARC_STATUS Status = DeviceVectors->Seek(DeviceId, &Position, SeekAbsolute);
		if (ARC_FAIL(Status)) break;

		// Read single sector.
		MBR_SECTOR Mbr;
		ULONG Count;
		Status = DeviceVectors->Read(DeviceId, &Mbr, sizeof(Mbr), &Count);
		if (ARC_FAIL(Status)) break;
		if (Count != sizeof(Mbr)) break;

		// Ensure MBR looks valid.
		if (Mbr.ValidMbr != MBR_VALID_SIGNATURE) break;

		// Walk through all partitions in the MBR
		// Save off a pointer to the extended partition, if needed.
		PPARTITION_ENTRY ExtendedPartition = NULL;
		for (BYTE i = 0; i < sizeof(Mbr.Partitions) / sizeof(Mbr.Partitions[0]); i++) {
			BYTE Type = Mbr.Partitions[i].Type;
			if (Type == PARTITION_TYPE_EXTENDED_CHS || Type == PARTITION_TYPE_EXTENDED_LBA) {
				if (ExtendedPartition == NULL) ExtendedPartition = &Mbr.Partitions[i];
				else {
					// More than one extended partition is invalid.
					// No operation, for now, just only use the first extended partition.
				}
				continue;
			}
			if (Type == PARTITION_TYPE_FREE) continue;
			MbrPartitionCount++;
		}

		// Didn't find the partition.
		// If there's no extended partition, then MBR has been successfully enumerated.
		if (ExtendedPartition == NULL) break;
		if (ExtendedPartition->SectorCount == 0) break;

		// Seek to extended partition.
		PositionSector += ExtendedPartition->SectorStart;
	} while (true);
	return MbrPartitionCount;
}

static ULONG ApmpRolw1(USHORT Value) {
	return (Value << 1) | (Value >> 15);
}

// Classic driver loading notes from the original writer. ATA always checks
// the checksum. SCSI Manager 4.3 only checks names starting with "Maci".
// With an AIX signature (0xc9c2d4c1), SCSI reads the DDT sector at 0x30.
// The driver offsets are then relative to the DDT, while APM entries still
// use disk-relative sectors. Without a valid first map entry it tries the
// old-style DDT driver. Otherwise it looks for at least one Apple_HFS entry.
// SCSI drivers are 68K regardless of BootCodeArchitecture.
//
// same algorithm as in OSX MediaKit
static ULONG ApmpDriverChecksum(PUCHAR Buffer, ULONG Length) {
	ULONG Checksum = 0;
	for (ULONG i = 0; i < Length; i++) {
		Checksum = ApmpRolw1((USHORT)(Buffer[i] + Checksum));
	}
	if (Checksum == 0) return 0xFFFF;
	return (USHORT)Checksum;
}

unsigned int Crc32(PVOID Buffer, ULONG Length) {
	ULONG i;
	int j;
	unsigned int byte, crc, mask;

	PUCHAR Message = (PUCHAR)Buffer;

	i = 0;
	crc = 0xFFFFFFFF;
	while (i < Length) {
		byte = Message[i];            // Get next byte.
		crc = crc ^ byte;
		for (j = 7; j >= 0; j--) {    // Do eight times.
			mask = -(crc & 1);
			crc = (crc >> 1) ^ (0xEDB88320 & mask);
		}
		i = i + 1;
	}
	return ~crc;
}

static USHORT RppUcs2UpperCaseByTable(USHORT Char) {
	static const USHORT sc_UnicodeTables[] = {
		// This table is the data from l_intl.nls, but without the 2-element header, and only the uppercase half of the data.
#include "ucs2tbl.inc"
	};

	if (Char < 'a') return Char;
	if (Char <= 'z') return (Char - 'a' + 'A');

	USHORT Offset = Char >> 8;
	Offset = sc_UnicodeTables[Offset];
	Offset += (Char >> 4) & 0xF;
	Offset = sc_UnicodeTables[Offset];
	Offset += (Char & 0xF);
	Offset = sc_UnicodeTables[Offset];

	return Char + (SHORT)Offset;
}

static ARC_STATUS RppWriteUpCaseTable(ULONG DeviceId, PDEVICE_VECTORS Vectors) {
	// Writes the $UpCase table to disk at current location.
	// We compute the table and write a sector at a time.
	BYTE Sector[0x200];
	PU16LE pLittle = (PU16LE)(ULONG)Sector;

	ULONG Char = 0;
	while (Char <= 0xFFFF) {
		// Fill in this sector
		for (ULONG i = 0; i < sizeof(Sector) / sizeof(*pLittle); i++, Char++) {
			pLittle[i].v = RppUcs2UpperCaseByTable((USHORT)Char);
		}
		// And write it to disk
		ULONG Count = 0;
		ARC_STATUS Status = Vectors->Write(DeviceId, Sector, sizeof(Sector), &Count);
		if (ARC_FAIL(Status) || Count != sizeof(Sector)) {
			if (ARC_SUCCESS(Status)) Status = _EIO;
			return Status;
		}
	}
	return _ESUCCESS;
}

static ARC_STATUS RppWriteAttrDef(ULONG DeviceId, PDEVICE_VECTORS Vectors) {
	// Writes the AttrDef file to disk at current location.
	static const BYTE sc_AttrDef[] = {
#include "attrdef.inc"
	};

	ULONG Count = 0;
	ARC_STATUS Status = Vectors->Write(DeviceId, sc_AttrDef, sizeof(sc_AttrDef), &Count);
	if (ARC_SUCCESS(Status) && Count != sizeof(sc_AttrDef)) Status = _EIO;
	if (ARC_FAIL(Status)) return Status;

	// Write the remaining data (all zero) a cluster at a time.
	BYTE Cluster[0x1000] = { 0 };
	for (ULONG i = 0; i < 0x8000 / sizeof(Cluster); i++) {
		Status = Vectors->Write(DeviceId, Cluster, sizeof(Cluster), &Count);
		if (ARC_SUCCESS(Status) && Count != sizeof(Cluster)) Status = _EIO;
		if (ARC_FAIL(Status)) return Status;
	}
	return Status;
}

static void RppDecodeRle(PBYTE Rle, ULONG Length, PBYTE Decoded, ULONG LengthOut) {
	ULONG itOut = 0;
	for (ULONG i = 0; i < Length && itOut < LengthOut; i++) {
		BYTE Value = Rle[i];
		if (Value != 0xFF) {
			Decoded[itOut] = Value;
			itOut++;
			continue;
		}
		i++;
		Value = Rle[i];
		if (Value == 0) {
			Decoded[itOut] = 0xFF;
			itOut++;
			continue;
		}

		BYTE Length = Value;
		i++;
		Value = Rle[i];
		if ((itOut + Length) > LengthOut) break;
		memset(&Decoded[itOut], Value, Length);
		itOut += Length;
	}
}

static bool RppClusterFitsIn24Bits(int64_t ClusterOffset) {
	int value = 64 - __builtin_clzll(ClusterOffset);
	return value <= 24;
}

static bool RppMftWriteCluster24(PBYTE pMft, ULONG Offset, int64_t ClusterOffset) {
	if (!RppClusterFitsIn24Bits(ClusterOffset)) return false;
	U32LE ClusterValue = { .v = (ULONG)ClusterOffset };
	BYTE LengthSize = pMft[Offset] & 0xF;
	memcpy(&pMft[Offset + LengthSize + 1], (PBYTE)(ULONG)&ClusterValue, 3);
	return true;
}

static bool RppMftWriteBadCluster24(PBYTE pMft, ULONG Offset, int64_t ClusterOffset) {
	if (!RppClusterFitsIn24Bits(ClusterOffset)) return false;
	U32LE ClusterValue = { .v = (ULONG)ClusterOffset };
	memcpy(&pMft[Offset + 1], (PBYTE)(ULONG)&ClusterValue, 3);
	return true;
}

static ARC_STATUS RpFormatNtfs(ULONG DeviceId, PDEVICE_VECTORS Vectors, ULONG StartSector, ULONG SizeMb, ULONG MbrSig) {
	// Formats a partition with size SizeMb as NTFS 1.1

	// This is the most minimialist of NTFS formatters. We hardcode boot sectors and MFTs and AttrDef and UpCase, and patch the offsets/lengths appropriately.
	// Then we write to disk boot sectors, MFT, MFTMirror, LogFile (FF-filled), AttrDef, Bitmap (make sure to calculate this correctly, with correct length!), UpCase.
	// Finally, seek to last sector and write backup boot sector.

	// BUGBUG: this is technically not 100% correct, but NT 4 autochk will recognise and fix errors anyway.

	// Given the MFT compression, this will only work for partitions up to 64GB
	// (all cluster offsets must fit into 24 bits, $BadClus has a "length" of the whole disk)
	if (SizeMb > (0x1000000 / (0x100000 / 0x1000))) {
		return _E2BIG;
	}

	static const BYTE sc_NtfsBoot[] = {
#ifdef NTFS_FOR_NT4
#include "ntfsboot4.inc"
#else
#include "ntfsboot.inc"
#endif
	};

	static const BYTE sc_NtfsRootDir[] = {
#include "ntfsroot.inc"
	};

	static const BYTE sc_NtfsMftRle[] = {
#include "ntfsmft.inc"
	};

	// Allocate 64KB from heap for MFT decompression, etc
	// NT4 allows this to be 16KB, NT 3.5x does not.
#ifdef NTFS_FOR_NT4
#define MFT_OFFSET_FROM_1KB_TO_4KB(Offset) Offset
#else
#define MFT_OFFSET_FROM_1KB_TO_4KB(Offset) (((Offset) % 0x400) + (((Offset) / 0x400) * 0x1000))
#endif
	PBYTE pMft = (PBYTE)malloc(0x4000);
	if (pMft == NULL) return _ENOMEM;

	// Decompress RLE compressed MFT to allocated buffer
	RppDecodeRle(sc_NtfsMftRle, sizeof(sc_NtfsMftRle), pMft, 0x4000);

#ifndef NTFS_FOR_NT4
	// Convert MFT from 1024 byte entries to 4KB entries.
	enum {
		FILE_UPDATE_SEQUENCE_OFF_OFFSET = 0x04,
		FILE_UPDATE_SEQUENCE_COUNT_OFFSET = 0x06,
		FILE_ATTRIBUTE_OFF_OFFSET = 0x14,
		FILE_HEADER_REAL_SIZE_OFFSET = 0x18,
		FILE_HEADER_ALLOCATED_SIZE_OFFSET = 0x1C,
	};
	PBYTE pMft4K = (PBYTE)malloc(MFT_OFFSET_FROM_1KB_TO_4KB(0x4000));
	if (pMft4K == NULL) {
		free(pMft);
		return _ENOMEM;
	}
	memset(pMft4K, 0, MFT_OFFSET_FROM_1KB_TO_4KB(0x4000));
	for (
		int inOff = 0, outOff = 0;
		inOff < 0x4000;
		inOff += 0x400, outOff += MFT_OFFSET_FROM_1KB_TO_4KB(0x400)
	) {
		memcpy(&pMft4K[outOff], &pMft[inOff], 0x400);
		U32LE mftSize = { .v = MFT_OFFSET_FROM_1KB_TO_4KB(0x400) };
		memcpy(&pMft4K[outOff + FILE_HEADER_ALLOCATED_SIZE_OFFSET], (PBYTE)(ULONG)&mftSize, sizeof(mftSize));
		// Expand the update sequence by 6 entries to 9 to take into account the extra allocated size.
		// Including 64-bit alignment, this is another 0x10 bytes all zerofilled.
		U32LE temp32 = { .v = 0 };
		U16LE temp16 = { .v = 0 };
		// 1) get offset to attribute data.
		memcpy((PBYTE)(ULONG)&temp16, &pMft4K[outOff + FILE_ATTRIBUTE_OFF_OFFSET], sizeof(temp16));
		// 2) copy all data up by 0x10 bytes, zerofill the bytes left behind
		memmove(&pMft4K[outOff + temp16.v + 0x10], &pMft4K[outOff + temp16.v], 0x400 - temp16.v);
		memset(&pMft4K[outOff + temp16.v], 0, 0x10);
		// 3) fix up offsets, lengths and counts
		temp16.v += 0x10;
		memcpy(&pMft4K[outOff + FILE_ATTRIBUTE_OFF_OFFSET], (PBYTE)(ULONG)&temp16, sizeof(temp16));

		temp16.v = 9;
		memcpy(&pMft4K[outOff + FILE_UPDATE_SEQUENCE_COUNT_OFFSET], (PBYTE)(ULONG)&temp16, sizeof(temp16));

		memcpy((PBYTE)(ULONG)&temp32, &pMft4K[outOff + FILE_HEADER_REAL_SIZE_OFFSET], sizeof(temp32));
		temp32.v += 0x10;
		memcpy(&pMft4K[outOff + FILE_HEADER_REAL_SIZE_OFFSET], (PBYTE)(ULONG)&temp32, sizeof(temp32));
		// 4) make sure u16 usn[0] is at end of each sector
		memcpy((PBYTE)(ULONG)&temp16, &pMft4K[outOff + FILE_UPDATE_SEQUENCE_OFF_OFFSET], sizeof(temp16));
		if ((ULONG)temp16.v >= temp32.v) {
			// invalid MFT?!
			free(pMft4K);
			free(pMft);
			return _EBADF;
		}
		memcpy((PBYTE)(ULONG)&temp16, &pMft4K[outOff + temp16.v], sizeof(temp16));

		for (ULONG offUsn = 0; offUsn < MFT_OFFSET_FROM_1KB_TO_4KB(0x400); offUsn += 0x200) {
			memcpy(&pMft4K[outOff + offUsn + 0x1FE], (PBYTE)(ULONG)&temp16, sizeof(temp16));
		}
	}
	free(pMft);
	pMft = pMft4K;
#endif

	// Allocate space for empty cluster
	BYTE EmptyCluster[0x1000] = { 0 };

	// Allocate space from stack for boot sector and copy from ntfsboot
	BYTE BootSector[0x200];
	memcpy(BootSector, sc_NtfsBoot, sizeof(BootSector));

	// Allocate space from stack for root directory
	BYTE RootDir[0x1000];
	memcpy(RootDir, sc_NtfsRootDir, sizeof(sc_NtfsRootDir));

	enum {
		NTFSBOOT_OFFSET_SIZE = 0x28,
		NTFSBOOT_OFFSET_BACKUP_MFT = 0x38,
		NTFSBOOT_OFFSET_VOLUME_SERIAL = 0x48
	};

	// ntfsboot.inc hardcodes a cluster size of 4KB, that is, 
	int64_t PartitionSizeInSectors = ( ((int64_t)SizeMb) * REPART_MB_SECTORS) - 1;

	{
		LARGE_INTEGER PartitionSizeInSectorsLi = { .QuadPart = PartitionSizeInSectors };
		memcpy(&BootSector[NTFSBOOT_OFFSET_SIZE], (void*)(ULONG)&PartitionSizeInSectorsLi, sizeof(PartitionSizeInSectors));
	}

	// Calculate the offset to the backup MFT in clusters. That is: sector count / (2 * 8), where 8 is number of sectors per cluster.
	int64_t BackupMftCluster = PartitionSizeInSectors / (2 * 8);
	// The partition size in clusters is exactly two times the length of this.
	int64_t PartitionSizeInClusters = BackupMftCluster * 2;

	{
		LARGE_INTEGER BackupMftClusterLi = { .QuadPart = BackupMftCluster };
		memcpy(&BootSector[NTFSBOOT_OFFSET_BACKUP_MFT], (void*)(ULONG)&BackupMftClusterLi, sizeof(BackupMftClusterLi));
	}

	// Calculate the new volume serial.
	// Use the same hashing algorithm to calculate the upper half as NT itself does; but for the low part use the bitwise NOT of the MBR signature.
	{
		LARGE_INTEGER NewVolumeSerial;
		NewVolumeSerial.LowPart = ~MbrSig;

		U32LE volid = { .v = MbrSig };

		PUCHAR pNvs = (PUCHAR)(ULONG)&volid;
		for (ULONG i = 0; i < sizeof(ULONG); i++) {
			volid.v += *pNvs++;
			volid.v = (volid.v >> 2) + (volid .v<< 30);
		}
		NewVolumeSerial.HighPart = volid.v;
		memcpy(&BootSector[NTFSBOOT_OFFSET_VOLUME_SERIAL], (void*)(ULONG)&NewVolumeSerial, sizeof(NewVolumeSerial));
	}

	// Calculate the offsets for each file.
	enum {

#ifdef NTFS_FOR_NT4
		MFT_MFTMIRR_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x5A8),
		MFT_LOGFILE_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x9A8),
		MFT_ATTRDEF_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x11A8),
		MFT_ROOTDIR_INDEX_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x15E0),
		MFT_BITMAP_DISKLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x18B8),
		MFT_BITMAP_REALLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x18C0),
		MFT_BITMAP_CLUSLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x1978),
		MFT_BITMAP_REALSIZE_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x1988),
		MFT_BITMAP_FILESIZE_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x1990),
		MFT_BITMAP_VALIDLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x1998),
		MFT_BITMAP_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x19A0),
		MFT_BADCLUS_CLUS64_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x2198),
		MFT_BADCLUS_DISKLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x21A8),
		MFT_BADCLUS_REALLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x21B0),
		MFT_BADCLUS_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x21C8),
		MFT_UPCASE_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x29A0),

		ROOTDIR_DISKLEN_OFFSET = 0x160,
		ROOTDIR_REALLEN_OFFSET = 0x168,

		MFT_BACKUP_CLUSTERS = 1,
#else
		MFT_MFT_DISKLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0xB8 + 0x10), // 0x10000
		MFT_MFT_REALLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0xC0 + 0x10), // 0x10000
		MFT_MFT_CLUSLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x178 + 0x10), // 0x0F
		MFT_MFT_REALSIZE_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x188 + 0x10), // 0x10000
		MFT_MFT_FILESIZE_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x190 + 0x10), // 0x10000
		MFT_MFT_VALIDLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x198 + 0x10), // 0x10000
		MFT_MFT_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x1A0 + 0x10),
		MFT_MFTMIRR_DISKLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x4B8 + 0x10), // 0x4000
		MFT_MFTMIRR_REALLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x4C0 + 0x10), // 0x4000
		MFT_MFTMIRR_CLUSLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x580 + 0x10), // 3
		MFT_MFTMIRR_REALSIZE_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x590 + 0x10), // 0x4000
		MFT_MFTMIRR_FILESIZE_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x598 + 0x10), // 0x4000
		MFT_MFTMIRR_VALIDLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x5A0 + 0x10), // 0x4000
		MFT_MFTMIRR_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x5A8 + 0x10),
		MFT_LOGFILE_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x9A8 + 0x10),
		MFT_ATTRDEF_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x11A8 + 0x10),
		MFT_ROOTDIR_INDEX_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x15E0 + 0x10),
		MFT_BITMAP_DISKLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x18B8 + 0x10),
		MFT_BITMAP_REALLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x18C0 + 0x10),
		MFT_BITMAP_CLUSLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x1978 + 0x10),
		MFT_BITMAP_REALSIZE_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x1988 + 0x10),
		MFT_BITMAP_FILESIZE_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x1990 + 0x10),
		MFT_BITMAP_VALIDLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x1998 + 0x10),
		MFT_BITMAP_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x19A0 + 0x10),
		MFT_BADCLUS_CLUS64_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x2198 + 0x10),
		MFT_BADCLUS_DISKLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x21A8 + 0x10),
		MFT_BADCLUS_REALLEN_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x21B0 + 0x10),
		MFT_BADCLUS_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x21C8 + 0x10),
		MFT_UPCASE_OFFSET = MFT_OFFSET_FROM_1KB_TO_4KB(0x29A0 + 0x10),

		ROOTDIR_DISKLEN_OFFSET = 0x160,
		ROOTDIR_REALLEN_OFFSET = 0x168,

		ROOTDIR_MFT_DISKLEN_OFFSET = 0x288,
		ROOTDIR_MFT_REALLEN_OFFSET = 0x290,

		ROOTDIR_MFTMIRR_DISKLEN_OFFSET = 0x288,
		ROOTDIR_MFTMIRR_REALLEN_OFFSET = 0x290,

		MFT_BACKUP_CLUSTERS = 4,
#endif
	};

	ARC_STATUS Status = _ESUCCESS;

	// Calculate the number of clusters for $Bitmap.
	// PartitionSizeInClusters / 8.
	int64_t BitmapCountBytes = (PartitionSizeInClusters / 8);
	if ((PartitionSizeInClusters & 7) != 0) BitmapCountBytes++;
	int32_t BitmapCountClusters = (ULONG)(BitmapCountBytes / 0x1000);
	if ((BitmapCountBytes & 0xFFF) != 0) BitmapCountClusters++;
	LARGE_INTEGER BitmapRealSize = { .QuadPart = BitmapCountClusters };
	BitmapRealSize.QuadPart *= 0x1000;
	LARGE_INTEGER BitmapDiskSize = { .QuadPart = BitmapCountBytes };
#ifndef NTFS_FOR_NT4
	LARGE_INTEGER MftSize = { .QuadPart = MFT_OFFSET_FROM_1KB_TO_4KB(0x4000) };
	LARGE_INTEGER MftMirrSize = { .QuadPart = MFT_OFFSET_FROM_1KB_TO_4KB(0x1000) };
#endif
	do {
		// MftMirr is at BackupMftCluster.
		if (!RppMftWriteCluster24(pMft, MFT_MFTMIRR_OFFSET, BackupMftCluster)) {
			//printf("bad backup: %08x\r\n", (ULONG)BackupMftCluster);
			Status = _E2BIG;
			break;
		}

		int64_t CurrentCluster = BackupMftCluster + MFT_BACKUP_CLUSTERS;

		// LogFile is after BackupMft.
		if (!RppMftWriteCluster24(pMft, MFT_LOGFILE_OFFSET, CurrentCluster)) {
			//printf("bad logfile: %08x\r\n", (ULONG)CurrentCluster);
			Status = _E2BIG;
			break;
		}

		// AttrDef is after LogFile
		CurrentCluster += 1024;
		if (!RppMftWriteCluster24(pMft, MFT_ATTRDEF_OFFSET, CurrentCluster)) {
			//printf("bad attrdef: %08x\r\n", (ULONG)CurrentCluster);
			Status = _E2BIG;
			break;
		}

		// Root directory index is after AttrDef
		CurrentCluster += 9;
		if (!RppMftWriteCluster24(pMft, MFT_ROOTDIR_INDEX_OFFSET, CurrentCluster)) {
			//printf("bad rootdir: %08x\r\n", (ULONG)CurrentCluster);
			Status = _E2BIG;
			break;
		}

		// Bitmap is after root directory index
		CurrentCluster += 1;
		if (!RppMftWriteCluster24(pMft, MFT_BITMAP_OFFSET, CurrentCluster)) {
			//printf("bad bitmap: %08x\r\n", (ULONG)CurrentCluster);
			Status = _E2BIG;
			break;
		}

		// Also copy in the new filesizes for the bitmap file, into the MFT and root directory
		// note: BitmapDiskSize is size, BitmapRealSize is "size on disk" (ie, multiple of clusters)
		memcpy(&pMft[MFT_BITMAP_DISKLEN_OFFSET], (PVOID)(ULONG)&BitmapDiskSize, sizeof(BitmapDiskSize));
		memcpy(&pMft[MFT_BITMAP_REALLEN_OFFSET], (PVOID)(ULONG)&BitmapRealSize, sizeof(BitmapRealSize));
		memcpy(&pMft[MFT_BITMAP_REALSIZE_OFFSET], (PVOID)(ULONG)&BitmapRealSize, sizeof(BitmapRealSize));
		memcpy(&pMft[MFT_BITMAP_FILESIZE_OFFSET], (PVOID)(ULONG)&BitmapDiskSize, sizeof(BitmapDiskSize));
		memcpy(&pMft[MFT_BITMAP_VALIDLEN_OFFSET], (PVOID)(ULONG)&BitmapDiskSize, sizeof(BitmapDiskSize));
		memcpy(&RootDir[ROOTDIR_DISKLEN_OFFSET], (PVOID)(ULONG)&BitmapDiskSize, sizeof(BitmapDiskSize));
		memcpy(&RootDir[ROOTDIR_REALLEN_OFFSET], (PVOID)(ULONG)&BitmapRealSize, sizeof(BitmapRealSize));

		// Need to also specify the new length in MFT for bitmap.
		if (BitmapCountClusters >= 0x100) {
			// This is for a single byte, which implies ~32GB partition limit.
			// Just don't bother supporting this for now as we have 8GB limit on NT partition anyway:
			// To support this, we would have to increase the header byte and move the other bytes away enough space.
			Status = _E2BIG;
			break;
		}
		pMft[MFT_BITMAP_OFFSET + 1] = (BYTE)BitmapCountClusters;
		// BUGBUG: this is u64, but cluster count fits in a byte, that was just checked.
		pMft[MFT_BITMAP_CLUSLEN_OFFSET] = (BYTE)BitmapCountClusters - 1;

#ifndef NTFS_FOR_NT4
		// Need to fix up the lengths of primary and backup MFTs.
		memcpy(&pMft[MFT_MFT_DISKLEN_OFFSET], (PVOID)(ULONG)&MftSize, sizeof(MftSize));
		memcpy(&pMft[MFT_MFT_REALLEN_OFFSET], (PVOID)(ULONG)&MftSize, sizeof(MftSize));
		memcpy(&pMft[MFT_MFT_REALSIZE_OFFSET], (PVOID)(ULONG)&MftSize, sizeof(MftSize));
		memcpy(&pMft[MFT_MFT_FILESIZE_OFFSET], (PVOID)(ULONG)&MftSize, sizeof(MftSize));
		memcpy(&pMft[MFT_MFT_VALIDLEN_OFFSET], (PVOID)(ULONG)&MftSize, sizeof(MftSize));
		memcpy(&RootDir[ROOTDIR_DISKLEN_OFFSET], (PVOID)(ULONG)&MftSize, sizeof(MftSize));
		memcpy(&RootDir[ROOTDIR_REALLEN_OFFSET], (PVOID)(ULONG)&MftSize, sizeof(MftSize));

		pMft[MFT_MFT_OFFSET + 1] = 0x10;
		pMft[MFT_MFT_CLUSLEN_OFFSET] = 0x10 - 1;

		memcpy(&pMft[MFT_MFTMIRR_DISKLEN_OFFSET], (PVOID)(ULONG)&MftMirrSize, sizeof(MftMirrSize));
		memcpy(&pMft[MFT_MFTMIRR_REALLEN_OFFSET], (PVOID)(ULONG)&MftMirrSize, sizeof(MftMirrSize));
		memcpy(&pMft[MFT_MFTMIRR_REALSIZE_OFFSET], (PVOID)(ULONG)&MftMirrSize, sizeof(MftMirrSize));
		memcpy(&pMft[MFT_MFTMIRR_FILESIZE_OFFSET], (PVOID)(ULONG)&MftMirrSize, sizeof(MftMirrSize));
		memcpy(&pMft[MFT_MFTMIRR_VALIDLEN_OFFSET], (PVOID)(ULONG)&MftMirrSize, sizeof(MftMirrSize));
		memcpy(&RootDir[ROOTDIR_DISKLEN_OFFSET], (PVOID)(ULONG)&MftMirrSize, sizeof(MftMirrSize));
		memcpy(&RootDir[ROOTDIR_REALLEN_OFFSET], (PVOID)(ULONG)&MftMirrSize, sizeof(MftMirrSize));

		pMft[MFT_MFTMIRR_OFFSET + 1] = 4;
		pMft[MFT_MFTMIRR_CLUSLEN_OFFSET] = 4 - 1;
#endif

		// Bad clusters which specifies the whole disk.
		if (!RppMftWriteBadCluster24(pMft, MFT_BADCLUS_OFFSET, PartitionSizeInClusters + 1)) {
			//printf("bad badclus: %08x\r\n", (ULONG)CurrentCluster);
			Status = _E2BIG;
			break;
		}

		// Also copy in the partition size in clusters to the other place in that MFT entry.
		{
			LARGE_INTEGER PartSizeClus = { .QuadPart = PartitionSizeInClusters };
			memcpy(&pMft[MFT_BADCLUS_CLUS64_OFFSET], (PVOID)(ULONG)&PartSizeClus, sizeof(PartSizeClus));
			// Size on disk + size of file needs to be equal to the partition size in bytes
			// This implies a partition size limit of 1EB, good luck with putting that in an MBR though
			PartSizeClus.QuadPart *= 0x1000;
			memcpy(&pMft[MFT_BADCLUS_DISKLEN_OFFSET], (PVOID)(ULONG)&PartSizeClus, sizeof(PartSizeClus));
			memcpy(&pMft[MFT_BADCLUS_REALLEN_OFFSET], (PVOID)(ULONG)&PartSizeClus, sizeof(PartSizeClus));
		}

		// Uppercase table is after bitmap.
		CurrentCluster += BitmapCountClusters;
		if (!RppMftWriteCluster24(pMft, MFT_UPCASE_OFFSET, CurrentCluster)) {
			//printf("bad upcase: %08x\r\n", (ULONG)CurrentCluster);
			Status = _E2BIG;
			break;
		}
	} while (false);

	if (ARC_FAIL(Status)) {
		free(pMft);
		return Status;
	}

	// MFT has been created for this partition.

	// Now we start writing.
	int64_t SectorOffset64 = StartSector;
	SectorOffset64 *= REPART_SECTOR_SIZE;

	do {
		// Seek to the partition start.
		LARGE_INTEGER SectorOffset = { .QuadPart = SectorOffset64 };
		Status = Vectors->Seek(DeviceId, &SectorOffset, SeekAbsolute);
		if (ARC_FAIL(Status)) break;

		// Write the boot sector, followed by the remainder of the boot code
		ULONG Count = 0;
		Status = Vectors->Write(DeviceId, BootSector, sizeof(BootSector), &Count);
		if (ARC_SUCCESS(Status) && Count != sizeof(BootSector)) Status = _EIO;
		if (ARC_FAIL(Status)) break;
		Status = Vectors->Write(DeviceId, &sc_NtfsBoot[sizeof(BootSector)], sizeof(sc_NtfsBoot) - sizeof(BootSector), &Count);
		if (ARC_SUCCESS(Status) && Count != (sizeof(sc_NtfsBoot) - sizeof(BootSector))) Status = _EIO;
		if (ARC_FAIL(Status)) break;
		Status = Vectors->Write(DeviceId, EmptyCluster, sizeof(EmptyCluster), &Count);
		if (ARC_SUCCESS(Status) && Count != sizeof(EmptyCluster)) Status = _EIO;
		if (ARC_FAIL(Status)) break;

		// Write the used bitmap for the primary MFT. This is 64k clusters (256MB), with the first 16 clusters being used
		EmptyCluster[0] = EmptyCluster[1] = 0xFF;
		Status = Vectors->Write(DeviceId, EmptyCluster, sizeof(EmptyCluster), &Count);
		if (ARC_SUCCESS(Status) && Count != sizeof(EmptyCluster)) Status = _EIO;
		if (ARC_FAIL(Status)) break;
		EmptyCluster[0] = EmptyCluster[1] = 0x00;
		Status = Vectors->Write(DeviceId, EmptyCluster, sizeof(EmptyCluster), &Count);
		if (ARC_SUCCESS(Status) && Count != sizeof(EmptyCluster)) Status = _EIO;
		if (ARC_FAIL(Status)) break;
		
		// Write the primary MFT.
		Status = Vectors->Write(DeviceId, pMft, MFT_OFFSET_FROM_1KB_TO_4KB(0x4000), &Count);
		if (ARC_SUCCESS(Status) && Count != MFT_OFFSET_FROM_1KB_TO_4KB(0x4000)) Status = _EIO;
		if (ARC_FAIL(Status)) break;

		// Seek to the backup MFT location.
		SectorOffset.QuadPart += (BackupMftCluster * 0x1000);
		Status = Vectors->Seek(DeviceId, &SectorOffset, SeekAbsolute);
		if (ARC_FAIL(Status)) break;

		// Write the backup MFT, which is only the first 4 elements of the primary MFT.
		Status = Vectors->Write(DeviceId, pMft, MFT_OFFSET_FROM_1KB_TO_4KB(0x1000), &Count);
		if (ARC_SUCCESS(Status) && Count != MFT_OFFSET_FROM_1KB_TO_4KB(0x1000)) Status = _EIO;
		if (ARC_FAIL(Status)) break;

		// Next up is logfile which is 4MB FF-filled
		memset(EmptyCluster, 0xFF, sizeof(EmptyCluster));
		for (ULONG i = 0; i < 0x400000 / 0x1000; i++) {
			Status = Vectors->Write(DeviceId, EmptyCluster, sizeof(EmptyCluster), &Count);
			if (ARC_SUCCESS(Status) && Count != sizeof(EmptyCluster)) Status = _EIO;
			if (ARC_FAIL(Status)) break;
		}
		if (ARC_FAIL(Status)) break;
		memset(EmptyCluster, 0, sizeof(EmptyCluster));

		// Next up is AttrDef
		Status = RppWriteAttrDef(DeviceId, Vectors);
		if (ARC_FAIL(Status)) break;

		// Next up is root directory index
		Status = Vectors->Write(DeviceId, RootDir, sizeof(RootDir), &Count);
		if (ARC_SUCCESS(Status) && Count != sizeof(RootDir)) Status = _EIO;
		if (ARC_FAIL(Status)) break;

		// Next up is bitmap.
		// This bitmap starts at the MFT cluster (cluster 4)
		// One bit set per used cluster.

		{
			// First, write the initial bitmap cluster. This represents 32768 clusters.
			// Cluster 0 "unused" (really bootdata, nothing will write to that), then next 7 (for NT4) or 28 (for NT3.x) clusters are used by the MFT so set that.
#ifdef NTFS_FOR_NT4
			EmptyCluster[0] = 0xF7;
#else
			EmptyCluster[0] = EmptyCluster[1] = 0xFF;
			EmptyCluster[2] = 0x07;
#endif
			Status = Vectors->Write(DeviceId, EmptyCluster, sizeof(EmptyCluster), &Count);
			if (ARC_SUCCESS(Status) && Count != sizeof(EmptyCluster)) Status = _EIO;
			if (ARC_FAIL(Status)) break;
			EmptyCluster[0] = 0;

			// Now we need to loop until we hit BackupMftCluster.
			ULONG BitmapCurrentCluster = (sizeof(EmptyCluster) * 8);
			ULONG Offset = ((ULONG)BackupMftCluster) - BitmapCurrentCluster;
			while (Offset > (sizeof(EmptyCluster) * 8)) {

				Status = Vectors->Write(DeviceId, EmptyCluster, sizeof(EmptyCluster), &Count);
				if (ARC_SUCCESS(Status) && Count != sizeof(EmptyCluster)) Status = _EIO;
				if (ARC_FAIL(Status)) break;

				BitmapCurrentCluster += (sizeof(EmptyCluster) * 8);
				Offset = ((ULONG)BackupMftCluster) - BitmapCurrentCluster;
			}

			if (ARC_FAIL(Status)) break;

			// At some point in the following cluster, is the BackupMftCluster.
			// Calculate the total used clusters.
			ULONG UsedClusters = 1 + 1024 + 9 + 1 + BitmapCountClusters + 32;

			// Find the bit offset inside EmptyCluster to start setting bits.
			ULONG ByteOffset = Offset / 8;
			ULONG BitOffset = Offset & 7;

			// Start setting bits.
			while (UsedClusters != 0) {
				while (UsedClusters != 0 && ByteOffset < sizeof(EmptyCluster)) {
					EmptyCluster[ByteOffset] |= (1 << BitOffset);

					BitOffset++;
					if (BitOffset == 8) {
						BitOffset = 0;
						ByteOffset++;
					}
					UsedClusters--;
				}
				// Set as many bits as possible in this loop.
				// Write this cluster to disk.
				Status = Vectors->Write(DeviceId, EmptyCluster, sizeof(EmptyCluster), &Count);
				if (ARC_SUCCESS(Status) && Count != sizeof(EmptyCluster)) Status = _EIO;
				if (ARC_FAIL(Status)) break;
				// And set back to zero.
				memset(EmptyCluster, 0, sizeof(EmptyCluster));
				BitmapCurrentCluster += (sizeof(EmptyCluster) * 8);
				ByteOffset = 0;
				BitOffset = 0;
			}

			if (ARC_FAIL(Status)) break;

			// Written out the used clusters that have been used halfway through the disk.
			// Now loop until we hit PartitionSizeInClusters.
			Offset = ((ULONG)PartitionSizeInClusters) - BitmapCurrentCluster;
			while (Offset > (sizeof(EmptyCluster) * 8)) {

				Status = Vectors->Write(DeviceId, EmptyCluster, sizeof(EmptyCluster), &Count);
				if (ARC_SUCCESS(Status) && Count != sizeof(EmptyCluster)) Status = _EIO;
				if (ARC_FAIL(Status)) break;

				BitmapCurrentCluster += (sizeof(EmptyCluster) * 8);
				Offset = ((ULONG)PartitionSizeInClusters) - BitmapCurrentCluster;
			}

			if (ARC_FAIL(Status)) break;
			// Reached the final cluster.
			// Find the bit offset inside EmptyCluster to start setting bits.
			ByteOffset = Offset / 8;
			BitOffset = Offset & 7;

			// Every bit starting from this offset needs to be set.
			if (BitOffset != 0) {
				while (BitOffset < 8) {
					EmptyCluster[ByteOffset] |= (1 << BitOffset);
					BitOffset++;
				}
				ByteOffset++;
			}
			// And set the remainder of the bits in the bitmap.
			memset(&EmptyCluster[ByteOffset], 0xFF, sizeof(EmptyCluster) - ByteOffset);
			// And write out the final cluster.
			Status = Vectors->Write(DeviceId, EmptyCluster, sizeof(EmptyCluster), &Count);
			if (ARC_SUCCESS(Status) && Count != sizeof(EmptyCluster)) Status = _EIO;
			if (ARC_FAIL(Status)) break;
			// And set back to zero.
			memset(EmptyCluster, 0, sizeof(EmptyCluster));
		}

		// Write the uppercase table.
		Status = RppWriteUpCaseTable(DeviceId, Vectors);
		if (ARC_FAIL(Status)) break;

		// Seek to the final sector of this partition.
		SectorOffset.QuadPart = SectorOffset64;
		SectorOffset.QuadPart += ((int64_t)SizeMb * 0x100000) - REPART_SECTOR_SIZE;
		Status = Vectors->Seek(DeviceId, &SectorOffset, SeekAbsolute);
		if (ARC_FAIL(Status)) break;

		// Write the backup boot sector there.
		Status = Vectors->Write(DeviceId, BootSector, sizeof(BootSector), &Count);
		if (ARC_SUCCESS(Status) && Count != sizeof(BootSector)) Status = _EIO;
		if (ARC_FAIL(Status)) break;

		// All done!
	} while (false);

	free(pMft);
	return Status;
}

static ULONG RepartGetFileSize(PVENDOR_VECTOR_TABLE Api, ULONG FileId) {
	FILE_INFORMATION Information;
	ULONG Length = 0;
	if (ARC_SUCCESS(Api->GetFileInformationRoutine(FileId, &Information))) {
		if (Information.EndingAddress.HighPart == 0) {
			return Information.EndingAddress.LowPart;
		}
	}

	Api->CloseRoutine(FileId);
	return Length;
}

static PUCHAR s_RepartFilesBuffer = NULL;
static ULONG s_BootImgSize = 0;
static ULONG s_PtdrSize = 0;
static ULONG s_WikiSize = 0;


void ArcFsInitRepart(PVOID Buffer, ULONG BootImgSize, ULONG PtdrSize, ULONG WikiSize) {
	s_RepartFilesBuffer = Buffer;
	s_BootImgSize = BootImgSize;
	s_PtdrSize = PtdrSize;
	s_WikiSize = WikiSize;
}


/// <summary>
/// Check if the files required to repartition a disk were loaded by the stage1 loader.
/// </summary>
/// <returns>ARC status code.</returns>
ARC_STATUS ArcFsCheckPayloads(bool Hybrid, bool Drivers) {
	if (!Drivers && !Hybrid) return _ESUCCESS;
	if (!s_RepartFilesBuffer || s_BootImgSize > REPART_BOOTIMG_SIZE ||
		(Hybrid && s_BootImgSize != REPART_BOOTIMG_SIZE) ||
		!s_PtdrSize || s_PtdrSize > REPART_DRIVER_MAX ||
		!s_WikiSize || s_WikiSize > REPART_DRIVER_MAX) return _EFAULT;
	return _ESUCCESS;
}

ARC_STATUS ArcFsRepartFilesOnDisk(void) {
	return ArcFsCheckPayloads(true, true);
}

static void SetEntry(PAPM_SECTOR Entry, const char* Name, const char* Type, ULONG Status) {
	strncpy(Entry->Name, Name, sizeof(Entry->Name));
	strncpy(Entry->Type, Type, sizeof(Entry->Type));
	Entry->Status = Status;
}

// Keep offsets in sectors until the device boundary, including both HFS headers.
static ARC_STATUS WriteAt(ULONG Id, PDEVICE_VECTORS Vectors, uint64_t Sector, PVOID Data, ULONG Bytes) {
	if (Sector > UINT32_MAX) return _E2BIG;
	LARGE_INTEGER Offset = INT64_TO_LARGE_INTEGER(Sector * REPART_SECTOR_SIZE);
	ULONG Done = 0;
	ARC_STATUS Status = Vectors->Seek(Id, &Offset, SeekAbsolute);
	if (ARC_SUCCESS(Status)) Status = Vectors->Write(Id, Data, Bytes, &Done);
	if (ARC_SUCCESS(Status) && Done != Bytes) Status = _EIO;
	if (ARC_FAIL(Status)) printf("Write failed at sector %u (%u of %u bytes)\r\n", (ULONG)Sector, Done, Bytes);
	return Status;
}

enum { FAT_BYTES = 0x14200 };
static void InitFat(PUCHAR Fat) {
	static const UCHAR s_Bpb32M[] = {
		  0xEB, 0xFE, 0x90, 0x4D, 0x53, 0x44, 0x4F, 0x53, 0x35, 0x2E,
		  0x30, 0x00, 0x02, 0x04, 0x01, 0x00, 0x02, 0x00, 0x02, 0x00,
		  0x00, 0xF8, 0x40, 0x00, 0x20, 0x00, 0x40, 0x00, 0x00, 0x00,
		  0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x80, 0x00, 0x29, 0x15,
		  0x45, 0x14, 0x2B, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20,
		  0x20, 0x20, 0x20, 0x20, 0x46, 0x41, 0x54, 0x31, 0x36, 0x20,
		  0x20, 0x20
	};
	static const UCHAR s_FatEmpty[] = { 0xF8, 0xFF, 0xFF, 0xFF };
	memset(Fat, 0, FAT_BYTES);
	memcpy(Fat, s_Bpb32M, sizeof(s_Bpb32M));
	Fat[510] = 0x55;
	Fat[511] = 0xAA;
	memcpy(Fat + 0x200, s_FatEmpty, sizeof(s_FatEmpty));
	memcpy(Fat + 0x8200, s_FatEmpty, sizeof(s_FatEmpty));
}

// Both maps use the packed ARC_BE / ARC_LE records above. Every user
// partition is at least 1 MiB minus four sectors, so its two HFS header
// locations are distinct and in bounds.
static ARC_STATUS WriteLayout(ULONG Id, PDEVICE_VECTORS Vectors, const ARC_DISK_PLAN* Plan,
	ULONG Capacity, ULONG NtMib, const ARCPART_VOLUME* Volumes, ULONG Count, const char* Path,
	PAPM_SECTOR Apm, PUCHAR Fat, PUCHAR Wiki, bool* DataWritten, bool PublishLast, bool Preserve) {
	const ARCPLAN_RANGE* A = Plan->Apm;
	ULONG Driver = Plan->FirstDriver;
	MBR_SECTOR Header = { 0 };
	Header.ApmDdt.Signature = DDT_VALID_SIGNATURE;
	Header.ApmDdt.SectorSize = REPART_SECTOR_SIZE;
	Header.ApmDdt.SectorCount = Capacity;
	for (ULONG i = 0; i < Plan->Count; i++) {
		if (Preserve && i >= Plan->FirstUser) {
			if (Apm[i].Signature == APM_VALID_SIGNATURE) {
				Apm[i].ApmTableSectors = Plan->Count;
				continue;
			}
			SetEntry(&Apm[i], "Extra", "Apple_Free", 0);
		}
		ApmpInit(&Apm[i], Plan->Count, A[i].Start, A[i].Count);
	}
	SetEntry(&Apm[0], "Apple", "Apple_partition_map", 3);
	for (ULONG i = 0; i < Count; i++) {
		const char* Type = ArcPartType(Volumes[i].Kind);
		SetEntry(&Apm[Plan->FirstUser + i], Volumes[i].Name, Type,
			strcmp(Type, "Apple_HFS") == 0 ? 0x40000033 : 0x33);
	}
	if (!Preserve && Plan->FirstUser + Count < Plan->Count)
		SetEntry(&Apm[Plan->Count - 1], "Extra", "Apple_Free", 0);

	PUCHAR Images[2] = { NULL, NULL };
	ULONG Lengths[] = { s_PtdrSize, s_WikiSize };
	if (Driver) {
		Images[0] = s_RepartFilesBuffer + s_BootImgSize;
		Images[1] = Images[0] + s_PtdrSize;
		if (NtMib) {
			// Ignore the visible MBR signature on hybrids. Keep the loaded
			// image pristine for subsequent plain APM installs.
			static const UCHAR Pattern[] = { 0x01, 0xFE, 0x0C };
			memcpy(Wiki, Images[1], s_WikiSize);
			Images[1] = Wiki;
			PUCHAR Patch = mem_mem(Wiki, Pattern, s_WikiSize, sizeof(Pattern));
			if (Patch) Patch[0] = Patch[1] = 0;
		}
		Header.ApmDdt.DriverCount = 2;
		for (ULONG i = 0; i < 2; i++) {
			// Classic ATA checks the checksum over LengthBoot bytes but
			// loads the rounded sector count from the descriptor.
			PAPM_SECTOR Entry = &Apm[Driver + i];
			SetEntry(Entry, "Macintosh", "Apple_Driver_ATA", i ? 0x37F : 0x77F);
			memcpy(Entry->BootCodeArchitecture, "68000", 5);
			memcpy(Entry->UnusedData, i ? "wiki" : "ptDR", 4);
			Entry->LengthBoot = Lengths[i];
			Entry->BootCodeChecksum = ApmpDriverChecksum(Images[i], Lengths[i]);
			Header.ApmDdt.Drivers[i].SectorStart = Entry->SectorStart;
			Header.ApmDdt.Drivers[i].SectorCount = (Lengths[i] + 511) / 512;
			Header.ApmDdt.Drivers[i].OsType = i ? 0xF8FF : 0x0701;
		}
		SetEntry(&Apm[Driver + 2], "Patch Partition", "Apple_Patches", 1);
	}

	bool Ntfs = NtMib > 2048;
	if (NtMib) {
		SetEntry(&Apm[1], "Extra", "CD_partition_scheme", 0);
		SetEntry(&Apm[5], "Windows NT", "Apple_HFS", 0x40000033);
		SetEntry(&Apm[6], "Extra", "CD_partition_scheme", 0);
		SetEntry(&Apm[7], "ARC System Partition", "DOS_FAT_16", 0x40000033);
		PTIME_FIELDS Time = ARC_VENDOR_VECTORS()->GetTimeRoutine();
		Header.Signature = Crc32(Time, sizeof(*Time));
		if (!Header.Signature) Header.Signature = UINT32_MAX;
		Header.ValidMbr = MBR_VALID_SIGNATURE;
		UCHAR Types[] = { 0x41, Ntfs ? 0x07 : 0x06, 0x06, 0xEE };
		for (ULONG i = 0; i < 4; i++) {
			Header.Partitions[i].Type = Types[i];
			Header.Partitions[i].SectorStart = Plan->Mbr[i].Start;
			Header.Partitions[i].SectorCount = Plan->Mbr[i].Count;
		}
		Header.Partitions[3].Active = 0x7F;
		InitFat(Fat);
	}

	printf("Writing partition tables...\r\n");
	*DataWritten = true;
	ARC_STATUS Status;
	if (!PublishLast) {
		Status = WriteAt(Id, Vectors, 0, &Header, sizeof(Header));
		if (ARC_FAIL(Status)) return Status;
		Status = WriteAt(Id, Vectors, 1, Apm, sizeof(*Apm) * ARCPLAN_MAX_ENTRIES);
		if (ARC_FAIL(Status)) return Status;
	}
	if (NtMib) {
		MBR_SECTOR Backup = Header;
		memset(Backup.MbrCode, 0, sizeof(Backup.MbrCode));
		Status = WriteAt(Id, Vectors, A[1].Start, &Backup, sizeof(Backup));
		if (ARC_FAIL(Status)) return Status;
	}
	UCHAR Zero[REPART_SECTOR_SIZE] = { 0 };
	if (Driver) {
		for (ULONG i = 0; i < 2; i++) {
			Status = WriteAt(Id, Vectors, A[Driver + i].Start, Images[i], Lengths[i]);
			if (ARC_FAIL(Status)) return Status;
		}
		Status = WriteAt(Id, Vectors, A[Driver + 2].Start, Zero, sizeof(Zero));
		if (ARC_FAIL(Status)) return Status;
	}
	if (NtMib) {
		Status = WriteAt(Id, Vectors, A[5].Start, s_RepartFilesBuffer, s_BootImgSize);
		if (ARC_FAIL(Status)) return Status;
		// The legacy menu sets SYSTEMPARTITION itself after closing the disk.
		UCHAR Env[ARC_ENV_VARS_SIZE] = { 0 };
		if (Path) snprintf((char*)Env, sizeof(Env), "SYSTEMPARTITION=%spartition(3)", Path);
		Status = WriteAt(Id, Vectors, A[6].Start, Env, sizeof(Env));
		if (ARC_FAIL(Status)) return Status;
		Status = WriteAt(Id, Vectors, A[7].Start, Fat, FAT_BYTES);
		if (ARC_FAIL(Status)) return Status;
		if (Ntfs) {
			printf("Formatting NTFS...\r\n");
			Status = RpFormatNtfs(Id, Vectors, Plan->Mbr[1].Start, NtMib, Header.Signature);
		} else Status = WriteAt(Id, Vectors, Plan->Mbr[1].Start, Zero, sizeof(Zero));
		if (ARC_FAIL(Status)) return Status;
	}

#ifdef ARCPART_QEMU_TEST
	printf("Before HFS cleanup. Press a key.\r\n");
	IOSKBD_ReadChar();
	ULONG Writes = 0;
#endif
	for (ULONG i = 0; i < Count; i++) {
		if (Volumes[i].Kind != ArcPartHfs && Volumes[i].Kind != ArcPartMacOs9) continue;
		const ARCPLAN_RANGE* R = &A[Plan->FirstUser + i];
		Status = WriteAt(Id, Vectors, R->Start + 2, Zero, sizeof(Zero));
		if (ARC_FAIL(Status)) return Status;
		Status = WriteAt(Id, Vectors, R->Start + R->Count - 2, Zero, sizeof(Zero));
		if (ARC_FAIL(Status)) return Status;
#ifdef ARCPART_QEMU_TEST
		Writes += 2;
#endif
	}
#ifdef ARCPART_QEMU_TEST
	printf("HFS cleanup OK, %u writes. Press a key.\r\n", Writes);
	IOSKBD_ReadChar();
#endif
	// Keep blank disks undiscoverable during formatting. ARC's boot-time
	// MBR repair recognizes APM entry 2, so publish the APM last.
	if (PublishLast) {
		if (!ArcDiskFlush(Id)) return _EIO;
		Status = WriteAt(Id, Vectors, 0, &Header, sizeof(Header));
		if (ARC_FAIL(Status)) return Status;
		return WriteAt(Id, Vectors, 1, Apm, sizeof(*Apm) * ARCPLAN_MAX_ENTRIES);
	}
	return _ESUCCESS;
}

static ARC_STATUS ApplyLayout(ULONG Id, ULONG NtMib, const ARCPART_VOLUME* Volumes, ULONG Count,
	const ARCPART_REQUEST* Review, bool* DataWritten, PARC_WRITE_ROUTINE_INTERNAL Write) {
	*DataWritten = false;
	PARC_FILE_TABLE Device = ArcIoGetFile(Id);
	ULONG SectorSize;
	FILE_INFORMATION Info;
	if (!Device || Device->DeviceId != FILE_IS_RAW_DEVICE || !Device->GetSectorSize ||
		ARC_FAIL(Device->GetSectorSize(Id, &SectorSize)) || SectorSize != REPART_SECTOR_SIZE ||
		ARC_FAIL(Device->DeviceEntryTable->GetFileInformation(Id, &Info)) ||
		Info.EndingAddress.QuadPart % REPART_SECTOR_SIZE) return _EBADF;
	uint64_t Capacity = Info.EndingAddress.QuadPart / REPART_SECTOR_SIZE;
	ARC_DISK_PLAN Plan;
	bool Preserve = Review && Review->PreserveMac;
	if (Review && Capacity != Review->CapacitySectors) return _EINVAL;
	PAPM_SECTOR Apm = malloc(sizeof(*Apm) * ARCPLAN_MAX_ENTRIES);
	if (!Apm) return _ENOMEM;
	memset(Apm, 0, sizeof(*Apm) * ARCPLAN_MAX_ENTRIES);
	DEVICE_VECTORS Vectors = *Device->DeviceEntryTable;
	ARC_STATUS Status = _EINVAL;
	PUCHAR Fat = NULL;
	if (Preserve) {
		// Take the raw records from the same fingerprinted read as the plan.
		ULONG Bytes = 65 * REPART_SECTOR_SIZE, Done = 0;
		PUCHAR Head = malloc(Bytes);
		if (!Head) { Status = _ENOMEM; goto Cleanup; }
		LARGE_INTEGER Zero = INT32_TO_LARGE_INTEGER(0);
		bool Valid = ARC_SUCCESS(Vectors.Seek(Id, &Zero, SeekAbsolute)) &&
			ARC_SUCCESS(Vectors.Read(Id, Head, Bytes, &Done)) && Done == Bytes &&
			Crc32(Head, Bytes) == Review->Fingerprint && ArcFsPlanPreserve(Head, Review, &Plan, (PVOID)Apm);
		free(Head);
		if (!Valid) goto Cleanup;
	} else if (!ArcPlanBuild(Capacity, NtMib, Volumes, Count, &Plan)) goto Cleanup;
	if (Review && (Review->RangeCount != Plan.Count ||
		memcmp(Review->Ranges, Plan.Apm, Plan.Count * sizeof(ARCPLAN_RANGE)))) goto Cleanup;
	Status = ArcFsCheckPayloads(NtMib != 0, Plan.FirstDriver != 0);
	if (ARC_FAIL(Status)) goto Cleanup;
	if (NtMib) {
		Fat = malloc(FAT_BYTES + s_WikiSize);
		if (!Fat) { Status = _ENOMEM; goto Cleanup; }
	}
	if (Write) Vectors.Write = Write;
	Status = WriteLayout(Id, &Vectors, &Plan, Capacity, NtMib, Volumes,
		Count, Review ? Review->Path : NULL, Apm, Fat, Fat ? Fat + FAT_BYTES : NULL, DataWritten, Write != NULL, Preserve);
Cleanup:
	if (Fat) free(Fat);
	free(Apm);
	return Status;
}

ARC_STATUS ArcFsApplyLayout(ULONG Id, const ARCPART_REQUEST* Req, bool* DataWritten,
	PARC_WRITE_ROUTINE_INTERNAL Write) {
	return ApplyLayout(Id, Req->NtMib, Req->Volumes, Req->VolumeCount, Req, DataWritten, Write);
}

ARC_STATUS ArcFsRepartitionDisk(ULONG Id, ULONG NtMib, PULONG Sizes, ULONG Count, bool* DataWritten) {
	if (!DataWritten) return _EINVAL;
	*DataWritten = false;
	if (!NtMib || (Count && !Sizes) || Count > ARCPLAN_MAX_MAC) return _EINVAL;
	static ARCPART_VOLUME Volumes[ARCPLAN_MAX_MAC];
	for (ULONG i = 0; i < Count; i++) {
		snprintf(Volumes[i].Name, sizeof(Volumes[i].Name), "Mac Partition %02u", i);
		Volumes[i].Mib = Sizes[i];
		Volumes[i].Kind = ArcPartHfs;
	}
	return ApplyLayout(Id, NtMib, Volumes, Count, NULL, DataWritten, NULL);
}

/// <summary>
/// Updates the boot partition to the ARC firmware version located on the boot media.
/// </summary>
/// <param name="DeviceId">Device ID</param>
/// <returns>ARC status code</returns>
ARC_STATUS ArcFsUpdateBootPartition(ULONG DeviceId) {
	if (ARC_FAIL(ArcFsRepartFilesOnDisk())) return _EFAULT;
	// Get the device.
	PARC_FILE_TABLE Device = ArcIoGetFile(DeviceId);
	if (Device == NULL) return _EBADF;
	// Can't be a file.
	if (Device->DeviceId != FILE_IS_RAW_DEVICE) return _EBADF;
	// Sector size must be 512 bytes. atapi.sys expects this anyway!
	if (Device->GetSectorSize == NULL) return _EBADF;
	ULONG SectorSize;
	if (ARC_FAIL(Device->GetSectorSize(DeviceId, &SectorSize))) return _EBADF;
	if (SectorSize != REPART_SECTOR_SIZE) return _EBADF;
	PDEVICE_VECTORS Vectors = Device->DeviceEntryTable;

	// Ensure APM partition 6 is our boot partition.
	APM_SECTOR ApmEntry;
	ULONG Count = 0;
	LARGE_INTEGER Offset = INT32_TO_LARGE_INTEGER(6 * REPART_SECTOR_SIZE);
	ARC_STATUS Status = Vectors->Seek(DeviceId, &Offset, SeekAbsolute);
	if (ARC_FAIL(Status)) return Status;
	Status = Vectors->Read(DeviceId, &ApmEntry, sizeof(ApmEntry), &Count);
	if (ARC_SUCCESS(Status) && Count != sizeof(ApmEntry)) Status = _EIO;
	if (ARC_FAIL(Status)) return Status;
	if (ApmEntry.Signature != APM_VALID_SIGNATURE) return _EBADF;
	if (ApmEntry.ApmTableSectors < 7) return _EBADF;
	if (ApmEntry.ApmTableSectors > 63) return _EBADF;
	if (ApmEntry.SectorStart != REPART_APM_PART6_START) return _EBADF;
	if (ApmEntry.SectorCount != REPART_APM_PART6_SIZE) return _EBADF;
	if (strcmp(ApmEntry.Type, "Apple_HFS") != 0 && strcmp(ApmEntry.Type, "Apple_Boot") != 0) return _EBADF;

	// APM partition entry looks ok

	PVENDOR_VECTOR_TABLE Api = ARC_VENDOR_VECTORS();

	do {
		printf("Writing boot partition...\r\n");
		// Seek to correct location
		Offset = INT32_TO_LARGE_INTEGER(REPART_APM_PART6_START * REPART_SECTOR_SIZE);
		Status = Vectors->Seek(DeviceId, &Offset, SeekAbsolute);
		if (ARC_FAIL(Status)) {
			printf("Could not write boot partition\r\n");
			break;
		}
		// Everything has been read into place, write to disk.
		Count = 0;
		Status = Vectors->Write(DeviceId, s_RepartFilesBuffer, s_BootImgSize, &Count);
		if (ARC_FAIL(Status) || Count != s_BootImgSize) {
			printf("Could not write boot partition\r\n");
			if (ARC_SUCCESS(Status)) Status = _EIO;
			break;
		}
		printf("Successfully updated ARC firmware boot partition.\r\n");
	} while (false);

	return Status;
}

static void MbrpCopyTables(PMBR_SECTOR Destination, PMBR_SECTOR Source) {
	memcpy(
		&Destination->MbrCode[sizeof(Destination->MbrCode)],
		&Source->MbrCode[sizeof(Source->MbrCode)],
		sizeof(*Destination) - sizeof(Destination->MbrCode)
	);
}

/// <summary>
/// Corrupt the MBR signature on the boot disk, so OS9 can boot and OSX install can work. Booting back into ARC firmware will fix this.
/// </summary>
/// <param name="DeviceId">Device ID</param>
/// <returns>ARC status code</returns>
ARC_STATUS ArcFsCorruptMbr(ULONG DeviceId) {
	// Get the device.
	PARC_FILE_TABLE Device = ArcIoGetFile(DeviceId);
	if (Device == NULL) return _EBADF;
	// Can't be a file.
	if (Device->DeviceId != FILE_IS_RAW_DEVICE) return _EBADF;
	PDEVICE_VECTORS Vectors = Device->DeviceEntryTable;

	ARC_STATUS Status = _ESUCCESS;

	// double check some things first
	{
		// Sector size must match.
		if (Device->GetSectorSize == NULL) return _EBADF;
		ULONG SectorSize;
		Status = Device->GetSectorSize(DeviceId, &SectorSize);
		if (ARC_FAIL(Status)) return Status;
		if (SectorSize != REPART_SECTOR_SIZE) return _EBADF;

		// Ensure backup-MBR partition is valid.
		APM_SECTOR ApmEntry;
		ULONG Count = 0;
		LARGE_INTEGER Offset = INT32_TO_LARGE_INTEGER(2 * REPART_SECTOR_SIZE);
		ARC_STATUS Status = Vectors->Seek(DeviceId, &Offset, SeekAbsolute);
		if (ARC_FAIL(Status)) return Status;
		Status = Vectors->Read(DeviceId, &ApmEntry, sizeof(ApmEntry), &Count);
		if (ARC_SUCCESS(Status) && Count != sizeof(ApmEntry)) Status = _EIO;
		if (ARC_FAIL(Status)) return Status;
		if (ApmEntry.Signature != APM_VALID_SIGNATURE) return _EBADF;
		if (ApmEntry.ApmTableSectors < 7) return _EBADF;
		if (ApmEntry.ApmTableSectors > 63) return _EBADF;
		if (ApmEntry.SectorStart != REPART_APM_PART2_START) return _EBADF;
		if (ApmEntry.SectorCount != REPART_APM_PART2_SIZE) return _EBADF;
		if (strcmp(ApmEntry.Type, "CD_partition_scheme") != 0) return _EBADF;
	}

	MBR_SECTOR MbrPrimary;
	ULONG Count;
	do {
		LARGE_INTEGER Position;
		Position.QuadPart = 0;
		// Try to read the MBR.
		Status = Vectors->Seek(DeviceId, &Position, SeekAbsolute);
		if (ARC_FAIL(Status)) break;
		Status = Vectors->Read(DeviceId, &MbrPrimary, sizeof(MbrPrimary), &Count);
		if (ARC_SUCCESS(Status) && Count != sizeof(MbrPrimary)) Status = _EIO;
		if (ARC_FAIL(Status)) break;

		// If neither MBR is valid, then it's fine lol
		if (
			(MbrPrimary.ValidMbr != MBR_VALID_SIGNATURE) ||
			(MbrPrimary.Signature == 0)
		) {
			break;
		}

		// Corrupt the MBR signature now
		MbrPrimary.ValidMbr = 0x5555;

		// And write it back to disk
		Position.QuadPart = 0;
		Status = Vectors->Seek(DeviceId, &Position, SeekAbsolute);
		if (ARC_FAIL(Status)) break;

		Count = 0;
		Status = Vectors->Write(DeviceId, &MbrPrimary, sizeof(MbrPrimary), &Count);
		if (ARC_SUCCESS(Status) && Count != sizeof(MbrPrimary)) Status = _EIO;
	} while (false);

	return Status;
}

/// <summary>
/// Ensures the primary and backup MBRs match in the boot disk. If primary MBR is invalid, write backup MBR to primary MBR, otherwise copy primary MBR to backup MBR if needed.
/// </summary>
/// <param name="DeviceId">Device ID</param>
/// <returns>ARC status code</returns>
ARC_STATUS ArcFsRestoreMbr(ULONG DeviceId) {
	// Get the device.
	PARC_FILE_TABLE Device = ArcIoGetFile(DeviceId);
	if (Device == NULL) return _EBADF;
	// Can't be a file.
	if (Device->DeviceId != FILE_IS_RAW_DEVICE) return _EBADF;
	PDEVICE_VECTORS Vectors = Device->DeviceEntryTable;

	ARC_STATUS Status = _ESUCCESS;

	// double check some things first
	{
		// Sector size must match.
		if (Device->GetSectorSize == NULL) return _EBADF;
		ULONG SectorSize;
		Status = Device->GetSectorSize(DeviceId, &SectorSize);
		if (ARC_FAIL(Status)) return Status;
		if (SectorSize != REPART_SECTOR_SIZE) return _EBADF;

		// Ensure backup-MBR partition is valid.
		APM_SECTOR ApmEntry;
		ULONG Count = 0;
		LARGE_INTEGER Offset = INT32_TO_LARGE_INTEGER(2 * REPART_SECTOR_SIZE);
		ARC_STATUS Status = Vectors->Seek(DeviceId, &Offset, SeekAbsolute);
		if (ARC_FAIL(Status)) return Status;
		Status = Vectors->Read(DeviceId, &ApmEntry, sizeof(ApmEntry), &Count);
		if (ARC_SUCCESS(Status) && Count != sizeof(ApmEntry)) Status = _EIO;
		if (ARC_FAIL(Status)) return Status;
		if (ApmEntry.Signature != APM_VALID_SIGNATURE) return _EBADF;
		if (ApmEntry.ApmTableSectors < 7) return _EBADF;
		if (ApmEntry.ApmTableSectors > 63) return _EBADF;
		if (ApmEntry.SectorStart != REPART_APM_PART2_START) return _EBADF;
		if (ApmEntry.SectorCount != REPART_APM_PART2_SIZE) return _EBADF;
		if (strcmp(ApmEntry.Type, "CD_partition_scheme") != 0) return _EBADF;
	}

	MBR_SECTOR MbrPrimary, MbrBackup;
	ULONG Count;
	do {
		LARGE_INTEGER Position;
		Position.QuadPart = 0;
		// Try to read both MBRs:
		Status = Vectors->Seek(DeviceId, &Position, SeekAbsolute);
		if (ARC_FAIL(Status)) break;
		Status = Vectors->Read(DeviceId, &MbrPrimary, sizeof(MbrPrimary), &Count);
		if (ARC_SUCCESS(Status) && Count != sizeof(MbrPrimary)) Status = _EIO;
		if (ARC_FAIL(Status)) break;

		Position.QuadPart = REPART_APM_PART2_START * REPART_SECTOR_SIZE;
		Status = Vectors->Seek(DeviceId, &Position, SeekAbsolute);
		if (ARC_FAIL(Status)) break;
		Count = 0;
		Status = Vectors->Read(DeviceId, &MbrBackup, sizeof(MbrBackup), &Count);
		if (ARC_SUCCESS(Status) && Count != sizeof(MbrBackup)) Status = _EIO;
		if (ARC_FAIL(Status)) break;

		// If neither MBR is valid, then nothing can be done
		if (
			(MbrPrimary.ValidMbr != MBR_VALID_SIGNATURE && MbrBackup.ValidMbr != MBR_VALID_SIGNATURE) ||
			(MbrPrimary.Signature == 0 && MbrBackup.Signature == 0)
		) {
			Status = _EBADF;
			break;
		}


		// If MBRs both match then everything is fine
		if (
			memcmp(
				&MbrPrimary.MbrCode[sizeof(MbrPrimary.MbrCode)],
				&MbrBackup.MbrCode[sizeof(MbrBackup.MbrCode)],
				sizeof(MbrPrimary) - sizeof(MbrPrimary.MbrCode)
			) == 0
		) {
			break;
		}


		// MBRs do not match.
		// If primary is invalid, copy from backup
		if (MbrPrimary.ValidMbr != MBR_VALID_SIGNATURE || MbrPrimary.Signature == 0) {
			MbrpCopyTables(&MbrPrimary, &MbrBackup);

			Position.QuadPart = 0;
			Status = Vectors->Seek(DeviceId, &Position, SeekAbsolute);
			if (ARC_FAIL(Status)) break;

			Count = 0;
			Status = Vectors->Write(DeviceId, &MbrPrimary, sizeof(MbrPrimary), &Count);
			if (ARC_SUCCESS(Status) && Count != sizeof(MbrPrimary)) Status = _EIO;
			break;
		}


		// Either backup is invalid, or both are valid.
		// Assume that primary got modified (by NT), and copy it to backup.
		// Don't assume anything about the backup sector. Write it out from scratch using the primary MBR.

		memset(MbrBackup.MbrCode, 0, sizeof(MbrBackup.MbrCode));
		//memcpy(&MbrBackup.MbrCode[1], "CD001", sizeof("CD001") - 1);
		MbrpCopyTables(&MbrBackup, &MbrPrimary);

		Position.QuadPart = REPART_APM_PART2_START * REPART_SECTOR_SIZE;
		Status = Vectors->Seek(DeviceId, &Position, SeekAbsolute);
		if (ARC_FAIL(Status)) break;
		Status = Vectors->Write(DeviceId, &MbrBackup, sizeof(MbrBackup), &Count);
		if (ARC_SUCCESS(Status) && Count != sizeof(MbrBackup)) Status = _EIO;
	} while (false);

	return Status;
}

// Implement wrappers around libfat/libiso9660.

typedef enum {
	FS_UNKNOWN,
	FS_ISO9660,
	FS_FAT
} FS_TYPE;

enum {
	ISO9660_SECTOR_SIZE = 2048,
	FAT_SECTOR_SIZE = 512
};

typedef struct _FS_METADATA {
	union {
		struct {
			l9660_fs Iso9660;
			ULONG DeviceId;
		};
		struct {
			FATFS Fat;
			ULONG SectorPresent;
			UCHAR Sector[FAT_SECTOR_SIZE];
			USHORT WritePosition;
			bool InWrite;
		};
	};
	FS_TYPE Type;
	ULONG SectorSize;
} FS_METADATA, *PFS_METADATA;
_Static_assert(FILE_TABLE_SIZE < 100);

static FS_METADATA s_Metadata[FILE_TABLE_SIZE] = { 0 };

//static ULONG s_CurrentDeviceId = FILE_IS_RAW_DEVICE;

DSTATUS disk_initialize(void) { return RES_OK; }

DRESULT disk_readp(ULONG DeviceId, BYTE* buff, DWORD sector, UINT offset, UINT count) {
	if (DeviceId >= FILE_TABLE_SIZE) return RES_PARERR;
	PFS_METADATA Meta = &s_Metadata[DeviceId];
	if (Meta->Type != FS_FAT) return RES_PARERR;
	// If a write transaction in progress, read will fail
	if (Meta->InWrite) return RES_ERROR;

	if (Meta->SectorPresent != sector) {
		PVENDOR_VECTOR_TABLE Api = ARC_VENDOR_VECTORS();
		// Seek to requested sector.
		int64_t Position64 = sector;
		Position64 *= FAT_SECTOR_SIZE;
		LARGE_INTEGER Position = Int64ToLargeInteger(Position64);

		ARC_STATUS Status = Api->SeekRoutine(DeviceId, &Position, SeekAbsolute);
		if (ARC_FAIL(Status)) {
			//printf("FAT: could not seek to sector %08x\n", sector);
			return RES_ERROR;
		}

		// Read to buffer.
		ULONG Length = sizeof(Meta->Sector);

		U32LE Count;
		Status = Api->ReadRoutine(DeviceId, Meta->Sector, Length, &Count);
		if (ARC_FAIL(Status)) {
			//printf("FAT: could not read sector %08x\n", sector);
			return RES_ERROR;
		}

		if (Count.v != sizeof(Meta->Sector)) return RES_ERROR;
		Meta->SectorPresent = sector;
	}

	memcpy(buff, &Meta->Sector[offset], count);
	return RES_OK;
}

DRESULT disk_writep(ULONG DeviceId, const BYTE* buff, DWORD sc) {
	if (DeviceId >= FILE_TABLE_SIZE) return RES_PARERR;
	PFS_METADATA Meta = &s_Metadata[DeviceId];
	if (Meta->Type != FS_FAT) return RES_PARERR;

	if (buff == NULL) {
		if (!Meta->InWrite) {
			// Start a write to sector sc
			memset(Meta->Sector, 0, sizeof(Meta->Sector));
			Meta->SectorPresent = sc;
			Meta->InWrite = true;
			Meta->WritePosition = 0;
			return RES_OK;
		}

		if (sc == 0) return RES_PARERR; // sc must be 0 to finish write
		// Finish write, actually perform the write here:

		// Seek to requested sector.
		PVENDOR_VECTOR_TABLE Api = ARC_VENDOR_VECTORS();
		int64_t Position64 = Meta->SectorPresent;
		Position64 *= FAT_SECTOR_SIZE;

		LARGE_INTEGER Position = Int64ToLargeInteger(Position64);

		// Ensure any future reads will succeed
		Meta->SectorPresent = 0xffffffff;
		Meta->InWrite = false;

		ARC_STATUS Status = Api->SeekRoutine(DeviceId, &Position, SeekAbsolute);
		if (ARC_FAIL(Status)) {
			return RES_ERROR;
		}

		// Write to sector.
		ULONG Length = sizeof(Meta->Sector);

		U32LE Count;
		Status = Api->WriteRoutine(DeviceId, Meta->Sector, Length, &Count);
		if (ARC_FAIL(Status)) {
			return RES_ERROR;
		}

		if (Count.v != sizeof(Meta->Sector)) return RES_ERROR;
		return RES_OK;
	}

	// Write data into buffer
	DWORD afterOff = sc + Meta->WritePosition;
	if (afterOff > FAT_SECTOR_SIZE) return RES_PARERR;

	memcpy(&Meta->Sector[Meta->WritePosition], buff, sc);
	Meta->WritePosition += sc;
	return RES_OK;
}

static ARC_STATUS IsoErrorToArc(l9660_status status) {
	switch (status) {
	case L9660_OK:
		return _ESUCCESS;
	case L9660_EBADFS:
		return _EBADF;
	case L9660_EIO:
		return _EIO;
	case L9660_ENOENT:
		return _ENOENT;
	case L9660_ENOTDIR:
		return _ENOTDIR;
	case L9660_ENOTFILE:
		return _EISDIR;
	default:
		return _EFAULT;
	}
}

static ARC_STATUS FatErrorToArc(FRESULT fr) {
	switch (fr) {
	case FR_OK:
		return _ESUCCESS;
	case FR_DISK_ERR:
		return _EIO;
	case FR_NOT_READY:
		return _ENXIO;
	case FR_NO_FILE:
		return _ENOENT;
	case FR_NOT_OPENED:
		return _EINVAL;
	case FR_NOT_ENABLED:
		return _ENXIO;
	case FR_NO_FILESYSTEM:
		return _EBADF;
	default:
		return _EFAULT;
	}
}

static bool FsMediumIsoReadSectors(l9660_fs* fs, void* buffer, ULONG sector) {
	PFS_METADATA Metadata = (PFS_METADATA)fs;
	if (Metadata->Type != FS_ISO9660) return false;
	
	PVENDOR_VECTOR_TABLE Api = ARC_VENDOR_VECTORS();
	// Seek to requested sector.
	int64_t Position64 = sector;
	Position64 *= ISO9660_SECTOR_SIZE;
	LARGE_INTEGER Position = Int64ToLargeInteger(Position64);

	ARC_STATUS Status = Api->SeekRoutine(Metadata->DeviceId, &Position, SeekAbsolute);
	if (ARC_FAIL(Status)) {
		printf("ISO: could not seek to sector %x\r\n", sector);
		return false;
	}

	// Read to buffer.
	ULONG Length = ISO9660_SECTOR_SIZE;

	U32LE Count;
	Status = Api->ReadRoutine(Metadata->DeviceId, buffer, Length, &Count);
	if (ARC_FAIL(Status)) {
		printf("ISO: could not read sector %x\r\n", sector);
		return false;
	}

	return Length == Count.v;
}

ARC_STATUS FsInitialiseForDevice(ULONG DeviceId) {
	if (DeviceId >= FILE_TABLE_SIZE) return _EBADF;
	PFS_METADATA FsMeta = &s_Metadata[DeviceId];

	// Obtain sector size for device.
	PARC_FILE_TABLE Device = ArcIoGetFile(DeviceId);
	if (Device == NULL) return _EBADF;
	if (Device->GetSectorSize == NULL) return _EBADF;
	ULONG SectorSize;
	ARC_STATUS Status = Device->GetSectorSize(DeviceId, &SectorSize);
	if (ARC_FAIL(Status)) return _EBADF;

	if (FsMeta->SectorSize == SectorSize) return _ESUCCESS;

	FsMeta->SectorSize = SectorSize;

	bool Mounted = false;
	if (SectorSize <= ISO9660_SECTOR_SIZE) {
		FsMeta->Type = FS_ISO9660;
		FsMeta->DeviceId = DeviceId;
		l9660_status IsoStatus = l9660_openfs(&FsMeta->Iso9660, FsMediumIsoReadSectors);
		Mounted = IsoStatus == L9660_OK;
	}
	if (!Mounted && SectorSize <= FAT_SECTOR_SIZE) {
		// ISO9660 mount failed, attempt FAT
		// Zero out everything used by the ISO9660 part
		memset(&FsMeta->Iso9660, 0, sizeof(FsMeta->Iso9660));
		FsMeta->DeviceId = 0;
		FsMeta->Type = FS_FAT;
		FsMeta->Fat.DeviceId = DeviceId;
		FsMeta->SectorPresent = 0xFFFFFFFF;
		Mounted = pf_mount(&FsMeta->Fat) == FR_OK;
	}

	if (!Mounted) {
		memset(FsMeta, 0, sizeof(*FsMeta));
		return _EBADF;
	}

	return _ESUCCESS;
}

ARC_STATUS FsUnmountForDevice(ULONG DeviceId) {
	if (DeviceId >= FILE_TABLE_SIZE) return _EBADF;
	PFS_METADATA FsMeta = &s_Metadata[DeviceId];
	if (FsMeta->SectorSize == 0) return _EBADF;

	memset(FsMeta, 0, sizeof(*FsMeta));
	return _ESUCCESS;
}



// Filesystem device functions.
static ARC_STATUS FsOpen(PCHAR OpenPath, OPEN_MODE OpenMode, PULONG FileId) {
	// Only allow to open existing files.
	switch (OpenMode) {
	case ArcCreateDirectory:
	case ArcOpenDirectory:
	case ArcCreateReadWrite:
	case ArcCreateWriteOnly:
	case ArcSupersedeWriteOnly:
	case ArcSupersedeReadWrite:
		return _EINVAL;
	default: break;
	}

	//printf("Open %s(%d) [%x]\n", OpenPath, OpenMode, *FileId);
	// Get the file table, we need the device ID.
	PARC_FILE_TABLE File = ArcIoGetFileForOpen(*FileId);
	if (File == NULL) return _EBADF;
	ULONG DeviceId = File->DeviceId;
	PARC_FILE_TABLE Device = ArcIoGetFile(DeviceId);
	if (Device == NULL) return _EBADF;

	//s_CurrentDeviceId = DeviceId;
	PFS_METADATA Meta = &s_Metadata[DeviceId];

	ARC_STATUS Status = _ESUCCESS;

	//PCHAR EndOfPath = strrchr(OpenPath, '\\');
	File->u.FileContext.FileSize.QuadPart = 0;

	switch (Meta->Type) {
	case FS_ISO9660:
		// ISO9660 open file.
	{
		// Open root directory
		l9660_dir root;
		Status = IsoErrorToArc(l9660_fs_open_root(&root, &Meta->Iso9660));
		//printf("l9660_fs_open_root %d\r\n", Status);
		if (ARC_FAIL(Status)) return Status;

		// Open file.
		Status = IsoErrorToArc(l9660_openat(&File->u.FileContext.Iso9660, &root, &OpenPath[1]));
		//printf("l9660_fs_openat %d\r\n", Status);
		if (ARC_FAIL(Status)) return Status;

		File->u.FileContext.FileSize.LowPart = File->u.FileContext.Iso9660.length;

		break;
	}

	case FS_FAT:
		// FATFS open file.
		File->u.FileContext.Fat = Meta->Fat;
		Status = FatErrorToArc(pf_open(&File->u.FileContext.Fat, OpenPath));
		if (ARC_FAIL(Status)) return Status;

		File->u.FileContext.FileSize.LowPart = File->u.FileContext.Fat.fsize;
		break;

	default:
		return _EBADF;
	}

	// Set flags.
	switch (OpenMode) {
	case ArcOpenReadOnly:
		File->Flags.Read = 1;
		break;
	case ArcOpenWriteOnly:
		File->Flags.Write = 1;
		break;
	case ArcOpenReadWrite:
		File->Flags.Read = 1;
		File->Flags.Write = 1;
		break;
	default: break;
	}

	return Status;
}

static ARC_STATUS FsClose(ULONG FileId) {
	// Get the file table
	PARC_FILE_TABLE File = ArcIoGetFile(FileId);
	if (File == NULL) return _EBADF;

	PFS_METADATA Meta = &s_Metadata[File->DeviceId];
	
	switch (Meta->Type) {
	case FS_ISO9660:
		break;
	case FS_FAT:
		break;
	default:
		return _EBADF;
	}
	return _ESUCCESS;
}

static ARC_STATUS FsMount(PCHAR MountPath, MOUNT_OPERATION Operation) { return _EINVAL; }

static ARC_STATUS FsRead(ULONG FileId, PVOID Buffer, ULONG Length, PULONG Count) {
	//printf("Read %x => (%08x) %x bytes\r\n", FileId, Buffer, Length);
	// Get the file table
	PARC_FILE_TABLE File = ArcIoGetFile(FileId);
	if (File == NULL) return _EBADF;
	if (Length == 0) {
		*Count = 0;
		return _ESUCCESS;
	}

	PFS_METADATA Meta = &s_Metadata[File->DeviceId];

	switch (Meta->Type) {
	case FS_ISO9660:
		return IsoErrorToArc(l9660_read(&File->u.FileContext.Iso9660, Buffer, Length, Count));
	case FS_FAT:
		return FatErrorToArc(pf_read(&File->u.FileContext.Fat, Buffer, Length, Count));
	default:
		return _EBADF;
	}
}

static ARC_STATUS FsWrite(ULONG FileId, PVOID Buffer, ULONG Length, PULONG Count) {
	//printf("Write %x => %x bytes\n", FileId, Length);
	// Get the file table
	PARC_FILE_TABLE File = ArcIoGetFile(FileId);
	if (File == NULL) return _EBADF;

	PFS_METADATA Meta = &s_Metadata[File->DeviceId];
	switch (Meta->Type) {
	case FS_ISO9660:
		return _EBADF; // no writing to iso fs
	case FS_FAT:
		return FatErrorToArc(pf_write(&File->u.FileContext.Fat, Buffer, Length, Count));
	default:
		return _EBADF;
	}
}

static ARC_STATUS FsSeek(ULONG FileId, PLARGE_INTEGER Offset, SEEK_MODE SeekMode) {
	//printf("Seek %x => %llx (%d)\n", FileId, Offset->QuadPart, SeekMode);
	// Get the file table
	PARC_FILE_TABLE File = ArcIoGetFile(FileId);
	if (File == NULL) return _EBADF;
	// only support s32 offsets
	// positive
	if (Offset->QuadPart > INT32_MAX || Offset->QuadPart < INT32_MIN) {
		//printf("seek: Bad offset %llx\n", Offset->QuadPart);
		return _EINVAL;
	}

	int Origin;
	switch (SeekMode) {
	case SeekRelative:
		File->Position += Offset->QuadPart;
		if (File->Position > INT32_MAX) {
			//printf("seek: Bad offset %llx\n", Offset->QuadPart);
			return _EINVAL;
		}
		Origin = SEEK_CUR;
		break;
	case SeekAbsolute:
		File->Position = Offset->QuadPart;
		Origin = SEEK_SET;
		break;
	default:
		//printf("seek: Bad mode %d\n", SeekMode);
		return _EINVAL;
	}

	PFS_METADATA Meta = &s_Metadata[File->DeviceId];

	switch (Meta->Type) {
	case FS_ISO9660:
		return IsoErrorToArc(l9660_seek(&File->u.FileContext.Iso9660, Origin == SEEK_CUR ? L9660_SEEK_CUR : L9660_SEEK_SET, Offset->LowPart));
	case FS_FAT:
		return FatErrorToArc(pf_lseek(&File->u.FileContext.Fat, (ULONG)File->Position));
	default:
		return _EBADF;
	}
}

static ARC_STATUS FsGetFileInformation(ULONG FileId, PFILE_INFORMATION FileInfo) {
	// Get the file table
	PARC_FILE_TABLE File = ArcIoGetFile(FileId);
	if (File == NULL) return _EBADF;

	FileInfo->EndingAddress.QuadPart = File->u.FileContext.FileSize.QuadPart;
	FileInfo->CurrentPosition.QuadPart = File->Position;

	FileInfo->FileNameLength = 0; // TODO: fix?
	return _ESUCCESS;
}

static ARC_STATUS FsSetFileInformation(ULONG FileId, ULONG AttributeFlags, ULONG AttributeMask) {
	return _EACCES;
}

static ARC_STATUS FsGetDirectoryEntry(ULONG FileId, PDIRECTORY_ENTRY DirEntry, ULONG NumberDir, PULONG CountDir) {
	return _EBADF;
}

// Filesystem device vectors.
static const DEVICE_VECTORS FsVectors = {
	.Open = FsOpen,
	.Close = FsClose,
	.Mount = FsMount,
	.Read = FsRead,
	.Write = FsWrite,
	.Seek = FsSeek,
	.GetReadStatus = NULL,
	.GetFileInformation = FsGetFileInformation,
	.SetFileInformation = FsSetFileInformation,
	.GetDirectoryEntry = FsGetDirectoryEntry
};



void FsInitialiseTable(PARC_FILE_TABLE File) {
	ULONG DeviceId = File->DeviceId;
	PARC_FILE_TABLE Device = ArcIoGetFile(DeviceId);
	File->DeviceEntryTable = &FsVectors;
}