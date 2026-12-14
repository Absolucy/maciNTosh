#pragma once

void ArcPartInit(ULONG Flags);

/// <summary>
/// Runs arcpart.exe from the drivers.img ramdisk with a fresh request buffer,
/// then checks and reports whatever layout it handed back.
/// </summary>
void ArcPartRunEditor(void);
