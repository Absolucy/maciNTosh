#pragma once
// The record arcpart.exe fills in and ARC checks after it returns. ARC owns
// the buffer: it writes the header and zeroes the rest before every launch,
// and passes the address, length and version as text arguments. arcpart sets
// Ready last. Mirror: arcpart/disk/src/request.rs, same literal offsets.

#include <stddef.h>
#include <stdint.h>
#include "arcplan.h"

enum {
	ARCPART_REQUEST_MAGIC = 0x51525041, // "APRQ" in memory
	ARCPART_REQUEST_VERSION = 4,
	ARCPART_READY = 1,
	ARCPART_PATH_MAX = 64,
	ARCPART_NAME_MAX = 32,
	// one more than fits, so a 64-entry request can reach ARC and be refused there
	ARCPART_VOLUME_SLOTS = ARCPLAN_MAX_MAC + 1,
	ARCPART_RANGE_SLOTS = ARCPLAN_MAX_ENTRIES + 1,
};

enum {
	ArcPartHfs = 0,
	ArcPartLinuxBootstrap = 1,
	ArcPartLinuxRoot = 2,
	ArcPartLinuxSwap = 3,
	ArcPartOpenBsd = 4,
	ArcPartMacOs9 = 5,
};

typedef struct _ARCPART_VOLUME {
	char Name[ARCPART_NAME_MAX];
	uint32_t Mib;
	uint32_t Kind;
} ARCPART_VOLUME;

typedef struct _ARCPART_REQUEST {
	uint32_t Magic;
	uint32_t Version;
	uint32_t Length;
	uint32_t Ready;
	char Path[ARCPART_PATH_MAX];
	uint64_t CapacitySectors;
	uint32_t Fingerprint; // CRC-32 of raw sectors 0-64
	uint32_t NtMib; // zero selects plain APM
	uint32_t VolumeCount;
	uint32_t RangeCount;
	ARCPART_VOLUME Volumes[ARCPART_VOLUME_SLOTS];
	ARCPLAN_RANGE Ranges[ARCPART_RANGE_SLOTS]; // the preview the user reviewed
	uint32_t PreserveMac;
	uint32_t Reserved;
} ARCPART_REQUEST;

_Static_assert(offsetof(ARCPART_REQUEST, Ready) == 0x0C, "request layout");
_Static_assert(offsetof(ARCPART_REQUEST, Path) == 0x10, "request layout");
_Static_assert(offsetof(ARCPART_REQUEST, CapacitySectors) == 0x50, "request layout");
_Static_assert(offsetof(ARCPART_REQUEST, Fingerprint) == 0x58, "request layout");
_Static_assert(offsetof(ARCPART_REQUEST, NtMib) == 0x5C, "request layout");
_Static_assert(offsetof(ARCPART_REQUEST, VolumeCount) == 0x60, "request layout");
_Static_assert(offsetof(ARCPART_REQUEST, RangeCount) == 0x64, "request layout");
_Static_assert(offsetof(ARCPART_REQUEST, Volumes) == 0x68, "request layout");
_Static_assert(offsetof(ARCPART_VOLUME, Kind) == 36, "volume layout");
_Static_assert(sizeof(ARCPART_VOLUME) == 40, "request layout");
_Static_assert(offsetof(ARCPART_REQUEST, Ranges) == 0x900, "request layout");
_Static_assert(sizeof(ARCPLAN_RANGE) == 16, "request layout");
_Static_assert(offsetof(ARCPART_REQUEST, PreserveMac) == 0xD00, "request layout");
_Static_assert(sizeof(ARCPART_REQUEST) == 0xD08, "request layout");

// Validate the preset groups independently of Rust before checking their LBAs.
static inline int ArcPartValidRoles(const ARCPART_VOLUME* Volumes, uint32_t Count) {
	int Linux = 0, OpenBsd = 0;
	if (Count > ARCPART_VOLUME_SLOTS) return 0;
	for (uint32_t i = 0; i < Count; i++) {
		switch (Volumes[i].Kind) {
			case ArcPartHfs:
			case ArcPartMacOs9: break;
			case ArcPartOpenBsd:
				if (OpenBsd) return 0;
				OpenBsd = 1;
				break;
			case ArcPartLinuxBootstrap:
				if (Linux || i + 2 >= Count || Volumes[i].Mib != 1 ||
					Volumes[i + 1].Kind != ArcPartLinuxRoot ||
					Volumes[i + 2].Kind != ArcPartLinuxSwap || Volumes[i + 2].Mib != 1024) return 0;
				Linux = 1;
				i += 2;
				break;
			default: return 0;
		}
	}
	return 1;
}

// Firmware-private. Both menu paths use the same validated sector plan.
typedef struct _ARC_DISK_PLAN {
	ARCPLAN_RANGE Apm[ARCPLAN_MAX_ENTRIES];
	ARCPLAN_RANGE Mbr[4];
	uint32_t Count, FirstUser, FirstDriver; // zero FirstDriver means no ATA drivers
} ARC_DISK_PLAN;

int ArcPlanBuild(uint64_t Capacity, uint32_t NtMib, const ARCPART_VOLUME* Volumes,
	uint32_t Count, ARC_DISK_PLAN* Plan);
const char* ArcPartType(uint32_t Kind);
