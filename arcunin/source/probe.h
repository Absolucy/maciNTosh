// Debug probes for the Sawtooth G4 NT freeze: ROM dumps, USB read checksums,
// and on-screen progress hooks in the loaded NT kernel and HAL.
#pragma once

#include "types.h"

// Raw sector layout on the USB stick, past the 400 MiB installer image.
#define PROBE_ROMDUMP_LBA 830000u // boot ROM header sector, "ROMDUMP1" once attempted
#define PROBE_BOOTROM_LBA 830008u // 1 MB boot ROM, 2048 sectors
#define PROBE_CARDHDR_LBA 832056u // card ROM header sector, "CARDROM2" once attempted
#define PROBE_ATIROM_LBA  832064u // card ROM, up to 512 sectors

void ProbeDumpRoms(void);
void ProbeCrcRead(const void* Dev, ULONG Lba, ULONG Count, const void* Buffer);
void ProbeCrcFlushRun(void);
void ProbeOnDcacheMode(void);
