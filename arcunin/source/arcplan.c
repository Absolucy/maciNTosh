#include "arcpartreq.h"

static const ARCPLAN_RANGE s_FixedEntries[] = {
	{ 1, 63 },    // Apple_partition_map
	{ 64, 1 },    // MBR backup
	{ 65, 128 },  // Apple_Driver_ATA ptDR
	{ 193, 128 }, // Apple_Driver_ATA wiki
	{ 321, 512 }, // Apple_Patches
	{ 833, 512 }, // HFS boot partition
};

enum {
	FILLER_START = 1345,
	NT_START = 2048,
	ARC_SYSTEM_SECTORS = 32 * ARCPLAN_MIB_SECTORS,
	// the writer always leaves these free after an exact-fit last Mac volume
	EXACT_FIT_GAP = 4,
};

uint32_t ArcPlanLayout(
	uint64_t DiskSectors,
	uint32_t NtMib,
	const uint32_t* MacMib,
	uint32_t MacCount,
	ARCPLAN_RANGE* Out,
	uint32_t OutMax
) {
	if (NtMib == 0 || NtMib > ARCPLAN_MAX_NT_MIB) return 0;
	if (MacCount > ARCPLAN_MAX_MAC) return 0;

	// only whole MiB are used, and APM sector fields are 32 bits wide
	uint64_t End = (DiskSectors / ARCPLAN_MIB_SECTORS) * ARCPLAN_MIB_SECTORS;
	if (End > UINT32_MAX) return 0;

	uint64_t NeededMib = 1 + 32 + (uint64_t)NtMib;
	for (uint32_t i = 0; i < MacCount; i++) {
		if (MacMib[i] == 0 || MacMib[i] > ARCPLAN_MAX_VOLUME_MIB) return 0;
		NeededMib += MacMib[i];
	}
	if (NeededMib * ARCPLAN_MIB_SECTORS > End) return 0;

	// 8 fixed entries, the Mac volumes and at most one Apple_Free; with
	// MacCount <= 54 that is never more than the 63 the map holds
	if (OutMax < 8 + MacCount + 1) return 0;

	uint64_t System = NT_START + (uint64_t)NtMib * ARCPLAN_MIB_SECTORS;
	uint64_t Next = System + ARC_SYSTEM_SECTORS;
	uint32_t n = 0;
	for (; n < 6; n++) Out[n] = s_FixedEntries[n];
	Out[n++] = (ARCPLAN_RANGE){ FILLER_START, System - FILLER_START };
	Out[n++] = (ARCPLAN_RANGE){ System, ARC_SYSTEM_SECTORS };
	for (uint32_t i = 0; i < MacCount; i++) {
		uint64_t Length = (uint64_t)MacMib[i] * ARCPLAN_MIB_SECTORS;
		if (i == MacCount - 1 && Next + Length == End) Length -= EXACT_FIT_GAP;
		Out[n++] = (ARCPLAN_RANGE){ Next, Length };
		Next += Length;
	}
	if (Next < End) Out[n++] = (ARCPLAN_RANGE){ Next, End - Next };
	return n;
}

uint32_t ArcPlanPlain(
	uint64_t DiskSectors, int Classic, const uint32_t* Sizes,
	uint32_t Count, ARCPLAN_RANGE* Out, uint32_t OutMax
) {
	if (DiskSectors > UINT32_MAX || Count > ARCPLAN_MAX_MAC) return 0;
	uint32_t n = Classic ? 4 : 1;
	uint64_t Next = Classic ? 832 : 64;
	if (DiskSectors < Next || OutMax < n + Count) return 0;

	Out[0] = (ARCPLAN_RANGE){ 1, 63 };
	if (Classic) {
		Out[1] = (ARCPLAN_RANGE){ 64, 128 };
		Out[2] = (ARCPLAN_RANGE){ 192, 128 };
		Out[3] = (ARCPLAN_RANGE){ 320, 512 };
	}
	for (uint32_t i = 0; i < Count; i++) {
		if (!Sizes[i] || Sizes[i] > ARCPLAN_MAX_VOLUME_MIB) return 0;
		uint64_t Length = (uint64_t)Sizes[i] * ARCPLAN_MIB_SECTORS;
		if (Next + Length > DiskSectors) return 0;
		Out[n++] = (ARCPLAN_RANGE){ Next, Length };
		Next += Length;
	}
	if (Next < DiskSectors) {
		if (n == OutMax) return 0;
		Out[n++] = (ARCPLAN_RANGE){ Next, DiskSectors - Next };
	}
	return n;
}

const char* ArcPartType(uint32_t Kind) {
	switch (Kind) {
		case ArcPartMacOs9:
		case ArcPartHfs: return "Apple_HFS";
		case ArcPartLinuxBootstrap: return "Apple_Bootstrap";
		case ArcPartLinuxRoot:
		case ArcPartLinuxSwap: return "Apple_UNIX_SVR2";
		case ArcPartOpenBsd: return "OpenBSD";
		default: return NULL;
	}
}

// Generated entries are in physical order and cover a contiguous interval.
// Only the final MBR guard can be empty (an exact-fit NT-only disk).
static int Covers(const ARCPLAN_RANGE* Map, uint32_t Count, uint64_t Start, uint64_t End) {
	for (uint32_t i = 0; i < Count; i++) {
		if (Map[i].Start != Start || !Map[i].Count || Map[i].Count > End - Start) return 0;
		Start += Map[i].Count;
	}
	return Start == End;
}

int ArcPlanBuild(uint64_t Capacity, uint32_t NtMib, const ARCPART_VOLUME* Volumes,
	uint32_t Count, ARC_DISK_PLAN* Plan) {
	uint32_t Sizes[ARCPLAN_MAX_MAC] = { 0 };
	int Classic = 0;
	if (Capacity > UINT32_MAX || Count > ARCPLAN_MAX_MAC || (Count && !Volumes) || (!NtMib && !Count) ||
		!ArcPartValidRoles(Volumes, Count)) return 0;
	for (uint32_t i = 0; i < Count; i++) {
		const char* Name = Volumes[i].Name;
		uint32_t j = 0;
		while (j < ARCPART_NAME_MAX && Name[j] >= ' ' && Name[j] <= '~') j++;
		if (!j || j == ARCPART_NAME_MAX || Name[j]) return 0;
		Sizes[i] = Volumes[i].Mib;
		if (Volumes[i].Kind == ArcPartMacOs9) Classic = 1;
	}

	ARCPLAN_RANGE* A = Plan->Apm;
	Plan->FirstDriver = NtMib ? 2 : Classic ? 1 : 0;
	Plan->FirstUser = NtMib ? 8 : Classic ? 4 : 1;
	Plan->Count = NtMib
		? ArcPlanLayout(Capacity, NtMib, Sizes, Count, A, ARCPLAN_MAX_ENTRIES)
		: ArcPlanPlain(Capacity, Classic, Sizes, Count, A, ARCPLAN_MAX_ENTRIES);
	uint64_t End = NtMib ? Capacity - Capacity % ARCPLAN_MIB_SECTORS : Capacity;
	if (!Plan->Count || !Covers(A, Plan->Count, 1, End)) return 0;
	if (!NtMib) return 1;

	// PREP starts at the backup. NT lies inside the filler, ARC System
	// aliases entry 8, and the guard ends at an independent 8 GiB limit.
	uint64_t Limit = ARCPLAN_GUARD_LIMIT;
	if (Capacity < Limit) Limit = Capacity;
	uint64_t Guard = A[7].Start + A[7].Count;
	if (A[6].Start > NT_START || A[6].Start + A[6].Count != A[7].Start || Guard > Limit) return 0;
	ARCPLAN_RANGE* M = Plan->Mbr;
	M[0] = (ARCPLAN_RANGE){ A[1].Start, NT_START - A[1].Start };
	M[1] = (ARCPLAN_RANGE){ NT_START, NtMib * ARCPLAN_MIB_SECTORS };
	M[2] = A[7];
	M[3] = (ARCPLAN_RANGE){ Guard, Limit - Guard };
	return Covers(M, Guard == Limit ? 3 : 4, 64, Limit);
}
