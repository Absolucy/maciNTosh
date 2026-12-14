// Fresh NT hybrids only. A reserved partition on the boot USB holds the original
// metadata and a readback manifest. No filesystem or target-side journal.
#include <stdio.h>
#include <string.h>
#include "arc.h"
#include "runtime.h"
#include "hwdesc.h"
#include "arcio.h"
#include "arcdisk.h"
#include "arcenv.h"
#include "arcfs.h"
#include "arcpart.h"
#include "arcrecovery.h"

enum {
	Sector = 512, Head = 65, Tail = 33,
	HeaderLba = 1, BackupLba = 2, LogLba = BackupLba + Head + Tail,
	ProgressLba = LogLba + 48,
	Stride = ProgressLba + 1, Slots = ARC_RECOVERY_SECTORS / Stride,
	Saved = 1, Started, Complete,
};
typedef struct {
	ULONG State, Capacity, RequestCrc, BackupCrc, Entries, LogCrc;
	ARC_DISK_IDENTITY Identity;
	char Path[ARCPART_PATH_MAX];
	UCHAR Reserved[358];
	ULONG Crc;
} RECOVERY;
_Static_assert(sizeof(RECOVERY) == Sector, "recovery header");
typedef struct {
	ULONG Lba, Bytes, Crc;
} EXTENT;

static const UCHAR Marker[Sector] = "arcpart boot recovery v2";
static RECOVERY Record;
static EXTENT Log[2048];
_Static_assert(sizeof(Log) == (ProgressLba - LogLba) * Sector, "manifest size");
static UCHAR Original[(Head + Tail) * Sector];
static UCHAR Scratch[8192];
static bool UsbBoot;
static ULONG SlotBase;

void ArcPartInit(ULONG Flags) {
	UsbBoot = (Flags & MRF_USB_BOOT) != 0;
#ifdef ARCPART_RECOVERY_TEST
	// The QEMU runner boots an optical ISO with a separate raw USB device.
	UsbBoot = (Flags & MRF_IN_EMULATOR) != 0;
#endif
}

static bool Transfer(ULONG Id, ULONG Lba, PVOID Data, ULONG Bytes, bool Write) {
	PARC_FILE_TABLE File = ArcIoGetFile(Id);
	PDEVICE_VECTORS V = File->DeviceEntryTable;
	LARGE_INTEGER Pos = INT64_TO_LARGE_INTEGER((uint64_t)Lba * Sector);
	ULONG Done = 0;
	if (ARC_SUCCESS(V->Seek(Id, &Pos, SeekAbsolute)) && File->Position == Pos.QuadPart &&
		ARC_SUCCESS(Write ? V->Write(Id, Data, Bytes, &Done) : V->Read(Id, Data, Bytes, &Done)) &&
		Done == Bytes) return true;
	printf(" %s failed at sector %u on handle %u.\r\n", Write ? "Write" : "Read", Lba + Done / Sector, Id);
	return false;
}

static bool Store(ULONG Id, ULONG Lba, PVOID Data, ULONG Bytes) {
	// OHCI bulk OUT failed on 4 KiB requests in the Mac99 VM. Keep
	// recovery writes to a single sector and check each transfer.
	if (Bytes % Sector || !Lba || Lba >= Stride || Bytes / Sector > Stride - Lba) return false;
	Lba += SlotBase;
	for (ULONG i = 0; i < Bytes; i += Sector)
		if (!Transfer(Id, Lba + i / Sector, (PUCHAR)Data + i, Sector, true)) return false;
	if (!ArcDiskFlush(Id)) {
		printf(" Recovery flush failed for sector %u.\r\n", Lba);
		return false;
	}
	for (ULONG Offset = 0; Offset < Bytes; Offset += sizeof(Scratch)) {
		ULONG Size = Bytes - Offset;
		if (Size > sizeof(Scratch)) Size = sizeof(Scratch);
		ULONG At = Lba + Offset / Sector;
		if (!Transfer(Id, At, Scratch, Size, false) || memcmp(Scratch, (PUCHAR)Data + Offset, Size)) {
			printf(" Recovery verification failed at sector %u.\r\n", At);
			return false;
		}
	}
	return true;
}

static bool Commit(ULONG Usb, ULONG State) {
	Record.State = State;
	Record.Crc = Crc32(&Record, offsetof(RECOVERY, Crc));
	// Never overwrite the original backup header, even if power fails
	// while recording progress or publishing the final manifest.
	return Store(Usb, State == Saved ? HeaderLba : ProgressLba, &Record, sizeof(Record));
}

static bool Zero(const UCHAR* Data, ULONG Bytes) {
	while (Bytes--) if (*Data++) return false;
	return true;
}

static bool Marked(ULONG Id) {
	PARC_FILE_TABLE File = ArcIoGetFile(Id);
	ULONG Size;
	return File && File->DeviceId == FILE_IS_RAW_DEVICE && File->GetSectorSize &&
		ARC_SUCCESS(File->GetSectorSize(Id, &Size)) && Size == Sector &&
		File->u.DiskContext.SectorCount >= ARC_RECOVERY_BASE + ARC_RECOVERY_SECTORS &&
		File->u.DiskContext.SectorCount != UINT32_MAX &&
		Transfer(Id, 0, Scratch, 5 * Sector, false) && ArcFsRecoveryMap(Scratch, File->u.DiskContext.SectorCount) &&
		Transfer(Id, ARC_RECOVERY_BASE, Scratch, Sector, false) && !memcmp(Scratch, Marker, Sector);
}

// Resolve only registered raw USB disks. Never use a path supplied by the editor
// or by the recovery record to choose a backup destination.
static PCHAR FindStick(void) {
	PVENDOR_VECTOR_TABLE Api = ARC_VENDOR_VECTORS();
	ULONG Count;
	ArcDiskGetCounts(&Count, NULL);
	static char Found[ARCPART_PATH_MAX];
	Found[0] = 0;
	for (ULONG i = 0; i < Count; i++) {
		char Key[8];
		snprintf(Key, sizeof(Key), "hd%02u:", i);
		PCHAR Path = ArcEnvGetDevice(Key);
		static const char Prefix[] = "multi(0)scsi(0)disk(";
		if (!Path || strncmp(Path, Prefix, sizeof(Prefix) - 1)) continue;
		U32LE Id;
		if (ARC_FAIL(Api->OpenRoutine(Path, ArcOpenReadOnly, &Id))) continue;
		bool Match = Marked(Id.v);
		Api->CloseRoutine(Id.v);
		if (!Match) continue;
		if (Found[0] || strlen(Path) >= sizeof(Found)) return NULL;
		strcpy(Found, Path);
	}
	return Found[0] ? Found : NULL;
}

// Append one slot per attempt. Keep previous metadata even after a failed
// install. On editor entry only the latest attempt describes the live disk.
static bool SelectSlot(ULONG Usb, bool Append) {
	if (!Marked(Usb)) return false;
	ULONG i = 0;
	for (; i < Slots; i++) {
		ULONG At = ARC_RECOVERY_BASE + i * Stride;
		if (!Transfer(Usb, At + HeaderLba, Scratch, Sector, false)) return false;
		if (!Zero(Scratch, Sector)) continue;
		if (!Transfer(Usb, At + ProgressLba, Scratch, Sector, false)) return false;
		if (Zero(Scratch, Sector)) break;
	}
	if (Append && i == Slots) return false;
	if (!Append && i) i--;
	SlotBase = ARC_RECOVERY_BASE + i * Stride;
	return true;
}

static bool Load(ULONG Usb) {
	if (!Transfer(Usb, SlotBase + HeaderLba, &Record, sizeof(Record), false)) return false;
	RECOVERY Progress;
	if (!Transfer(Usb, SlotBase + ProgressLba, &Progress, sizeof(Progress), false)) return false;
	bool Unused = Zero((PUCHAR)&Progress, sizeof(Progress));
	if (Zero((PUCHAR)&Record, sizeof(Record))) return Unused;
	if (Record.State != Saved || Record.Entries || Record.LogCrc ||
		Record.Crc != Crc32(&Record, offsetof(RECOVERY, Crc)) ||
		!Transfer(Usb, SlotBase + BackupLba, Original, sizeof(Original), false) ||
		Record.BackupCrc != Crc32(Original, sizeof(Original))) return false;
	if (Unused) return true;
	if (Progress.State != Started && Progress.State != Complete) return false;
	if (Progress.Entries > sizeof(Log) / sizeof(Log[0])) return false;
	Record.State = Progress.State;
	Record.Entries = Progress.Entries;
	Record.LogCrc = Progress.LogCrc;
	Record.Crc = Crc32(&Record, offsetof(RECOVERY, Crc));
	return !memcmp(&Record, &Progress, sizeof(Record));
}

static bool SameTarget(ULONG Id) {
	ARC_DISK_IDENTITY Identity;
	return !ArcDiskCheckIdentity(Id, &Identity) && !memcmp(&Record.Identity, &Identity, sizeof(Identity)) &&
		ArcIoGetFile(Id)->u.DiskContext.SectorCount == Record.Capacity;
}

static bool Verify(ULONG Id) {
	for (ULONG i = 0; i < Record.Entries; i++) {
		EXTENT E = Log[i];
		if (!E.Bytes || E.Bytes > sizeof(Scratch) || E.Lba >= Record.Capacity ||
			(E.Bytes + Sector - 1) / Sector > Record.Capacity - E.Lba ||
			!Transfer(Id, E.Lba, Scratch, E.Bytes, false) || Crc32(Scratch, E.Bytes) != E.Crc) {
			printf(" Readback failed at sector %u.\r\n", E.Lba);
			return false;
		}
	}
	return Record.Entries != 0;
}

// Recheck on entry, even when the new map would prevent another submission.
// Resolve the stored path against ARC's own device list before opening it.
bool ArcRecoveryCheck(void) {
	if (!UsbBoot) return false;
	PCHAR Stick = FindStick();
	PVENDOR_VECTOR_TABLE Api = ARC_VENDOR_VECTORS();
	U32LE Usb;
	if (!Stick || ARC_FAIL(Api->OpenRoutine(Stick, ArcOpenReadOnly, &Usb))) return false;
	bool Valid = SelectSlot(Usb.v, false) && Load(Usb.v);
	if (Valid && Record.State == Complete)
		Valid = Transfer(Usb.v, SlotBase + LogLba, Log, sizeof(Log), false) && Crc32(Log, sizeof(Log)) == Record.LogCrc;
	Api->CloseRoutine(Usb.v);
	if (!Valid) printf(" Invalid recovery data on %s. Preserve the stick.\r\n", Stick);
	else if (Record.State == Started) printf(" Interrupted initialization. Preserve %s. Do not install.\r\n", Stick);
	else if (Record.State == Complete) {
		ULONG Count;
		ArcDiskGetCounts(&Count, NULL);
		bool Ok = false;
		for (ULONG i = 0; i < Count; i++) {
			char Key[8];
			snprintf(Key, sizeof(Key), "hd%02u:", i);
			PCHAR Path = ArcEnvGetDevice(Key);
			U32LE Id;
			if (!Path || strncmp(Path, Record.Path, sizeof(Record.Path)) ||
				ARC_FAIL(Api->OpenRoutine(Path, ArcOpenReadOnly, &Id))) continue;
			Ok = SameTarget(Id.v) && Verify(Id.v);
			Api->CloseRoutine(Id.v);
			break;
		}
		printf(" Recovery recheck %s. Backup on %s.\r\n", Ok ? "passed" : "FAILED", Stick);
	} else return false;
	return true;
}

// Intercept every formatter write, including NTFS's sequential writes.
// Preserve the device position and check the final contents after FLUSH CACHE.
static ULONG WriteLimit;
static ARC_STATUS LoggedWrite(ULONG Id, PVOID Data, ULONG Bytes, PULONG Done) {
	PARC_FILE_TABLE File = ArcIoGetFile(Id);
	uint64_t Offset = File->Position;
	*Done = 0;
	if (Offset % Sector || Offset + Bytes > (uint64_t)WriteLimit * Sector) return _EINVAL;
	while (*Done < Bytes) {
		ULONG Size = Bytes - *Done;
		if (Size > sizeof(Scratch)) Size = sizeof(Scratch);
		ULONG Lba = (Offset + *Done) / Sector;
		if (Record.Entries >= sizeof(Log) / sizeof(Log[0])) return _E2BIG;
#ifdef ARCPART_RECOVERY_TEST
		if (Record.Entries == 1) {
			printf(" First write complete. Press a key.\r\n");
			IOSKBD_ReadChar();
		}
#endif
		PUCHAR Chunk = (PUCHAR)Data + *Done;
		Log[Record.Entries++] = (EXTENT){ Lba, Size, Crc32(Chunk, Size) };
		ULONG Count = 0;
		ARC_STATUS Status = File->DeviceEntryTable->Write(Id, Chunk, Size, &Count);
		*Done += Count;
		if (ARC_FAIL(Status) || Count != Size) {
			printf(" Target write failed at sector %u.\r\n", Lba + Count / Sector);
			return _EIO;
		}
	}
	return _ESUCCESS;
}

static const char* CheckSnapshot(ULONG Id, ULONG Capacity) {
	if (!Transfer(Id, 0, Original, Head * Sector, false)) return "cannot read disk header";
	if (!Transfer(Id, Capacity - Tail, Original + Head * Sector, Tail * Sector, false))
		return "cannot read end of disk";
	if (!memcmp(Original + (Head + Tail - 1) * Sector, "EFI PART", 8))
		return "backup GPT signature at end of disk";
	if (!memcmp(Original + Sector, "EFI PART", 8)) return "GPT signature at sector 1";
	return NULL;
}

static bool Printable(const char* Text) {
	if (!*Text) return false;
	while (*Text) {
		if (*Text < ' ' || *Text > '~') return false;
		Text++;
	}
	return true;
}

static bool Confirm(ULONG Code, bool Preserve, bool Reset) {
	char Expected[16];
	snprintf(Expected, sizeof(Expected), "%s %06u", Preserve ? "keep" : Reset ? "reset" : "erase", Code % 1000000);
	if (Preserve) {
		printf(" Keep Mac volumes in place. Replace boot data, NT and ARC System.\r\n");
		printf(" Partition numbers may change. Back up your files first.\r\n");
	} else {
		if (Reset) printf(" Unrecognized or conflicting maps. Discard ALL old partitions.\r\n");
		printf(" Replace ALL partitions on this disk. This cannot be undone.\r\n");
		printf(" ALL FILES WILL BE LOST. Metadata cannot restore files.\r\n");
	}
	printf(" Type %s then Enter to initialize. Esc cancels.\r\n ", Expected);
	for (const char* p = Expected; *p; p++) {
		if (IOSKBD_ReadChar() != *p) return false;
		printf("%c", *p);
	}
	UCHAR Key = IOSKBD_ReadChar();
	printf("\r\n");
	return Key == '\r' || Key == '\n';
}

static const char* Initialize(const ARCPART_REQUEST* Req, ULONG Usb,
	const char* (*CheckHandle)(const ARCPART_REQUEST*, ULONG)) {
	PVENDOR_VECTOR_TABLE Api = ARC_VENDOR_VECTORS();
	if (!SelectSlot(Usb, true)) return "recovery partition full or unreadable";
	ULONG Base = SlotBase;
	U32LE Target;
	if (ARC_FAIL(Api->OpenRoutine((PCHAR)Req->Path, ArcOpenReadOnly, &Target))) return "cannot inspect disk";
	memset(&Record, 0, sizeof(Record));
	ARC_DISK_IDENTITY* Identity = &Record.Identity;
	const char* Problem = ArcDiskCheckIdentity(Target.v, Identity);
	if (!Problem && !Printable(Identity->Model)) Problem = "invalid ATA model text";
	if (!Problem && !Printable(Identity->Serial)) Problem = "invalid ATA serial text";
	if (!Problem) Problem = CheckHandle(Req, Target.v);
	if (!Problem) Problem = CheckSnapshot(Target.v, Req->CapacitySectors);
	if (!Problem && !ArcDiskFlush(Target.v)) Problem = "ATA FLUSH CACHE failed";
	Api->CloseRoutine(Target.v);
	if (Problem) return Problem;
#ifdef ARCPART_RECOVERY_TEST
	if (strcmp(Identity->Model, "QEMU HARDDISK")) return "expected QEMU IDE disk";
#endif
	printf(" %s  serial %s\r\n", Identity->Model, Identity->Serial);
	strcpy(Record.Path, Req->Path);
	Record.Capacity = Req->CapacitySectors;
	Record.RequestCrc = Crc32((PVOID)Req, sizeof(*Req));
	Record.BackupCrc = Crc32(Original, sizeof(Original));
	// Replacement derives all write ranges from the new plan. Never reuse
	// an unrecognized map for preservation or accept an ordinary erase code.
	bool Reset = !ArcFsCanReplace(Original, Record.Capacity);
	if (Reset && Req->PreserveMac) return "cannot keep volumes on an unrecognized map";
	if (!Confirm(Crc32(Identity, sizeof(*Identity)), Req->PreserveMac, Reset)) return "cancelled";
	if (!SelectSlot(Usb, true) || SlotBase != Base) return "recovery partition changed";
	printf(" Saving metadata on boot USB...\r\n");
	if (!Store(Usb, BackupLba, Original, sizeof(Original)) || !Commit(Usb, Saved))
		return "backup failed. Target untouched";
	if (ARC_FAIL(Api->OpenRoutine((PCHAR)Req->Path, ArcOpenReadWrite, &Target))) return "cannot reopen disk";
	const char* Error = "disk changed or recovery journal failed. Target untouched";
	if (SameTarget(Target.v) && !CheckHandle(Req, Target.v) && !CheckSnapshot(Target.v, Record.Capacity) &&
		Record.BackupCrc == Crc32(Original, sizeof(Original)) &&
		ArcFsCanReplace(Original, Record.Capacity) == !Reset &&
		Commit(Usb, Started)) {
		// Bound even sequential NTFS writes to the validated ARC prefix.
		WriteLimit = Req->PreserveMac ? (33 + Req->NtMib) * ARCPLAN_MIB_SECTORS : Record.Capacity;
		bool Written;
		memset(Log, 0, sizeof(Log));
		Error = "initialization incomplete. Keep recovery stick. Do not install";
		if (ARC_SUCCESS(ArcFsApplyLayout(Target.v, Req, &Written, LoggedWrite)) &&
			ArcDiskFlush(Target.v) && Verify(Target.v)) {
			Record.LogCrc = Crc32(Log, sizeof(Log));
			if (Store(Usb, LogLba, Log, sizeof(Log)) && Commit(Usb, Complete)) {
				printf(" Layout verified. Reboot and reopen Partition editor to recheck.\r\n");
				Error = NULL;
			}
		}
	}
	Api->CloseRoutine(Target.v);
	return Error;
}

void ArcRecoverySubmit(const ARCPART_REQUEST* Req, const char* (*CheckHandle)(const ARCPART_REQUEST*, ULONG)) {
	if (!UsbBoot) {
		printf(" Preview only. Initialization requires a confirmed USB boot.\r\n");
		return;
	}
	static const char Ide[] = "multi(1)multi(0)disk(";
	if (strncmp(Req->Path, Ide, sizeof(Ide) - 1)) {
		printf(" Preview only. Only fixed IDE disks can be initialized.\r\n");
		return;
	}
	bool Supported = Req->NtMib != 0;
	for (ULONG i = 0; i < Req->VolumeCount; i++)
		if (Req->Volumes[i].Kind != ArcPartHfs && Req->Volumes[i].Kind != ArcPartMacOs9) Supported = false;
	if (!Supported) {
		printf(" Preview only. Initialization supports NT with optional Mac volumes.\r\n");
		return;
	}
	PCHAR Stick = FindStick();
	PVENDOR_VECTOR_TABLE Api = ARC_VENDOR_VECTORS();
	U32LE Usb;
	if (!Stick || ARC_FAIL(Api->OpenRoutine(Stick, ArcOpenReadWrite, &Usb))) {
		printf(" Need the arcpart boot USB with its recovery partition.\r\n");
		return;
	}
	printf(" Boot USB backup: %s\r\n", Stick);
	const char* Error = Initialize(Req, Usb.v, CheckHandle);
	Api->CloseRoutine(Usb.v);
	if (Error) printf(" Stopped: %s.\r\n", Error);
}
