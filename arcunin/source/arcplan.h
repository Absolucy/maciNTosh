#pragma once
// ARC hybrid and plain APM layout arithmetic with no I/O, so it can be compiled and tested
// on the host (arcpart/tools/plan_test.c) against arcpart/tests/layout_cases.txt.
// Used by both firmware menus, independent of arcpart's Rust planner.

#include <stdint.h>

enum {
	ARCPLAN_MIB_SECTORS = 2048,
	ARCPLAN_GUARD_LIMIT = 8192 * ARCPLAN_MIB_SECTORS,
	ARCPLAN_MAX_NT_MIB = 8063 - 33,
	ARCPLAN_MAX_ENTRIES = 63,
	ARCPLAN_MAX_MAC = ARCPLAN_MAX_ENTRIES - 8 - 1,
	ARCPLAN_MAX_VOLUME_MIB = 0x1FFFFF,
};

typedef struct _ARCPLAN_RANGE {
	uint64_t Start;
	uint64_t Count;
} ARCPLAN_RANGE;

// Fills Out with every APM entry the layout needs, in map order, and returns
// how many. Returns 0 when the layout cannot be written: NT size out of range,
// a zero or oversized Mac volume, too many entries, or not enough disk.
uint32_t ArcPlanLayout(
	uint64_t DiskSectors,
	uint32_t NtMib,
	const uint32_t* MacMib,
	uint32_t MacCount,
	ARCPLAN_RANGE* Out,
	uint32_t OutMax
);

// Plain APM uses the entire disk and reserves driver slots only for Mac OS 9.
uint32_t ArcPlanPlain(
	uint64_t DiskSectors, int Classic, const uint32_t* Sizes,
	uint32_t Count, ARCPLAN_RANGE* Out, uint32_t OutMax
);
