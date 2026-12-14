// SPDX-License-Identifier: GPL-2.0-only
#pragma once

#include <stdint.h>

#define ATA_LBA28_MAX_COUNT 0x0fffffffU

// IDENTIFY words 60-61 saturate on large disks. Require a valid word 83,
// enabled LBA48 (word 86), and agreement with words 100-103. ARC's disk
// context and the Apple partition map both store 32-bit sector counts.
static inline uint32_t AtaCapacity(uint32_t legacy, uint16_t supported,
                                   uint16_t enabled, uint64_t extended)
{
	if (!legacy || legacy > ATA_LBA28_MAX_COUNT) return 0;
	if (!(supported & 0x0400))
		return legacy < ATA_LBA28_MAX_COUNT ? legacy : 0;
	if ((supported & 0xc000) != 0x4000 || !(enabled & 0x0400) ||
	    extended > UINT32_MAX || extended < legacy ||
	    (legacy < ATA_LBA28_MAX_COUNT && extended != legacy))
		return 0;
	return (uint32_t)extended;
}
