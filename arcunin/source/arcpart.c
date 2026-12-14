// Launches arcpart.exe from the drivers.img ramdisk and checks the layout it
// hands back. Physical initialization also requires a verified recovery stick.
// See arcpart/PLAN.md, "Who writes the disk".
#include <stdio.h>
#include <string.h>
#include "arc.h"
#include "runtime.h"
#include "arcconfig.h"
#include "arcdisk.h"
#include "arcio.h"
#include "arcenv.h"
#include "arcmem.h"
#include "arcfs.h"
#include "arcpart.h"
#include "arcrecovery.h"
#include "arcpartreq.h"
#include "arcplan.h"

enum {
	FINGERPRINT_SECTORS = 65,
	SECTOR_SIZE = 512,
};

static ARCPART_REQUEST* s_Request = NULL;

static void WaitKey(void) {
	printf(" Press any key to continue...\r\n");
	IOSKBD_ReadChar();
}

static bool IsPrintableString(const char* Text, ULONG Max) {
	for (ULONG i = 0; i < Max; i++) {
		if (Text[i] == 0) return true;
		if (Text[i] < 0x20 || Text[i] > 0x7E) return false;
	}
	return false; // no terminator inside the field
}

// The request names a disk by ARC path; accept only paths ARC itself
// registered as a raw disk, never an arbitrary string.
static bool IsKnownDisk(const char* Path) {
	ULONG DiskCount;
	ArcDiskGetCounts(&DiskCount, NULL);
	for (ULONG Hd = 0; Hd < DiskCount; Hd++) {
		char Key[8];
		snprintf(Key, sizeof(Key), "hd%02u:", Hd);
		PCHAR Device = ArcEnvGetDevice(Key);
		if (Device != NULL && strcmp(Device, Path) == 0) return true;
	}
	return false;
}

static UCHAR s_Head[FINGERPRINT_SECTORS * SECTOR_SIZE];

static const char* CheckHandle(const ARCPART_REQUEST* Req, ULONG Id) {
	PVENDOR_VECTOR_TABLE Api = ARC_VENDOR_VECTORS();
	PARC_FILE_TABLE Device = ArcIoGetFile(Id);
	ULONG Size;
	if (!Device || Device->DeviceId != FILE_IS_RAW_DEVICE || !Device->GetSectorSize ||
		ARC_FAIL(Device->GetSectorSize(Id, &Size)) || Size != SECTOR_SIZE) return "expected a raw 512-byte disk";
	const char* Problem = NULL;
	do {
		FILE_INFORMATION Info;
		if (ARC_FAIL(Api->GetFileInformationRoutine(Id, &Info))) {
			Problem = "cannot read the disk size";
			break;
		}
		if ((uint64_t)Info.EndingAddress.QuadPart != Req->CapacitySectors * SECTOR_SIZE) {
			Problem = "disk capacity changed";
			break;
		}
		LARGE_INTEGER Zero = INT32_TO_LARGE_INTEGER(0);
		U32LE Count = { 0 };
		if (ARC_FAIL(Api->SeekRoutine(Id, &Zero, SeekAbsolute)) ||
			ARC_FAIL(Api->ReadRoutine(Id, s_Head, sizeof(s_Head), &Count)) ||
			Count.v != sizeof(s_Head)) {
			Problem = "cannot read the partition map area";
			break;
		}
		if (Crc32(s_Head, sizeof(s_Head)) != Req->Fingerprint) Problem = "partition map area changed since review";
#ifdef ARCPART_QEMU_TEST
		static const char Marker[] = "arcpart disposable QEMU image";
		if (memcmp(s_Head + 63 * SECTOR_SIZE, Marker, sizeof(Marker))) Problem = "missing disposable disk marker";
#endif
	} while (false);
	return Problem;
}

// Every check from the plan, in order. Returns NULL when ARC agrees with the
// request; Plan holds ARC's own ranges.
static const char* CheckRequest(const ARCPART_REQUEST* Req, ARC_DISK_PLAN* Plan) {
	Plan->Count = 0;
	if (Req->Magic != ARCPART_REQUEST_MAGIC || Req->Version != ARCPART_REQUEST_VERSION ||
		Req->Length != sizeof(ARCPART_REQUEST)) return "header was changed";
	if (Req->VolumeCount > ARCPART_VOLUME_SLOTS) return "volume count out of range";
	if (Req->RangeCount > ARCPART_RANGE_SLOTS) return "preview range count out of range";
	if (!IsPrintableString(Req->Path, sizeof(Req->Path))) return "disk path is not printable text";
	if (!IsKnownDisk(Req->Path)) return "disk path is not a disk ARC knows";
	if (Req->PreserveMac > 1 || Req->Reserved) return "invalid operation";
	PVENDOR_VECTOR_TABLE Api = ARC_VENDOR_VECTORS();
	U32LE FileId;
	if (ARC_FAIL(Api->OpenRoutine((PCHAR)Req->Path, ArcOpenReadOnly, &FileId))) return "cannot open the disk";
	const char* Problem = CheckHandle(Req, FileId.v);
	Api->CloseRoutine(FileId.v);
	if (Problem) return Problem;
	if (Req->PreserveMac) {
		if (!ArcFsPlanPreserve(s_Head, Req, Plan, NULL)) return "cannot preserve this Mac map";
	} else if (!ArcPlanBuild(Req->CapacitySectors, Req->NtMib, Req->Volumes, Req->VolumeCount, Plan))
		return "invalid layout, volume name, count or role";
	if (ArcFsCheckPayloads(Req->NtMib != 0, Plan->FirstDriver != 0) != _ESUCCESS)
		return "required boot or ATA driver images unavailable";
	if (Plan->Count != Req->RangeCount) return "preview has a different number of entries";
	if (memcmp(Plan->Apm, Req->Ranges, Plan->Count * sizeof(ARCPLAN_RANGE)))
		return "preview ranges differ from ARC's";
	return NULL;
}

#ifdef ARCPART_QEMU_TEST
static void ConfirmLayout(const ARCPART_REQUEST* Req) {
	if (Req->PreserveMac) printf(" QEMU TEST: Keep Mac volumes, replace NT and boot data? Y confirms.\r\n");
	else {
		printf(" QEMU TEST: Replace ALL partitions on %s?\r\n", Req->Path);
		printf(" All volumes will be lost. Press Y to erase, any other key to cancel.\r\n");
	}
	UCHAR Key = IOSKBD_ReadChar();
	if (Key != 'y' && Key != 'Y') {
		printf(" Cancelled. No changes.\r\n");
		return;
	}
	PVENDOR_VECTOR_TABLE Api = ARC_VENDOR_VECTORS();
	U32LE FileId;
	if (!IsKnownDisk(Req->Path) || ARC_FAIL(Api->OpenRoutine((PCHAR)Req->Path, ArcOpenReadWrite, &FileId))) {
		printf(" Cannot reopen target. No changes.\r\n");
		return;
	}
	const char* Problem = CheckHandle(Req, FileId.v);
	if (Problem) printf(" REJECTED: %s.\r\n", Problem);
	else {
		bool Started;
		ARC_STATUS Status = ArcFsApplyLayout(FileId.v, Req, &Started, NULL);
		if (ARC_FAIL(Status)) printf(" Failed: %s. %s\r\n", ArcGetErrorString(Status),
			Started ? "Disk may be incomplete." : "No changes.");
		else printf(" Layout written successfully.\r\n");
	}
	Api->CloseRoutine(FileId.v);
}
#endif

// baselibc's printf has no %llu
static const char* Decimal64(char* Buffer, uint64_t Value) {
	char Digits[21];
	int n = 0;
	do {
		Digits[n++] = '0' + (char)(Value % 10);
		Value /= 10;
	} while (Value != 0);
	for (int i = 0; i < n; i++) Buffer[i] = Digits[n - 1 - i];
	Buffer[n] = 0;
	return Buffer;
}

// fields are only printed raw once known to be terminated text
static const char* Field(const char* Text, ULONG Max) {
	return IsPrintableString(Text, Max) ? Text : "(unprintable)";
}

static void PrintRequest(const ARCPART_REQUEST* Req, const ARCPLAN_RANGE* Computed, ULONG ComputedCount) {
	char A[24], B[24];
	printf(" Target: %s\r\n", Field(Req->Path, sizeof(Req->Path)));
	printf(" Capacity %s sectors, fingerprint 0x%08x\r\n", Decimal64(A, Req->CapacitySectors), Req->Fingerprint);
	if (Req->PreserveMac) printf(" NT %u MiB, keep Mac volumes in place.\r\n", Req->NtMib);
	else if (!Req->NtMib) printf(" Plain APM, %u volume(s), %u previewed entries\r\n", Req->VolumeCount, Req->RangeCount);
	else printf(" NT %u MiB, %u volume(s), %u previewed entries\r\n", Req->NtMib, Req->VolumeCount, Req->RangeCount);
	for (ULONG i = 0; i < Req->VolumeCount && i < ARCPART_VOLUME_SLOTS && i < 7; i++) {
		const ARCPART_VOLUME* Volume = &Req->Volumes[i];
		const char* Type = ArcPartType(Volume->Kind);
		if (!Type) Type = "unknown";
		printf("   %s: %s, %u MiB\r\n", Field(Volume->Name, ARCPART_NAME_MAX), Type, Volume->Mib);
	}
	if (ComputedCount == 0) return;
	// Only hybrids have six invariant entries.
	printf(" ARC's ranges (entry: first sector, sectors):\r\n");
	for (ULONG i = Req->NtMib ? 6 : 0; i < ComputedCount && i < 16; i++) {
		printf("   %u: %s, %s\r\n", i + 1, Decimal64(A, Computed[i].Start), Decimal64(B, Computed[i].Count));
	}
	if (ComputedCount > 16) printf("   ... %u entries in all\r\n", ComputedCount);
}

void ArcPartRunEditor(void) {
	PVENDOR_VECTOR_TABLE Api = ARC_VENDOR_VECTORS();
	ArcClearScreen();
	ArcSetPosition(3, 0);
	if (ArcRecoveryCheck()) {
		WaitKey();
		ArcClearScreen();
	}
	if (s_RuntimeRamdisk.Buffer.Length == 0) {
		printf(" The drivers.img ramdisk is not loaded, so arcpart.exe cannot be found.\r\n");
		WaitKey();
		return;
	}
	if (s_Request == NULL) s_Request = (ARCPART_REQUEST*)ArcMemAllocTemp(sizeof(ARCPART_REQUEST));
	if (s_Request == NULL) {
		printf(" Could not reserve memory for the partition editor.\r\n");
		WaitKey();
		return;
	}
	memset(s_Request, 0, sizeof(*s_Request));
	s_Request->Magic = ARCPART_REQUEST_MAGIC;
	s_Request->Version = ARCPART_REQUEST_VERSION;
	s_Request->Length = sizeof(*s_Request);

	char Path[64], ArgRequest[32], ArgLength[24], ArgVersion[16];
	snprintf(Path, sizeof(Path), "multi(%u)disk(0)fdisk(0)\\arcpart.exe", s_RuntimeRamdisk.ControllerKey);
	snprintf(ArgRequest, sizeof(ArgRequest), "request=0x%08x", (ULONG)s_Request);
	snprintf(ArgLength, sizeof(ArgLength), "length=%u", (ULONG)sizeof(*s_Request));
	snprintf(ArgVersion, sizeof(ArgVersion), "version=%u", ARCPART_REQUEST_VERSION);
	PCHAR Argv[] = { Path, ArgRequest, ArgLength, ArgVersion };
	PCHAR Envp[] = { NULL };
	ARC_STATUS Status = Api->ExecuteRoutine(Path, sizeof(Argv) / sizeof(Argv[0]), Argv, Envp);

	// take a private copy and clear the shared one before looking at it, so
	// nothing arcpart left behind can be acted on twice
	static ARCPART_REQUEST s_Copy;
	memcpy(&s_Copy, s_Request, sizeof(s_Copy));
	memset(s_Request, 0, sizeof(*s_Request));

	ArcSetScreenColour(ArcColourWhite, ArcColourBlue);
	ArcClearScreen();
	ArcSetPosition(3, 0);
	if (ARC_FAIL(Status)) {
		printf(" Partition editor did not run: %s\r\n", ArcGetErrorString(Status));
		WaitKey();
		return;
	}
	if (s_Copy.Ready != ARCPART_READY) {
		printf(" No layout was submitted. Nothing changes.\r\n");
		WaitKey();
		return;
	}

	static ARC_DISK_PLAN Plan;
	const char* Problem = CheckRequest(&s_Copy, &Plan);
	printf(" Layout submitted by the partition editor:\r\n");
	PrintRequest(&s_Copy, Plan.Apm, Plan.Count);
	printf("\r\n");
	if (Problem != NULL) printf(" REJECTED: %s.\r\n", Problem);
#ifdef ARCPART_QEMU_TEST
	else ConfirmLayout(&s_Copy);
#else
	else ArcRecoverySubmit(&s_Copy, CheckHandle);
#endif
	WaitKey();
}
