// Probe blob for the "where does NT freeze" boot.
// ProbeInstall() copies everything from ProbeBlobStart to ProbeBlobEnd to
// physical PB_PHYS and patches hooks to branch here. It runs:
//  - from exception vectors, in real mode, before the kernel copies its own,
//  - from hooked NT kernel and HAL functions, under the kernel's BAT0,
//  - from the kernel entry point, under the firmware's BATs.
// So all code is PC-relative, and data is reached through 0x80000000|phys,
// which BAT0 maps in both the firmware and the kernel.
// Note that rA=r0 means literal zero in addi and D-form loads/stores.

#define _LANGUAGE_ASSEMBLY
#include "asm.h"
#include "probe_blob.h"

	.section .text.probe_blob, "ax"
	.align 5
	.globl ProbeBlobStart
ProbeBlobStart:
pb_data:
	.space PB_DATA_SIZE

// \reg <- VA of the data block, \tmp clobbered, LR preserved
.macro GET_DATA reg, tmp
	mflr \tmp
	bl 1f
1:	mflr \reg
	mtlr \tmp
	oris \reg, \reg, 0x8000
	addi \reg, \reg, pb_data - 1b
.endm

// EE off, DR on, then map the framebuffer's 256MB region at VA 0xE0000000
// through DBAT3. The previous MSR and DBAT3 go to the data block.
// in: r12 = data VA. clobbers r0, r11
.macro PAINT_ENTER
	mfmsr r11
	rlwinm r0, r11, 0, 17, 15
	ori r0, r0, MSR_DR
	mtmsr r0
	isync
	stw r11, PB_SV_MSR(r12)
	mfspr r0, DBAT3U
	stw r0, PB_SV_BATU(r12)
	mfspr r0, DBAT3L
	stw r0, PB_SV_BATL(r12)
	li r0, 0
	mtspr DBAT3U, r0
	isync
	lwz r0, PB_BATL(r12)
	mtspr DBAT3L, r0
	lwz r0, PB_BATU(r12)
	mtspr DBAT3U, r0
	isync
.endm

// in: r12 = data VA. clobbers r0
.macro PAINT_LEAVE
	sync
	li r0, 0
	mtspr DBAT3U, r0
	isync
	lwz r0, PB_SV_BATL(r12)
	mtspr DBAT3L, r0
	lwz r0, PB_SV_BATU(r12)
	mtspr DBAT3U, r0
	isync
	lwz r0, PB_SV_MSR(r12)
	mtmsr r0
	isync
.endm

// Fill the square for progress slot r3.
// clobbers r0, r3-r12, ctr, cr0
pb_paint_slot:
	GET_DATA r12, r11
	PAINT_ENTER
	lwz r4, PB_FB(r12)
	lwz r5, PB_STRIDE(r12)
	srwi r6, r3, 4
	mulli r6, r6, PB_SLOT_ROW_PITCH
	addi r6, r6, PB_SLOT_Y
	mullw r6, r6, r5
	add r4, r4, r6
	clrlwi r6, r3, 28
	mulli r6, r6, PB_SLOT_PITCH * 4
	addi r6, r6, PB_SLOT_X * 4
	add r4, r4, r6
	rlwinm r6, r3, 2, 25, 29
	addi r6, r6, PB_COLORS
	lwzx r7, r12, r6
	li r8, PB_SLOT_SIZE
2:	mr r9, r4
	li r0, PB_SLOT_SIZE
	mtctr r0
3:	stw r7, 0(r9)
	addi r9, r9, 4
	bdnz 3b
	add r4, r4, r5
	subi r8, r8, 1
	cmpwi r8, 0
	bne 2b
	sync
	lwz r0, PB_HOLD(r12)
	cmpw r0, r3
7:	beq 7b
	PAINT_LEAVE
	blr

// Paint r4 words starting at VA r3 as 8 hex digits each, one per row,
// starting at row r5, in colour PB_FG on black.
// clobbers r0, r3-r12, ctr, cr0
pb_paint_hex:
	GET_DATA r12, r11
	PAINT_ENTER
	stw r4, PB_SV_COUNT(r12)
	lwz r10, PB_STRIDE(r12)
	mulli r5, r5, PB_HEX_ROW_PITCH
	addi r5, r5, PB_HEX_Y
	mullw r5, r5, r10
	lwz r0, PB_FB(r12)
	add r5, r5, r0
	addi r5, r5, PB_HEX_X * 4
4:	lwz r6, 0(r3)
	mr r9, r5
	li r7, 8
5:	rlwinm r4, r6, 5, 27, 30
	addi r4, r4, PB_FONT
	lhzx r8, r12, r4
	slwi r6, r6, 4
	li r4, 15
	mtctr r4
	// PB_PIXOFF is stored back to front so ctr can index it
6:	andi. r4, r8, 0x4000
	lwz r11, PB_FG(r12)
	bne 7f
	li r11, 0
7:	mfctr r4
	slwi r4, r4, 2
	addi r4, r4, PB_PIXOFF - 4
	lwzx r4, r12, r4
	add r4, r4, r9
	stw r11, 0(r4)
	stw r11, 4(r4)
	stw r11, 8(r4)
	stw r11, 12(r4)
	add r4, r4, r10
	stw r11, 0(r4)
	stw r11, 4(r4)
	stw r11, 8(r4)
	stw r11, 12(r4)
	add r4, r4, r10
	stw r11, 0(r4)
	stw r11, 4(r4)
	stw r11, 8(r4)
	stw r11, 12(r4)
	add r4, r4, r10
	stw r11, 0(r4)
	stw r11, 4(r4)
	stw r11, 8(r4)
	stw r11, 12(r4)
	slwi r8, r8, 1
	bdnz 6b
	addi r9, r9, 16 * 4
	subi r7, r7, 1
	cmpwi r7, 0
	bne 5b
	addi r3, r3, 4
	mulli r4, r10, PB_HEX_ROW_PITCH
	add r5, r5, r4
	lwz r4, PB_SV_COUNT(r12)
	subi r4, r4, 1
	stw r4, PB_SV_COUNT(r12)
	cmpwi r4, 0
	bne 4b
	PAINT_LEAVE
	blr

.macro SAVE_VOLATILES
	stwu r1, -112(r1)
	stw r0, 8(r1)
	mflr r0
	stw r0, 12(r1)
	stw r3, 16(r1)
	stw r4, 20(r1)
	stw r5, 24(r1)
	stw r6, 28(r1)
	stw r7, 32(r1)
	stw r8, 36(r1)
	stw r9, 40(r1)
	stw r10, 44(r1)
	stw r11, 48(r1)
	stw r12, 52(r1)
	mfcr r0
	stw r0, 56(r1)
	mfctr r0
	stw r0, 60(r1)
	mfxer r0
	stw r0, 64(r1)
.endm

.macro RESTORE_VOLATILES
	lwz r0, 64(r1)
	mtxer r0
	lwz r0, 60(r1)
	mtctr r0
	lwz r0, 56(r1)
	mtcrf 0xff, r0
	lwz r3, 16(r1)
	lwz r4, 20(r1)
	lwz r5, 24(r1)
	lwz r6, 28(r1)
	lwz r7, 32(r1)
	lwz r8, 36(r1)
	lwz r9, 40(r1)
	lwz r10, 44(r1)
	lwz r11, 48(r1)
	lwz r12, 52(r1)
	lwz r0, 12(r1)
	mtlr r0
	lwz r0, 8(r1)
	addi r1, r1, 112
.endm

// The two words after each stub are filled in by ProbeInstall():
// the instruction the hook displaced, then a branch back to hooked+4.
.macro TAIL name
	.globl \name\()_displaced
\name\()_displaced:
	nop
	.globl \name\()_back
\name\()_back:
	nop
.endm

// Paints its slot the first time it runs, then carries on into the hooked function.
.macro SLOT_STUB name, slot
	.globl \name
\name:
	SAVE_VOLATILES
	GET_DATA r12, r11
	lbz r0, (PB_FLAGS + \slot)(r12)
	cmpwi r0, 0
	bne 9f
	li r0, 1
	stb r0, (PB_FLAGS + \slot)(r12)
	li r3, \slot
	bl pb_paint_slot
9:	RESTORE_VOLATILES
	TAIL \name
.endm

	SLOT_STUB ProbeStubHalInitProcessor, 12
	SLOT_STUB ProbeStubHalSweepDcache, 13
	SLOT_STUB ProbeStubKePhase0MapIo, 15
	// HalInitSystem's phase 0 tail, after the display is up
	SLOT_STUB ProbeStubHalMacIoCheck, 17
	SLOT_STUB ProbeStubHalMapMacIo, 18
	SLOT_STUB ProbeStubHalMpicSetup, 19
	SLOT_STUB ProbeStubHalInitMpic, 20
	SLOT_STUB ProbeStubMpicLoopDone, 21

// HalInitSystem: slot 14 for phase 0, slot 22 for phase 1 (r3 = phase).
	.globl ProbeStubHalInitSystem
ProbeStubHalInitSystem:
	SAVE_VOLATILES
	GET_DATA r12, r11
	li r4, 14
	cmpwi r3, 0
	beq 2f
	li r4, 22
2:	addi r5, r4, PB_FLAGS
	lbzx r0, r12, r5
	cmpwi r0, 0
	bne 9f
	li r0, 1
	stbx r0, r12, r5
	mr r3, r4
	bl pb_paint_slot
9:	RESTORE_VOLATILES
	TAIL ProbeStubHalInitSystem

// HalEnableSystemInterrupt(Vector r3, Irql r4, Mode r5), which KeConnectInterrupt
// calls when a driver hooks up its interrupt. Slot 23 on the first call; every
// call repaints the call count, vector, IRQL and mode in orange hex rows 0-3,
// so a freeze during a hookup leaves that one on screen.
	.globl ProbeStubHalEnableInterrupt
ProbeStubHalEnableInterrupt:
	SAVE_VOLATILES
	GET_DATA r12, r11
	lwz r11, PB_IRQ_COUNT(r12)
	addi r11, r11, 1
	stw r11, PB_IRQ_COUNT(r12)
	stw r11, (PB_VALS + 0)(r12)
	stw r3, (PB_VALS + 4)(r12)
	stw r4, (PB_VALS + 8)(r12)
	stw r5, (PB_VALS + 12)(r12)
	lbz r0, (PB_FLAGS + 23)(r12)
	cmpwi r0, 0
	bne 8f
	li r0, 1
	stb r0, (PB_FLAGS + 23)(r12)
	li r3, 23
	bl pb_paint_slot
	GET_DATA r12, r11
8:	lis r0, 0x00FF
	ori r0, r0, 0x8000
	stw r0, PB_FG(r12)
	addi r3, r12, PB_VALS
	li r4, 4
	li r5, 0
	bl pb_paint_hex
	RESTORE_VOLATILES
	TAIL ProbeStubHalEnableInterrupt

// Same, for code the kernel runs in real mode: r1 holds a virtual address
// there, so registers go to PB_RSAVE by absolute address (rA = 0 addressing
// reaches physical PB_PHYS + off directly).
#define RS(n) (PB_PHYS + PB_RSAVE + (n) * 4)
.macro REAL_SLOT_STUB name, slot
	.globl \name
\name:
	stw r0, RS(0)(0)
	stw r3, RS(1)(0)
	stw r4, RS(2)(0)
	stw r5, RS(3)(0)
	stw r6, RS(4)(0)
	stw r7, RS(5)(0)
	stw r8, RS(6)(0)
	stw r9, RS(7)(0)
	stw r10, RS(8)(0)
	stw r11, RS(9)(0)
	stw r12, RS(10)(0)
	mflr r0
	stw r0, RS(11)(0)
	mfcr r0
	stw r0, RS(12)(0)
	mfctr r0
	stw r0, RS(13)(0)
	mfxer r0
	stw r0, RS(14)(0)
	lbz r0, (PB_PHYS + PB_FLAGS + \slot)(0)
	cmpwi r0, 0
	bne 9f
	li r0, 1
	stb r0, (PB_PHYS + PB_FLAGS + \slot)(0)
	li r3, \slot
	bl pb_paint_slot
9:	lwz r0, RS(14)(0)
	mtxer r0
	lwz r0, RS(13)(0)
	mtctr r0
	lwz r0, RS(12)(0)
	mtcrf 0xff, r0
	lwz r0, RS(11)(0)
	mtlr r0
	lwz r3, RS(1)(0)
	lwz r4, RS(2)(0)
	lwz r5, RS(3)(0)
	lwz r6, RS(4)(0)
	lwz r7, RS(5)(0)
	lwz r8, RS(6)(0)
	lwz r9, RS(7)(0)
	lwz r10, RS(8)(0)
	lwz r11, RS(9)(0)
	lwz r12, RS(10)(0)
	lwz r0, RS(0)(0)
	TAIL \name
.endm

	// Points in KiSystemStartup's real-mode body, in order (see probe.c).
	REAL_SLOT_STUB ProbeStubRealEntered, 6
	REAL_SLOT_STUB ProbeStubTrapsCopied, 7
	REAL_SLOT_STUB ProbeStubSegments, 8
	REAL_SLOT_STUB ProbeStubBatsLoaded, 9
	REAL_SLOT_STUB ProbeStubKiVirtual, 10
	REAL_SLOT_STUB ProbeStubGoVirtual, 11

// HalpClearScreen: paint slot 16, then the BATs the kernel set up for the
// framebuffer (DBAT0U/L..DBAT3U/L) in cyan. If the clear then works, it
// paints over all of this, which is fine.
	.globl ProbeStubHalClearScreen
ProbeStubHalClearScreen:
	SAVE_VOLATILES
	GET_DATA r12, r11
	lbz r0, (PB_FLAGS + 16)(r12)
	cmpwi r0, 0
	bne 9f
	li r0, 1
	stb r0, (PB_FLAGS + 16)(r12)
	mfspr r0, DBAT0U
	stw r0, (PB_VALS + 0)(r12)
	mfspr r0, DBAT0L
	stw r0, (PB_VALS + 4)(r12)
	mfspr r0, DBAT1U
	stw r0, (PB_VALS + 8)(r12)
	mfspr r0, DBAT1L
	stw r0, (PB_VALS + 12)(r12)
	mfspr r0, DBAT2U
	stw r0, (PB_VALS + 16)(r12)
	mfspr r0, DBAT2L
	stw r0, (PB_VALS + 20)(r12)
	mfspr r0, DBAT3U
	stw r0, (PB_VALS + 24)(r12)
	mfspr r0, DBAT3L
	stw r0, (PB_VALS + 28)(r12)
	lis r0, 0x0000
	ori r0, r0, 0xFFFF
	stw r0, PB_FG(r12)
	li r3, 16
	bl pb_paint_slot
	GET_DATA r12, r11
	addi r3, r12, PB_VALS
	li r4, 8
	li r5, 0
	bl pb_paint_hex
9:	RESTORE_VOLATILES
	TAIL ProbeStubHalClearScreen

// KeBugCheckEx: paint code, the four parameters and the caller's LR in
// yellow, then stop so nothing paints over them.
	.globl ProbeStubBugCheck
ProbeStubBugCheck:
	mflr r11
	GET_DATA r12, r0
	stw r3, (PB_VALS + 0)(r12)
	stw r4, (PB_VALS + 4)(r12)
	stw r5, (PB_VALS + 8)(r12)
	stw r6, (PB_VALS + 12)(r12)
	stw r7, (PB_VALS + 16)(r12)
	stw r11, (PB_VALS + 20)(r12)
	lis r0, 0x00FF
	ori r0, r0, 0xFF00
	stw r0, PB_FG(r12)
	addi r3, r12, PB_VALS
	li r4, 6
	li r5, 0
	bl pb_paint_hex
8:	b 8b
	TAIL ProbeStubBugCheck

// Exception vectors jump here with r3 = vector offset. Paints the vector,
// SRR0, SRR1, DAR, DSISR and LR in red, then stops.
	.globl ProbeExcEntry
ProbeExcEntry:
	mflr r10
	mfmsr r11
	ori r11, r11, MSR_DR
	mtmsr r11
	isync
	GET_DATA r12, r0
	stw r3, (PB_VALS + 0)(r12)
	mfsrr0 r4
	stw r4, (PB_VALS + 4)(r12)
	mfsrr1 r4
	stw r4, (PB_VALS + 8)(r12)
	mfdar r4
	stw r4, (PB_VALS + 12)(r12)
	mfdsisr r4
	stw r4, (PB_VALS + 16)(r12)
	stw r10, (PB_VALS + 20)(r12)
	lis r0, 0x00FF
	ori r0, r0, 0x4040
	stw r0, PB_FG(r12)
	addi r3, r12, PB_VALS
	li r4, 6
	li r5, 0
	bl pb_paint_hex
8:	b 8b

// Kernel entry (KiSystemStartup), reached from setupldr under the firmware's
// BATs: call the arcunin C callback with the loader block, then carry on.
	.globl ProbeStubKernelEntry
ProbeStubKernelEntry:
	stw r31, -4(r1)
	mr r31, r1
	addi r1, r1, -272
	clrrwi r1, r1, 4
	stw r0, 16(r1)
	mflr r0
	stw r0, 20(r1)
	stw r2, 24(r1)
	stw r3, 28(r1)
	stw r4, 32(r1)
	stw r5, 36(r1)
	stw r6, 40(r1)
	stw r7, 44(r1)
	stw r8, 48(r1)
	stw r9, 52(r1)
	stw r10, 56(r1)
	stw r11, 60(r1)
	stw r12, 64(r1)
	stw r13, 68(r1)
	mfcr r0
	stw r0, 72(r1)
	mfctr r0
	stw r0, 76(r1)
	mfxer r0
	stw r0, 80(r1)
	li r0, 0
	stw r0, 0(r1)
	stw r0, 4(r1)
	GET_DATA r12, r11
	lwz r0, PB_KENTRY_FN(r12)
	mtctr r0
	lwz r3, 28(r1)
	bctrl
	lwz r0, 80(r1)
	mtxer r0
	lwz r0, 76(r1)
	mtctr r0
	lwz r0, 72(r1)
	mtcrf 0xff, r0
	lwz r2, 24(r1)
	lwz r3, 28(r1)
	lwz r4, 32(r1)
	lwz r5, 36(r1)
	lwz r6, 40(r1)
	lwz r7, 44(r1)
	lwz r8, 48(r1)
	lwz r9, 52(r1)
	lwz r10, 56(r1)
	lwz r11, 60(r1)
	lwz r12, 64(r1)
	lwz r13, 68(r1)
	lwz r0, 20(r1)
	mtlr r0
	lwz r0, 16(r1)
	mr r1, r31
	lwz r31, -4(r1)
	TAIL ProbeStubKernelEntry

	.align 5
	.globl ProbeBlobEnd
ProbeBlobEnd:
