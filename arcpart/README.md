# arcpart

Arcpart is a keyboard-driven partition viewer and layout planner for Mac99 ARC firmware. Boot from a single USB stick to allocate NT space while keeping Mac volumes or replace all partitions on a fixed IDE disk. Rust always opens disks read-only. ARC owns backup, confirmation, writing and verification. The older Repartition disk menu remains a separate writer without these safeguards.

## Keep existing Mac volumes and allocate NT space

**Back up your files first.** Arcpart keeps each Apple_HFS and Apple_HFSX data volume at its original sector and length. It replaces the partition tables, boot support (including Mac drivers and the ARC boot volume), any existing NT installation and ARC System. Mac partition numbers can change. Check boot settings afterwards.

1. Boot the recovery USB stick and open **Run firmware setup → Partition editor**. Use **Tab** to choose the IDE disk. Press **P** for **Keep Mac**. **L** in the disk viewer still starts a full replacement.
2. Set the NT size with **S** or the left and right arrows. Press **Enter**, then **R** to review. Check the ranges marked **Keep**. Use **PgUp/PgDn** for long proposals and the arrows for current ranges.
3. Press **Enter** to submit. Check the disk identity and type the displayed `keep` phrase with its six digits. **Esc** cancels before writing. Leave the stick attached for metadata backup and verification. Reboot from it and reopen the editor for the recovery recheck before running Setup.

ARC requires 1 MiB of boot support, NT (1–8030 MiB) and 32 MiB of ARC System **before the first Mac data volume**. On plain APM disks, leave that space as Apple_Free after the map and any supported driver or patch entries in the first MiB. For example, a first Mac volume at 3072 MiB allows 3039 MiB for NT. On recognized ARC hybrids the existing NT and ARC System space is reusable. Free space after a Mac volume cannot extend NT. Arcpart never moves or shrinks filesystems.

Preservation requires a matching 512-byte driver descriptor, a complete map with supported entries, and room for the resulting map in 63 slots. ARC reads the original Mac records again, changes only their map counts and skips HFS header cleanup. Free gaps are listed in physical order. A refused plan never falls back to erasing the disk.

## Replace an internal disk using one USB stick

Use one port for the keyboard and one for the boot stick. **This replaces every partition on the selected IDE disk.** Back up any files you want to keep. ARC automatically saves the original partition metadata on the boot stick. That backup cannot recover overwritten files.

1. Boot the Mac99 stick from USB. Open **Run firmware setup → Partition editor**. Select the internal disk with **Tab** and press **L** to plan a replacement. Existing supported APM, primary MBR and ARC hybrid partitions can be erased directly.
2. Accept the draft with **Enter**, review old and new ranges with **R**, then press **Enter** to submit. Check the path, capacity, ATA model and serial. Type the displayed `erase` or `reset` phrase with its six digits and press **Enter** to replace the disk. **Esc** cancels before any backup or target write.
3. ARC saves the first 65 and last 33 sectors, flushes the USB stick, verifies the backup and rechecks the disk before writing. Leave the stick attached. After verification, reboot from the same USB stick and reopen Partition editor **before installing anything**. Look for **Recovery recheck passed**. Later installer writes will change the recorded ranges.
4. To start NT 4.0 Setup from the same stick, return to the ARC menu and choose **Start Windows NT Setup**. It runs the first `\ppc\setupldr` on a hard disk partition, then on an optical drive. To choose the source yourself, use **Run a program** and enter `hd01p1:\ppc\setupldr` if ARC lists the USB installer as `hd01`. The `p1` selects the FAT16 installer partition created with `--installer`. Leave the stick connected through Setup.

**Reset discards every existing partition.** ARC asks for `reset` when it cannot validate the old partition map, including overlapping entries and extended MBR chains. It builds the replacement from the reviewed layout without following any old partition pointers. This does not securely erase the contents of every sector. Keep Mac never falls back to reset.

Physical initialization supports NT hybrids with optional Mac volumes. Plain APM, Linux, OpenBSD, USB targets and standalone launches stay in preview mode. ARC refuses a GPT header signature at sector 1 or the last sector and refuses unverified geometry. The IDE disk must report a model and serial, 512-byte logical sectors, a consistent sector count and working cache flush. When the LBA28 count saturates, ARC requires enabled LBA48 and uses the full count from ATA IDENTIFY words 100–103. ARC and APM store at most 4,294,967,295 sectors (2 TiB minus 512 bytes). ARC skips non-CD ATAPI devices including the internal Zip.

### Build the boot stick

Run from `arcpart/` with hfsutils installed. Supply a new output filename. Omit `--installer` for a firmware-only 4 MiB image.

```sh
out=$(mktemp -d)
tools/stage.sh "$out"
python tools/boot_usb.py "$out" "$out/arcpart.img" --installer "$HOME/Documents/maciNTosh-releases/local/nt_arcfw_mac99_usb_installer.img"
```

The HFS boot volume stays at APM partition 2. Partition 3 reserves sectors 6144–8191 for 13 backup attempts. The optional FAT16 installer stays at sector 8192 with its original MBR entry. ARC requires a USB boot and a single matching recovery partition with working SCSI cache synchronization or verified write-through operation. If SYNCHRONIZE CACHE returns invalid opcode (05/20/00), ARC requires a complete MODE SENSE(6) caching page with write caching disabled. It still reads back and compares every backup write.

If a transfer fails, record the sector and preserve the stick. ARC never resumes an interrupted install automatically. Inspect the latest backup on a raw image with `python tools/recovery.py arcpart.img`. Each 149-sector slot holds the original header at offset 1, metadata at 2–99, the readback manifest at 100–147 and progress at 148. Keep an archive before reflashing a full stick.

## Plan a replacement

Press **L** on a readable, supported disk. **Space on Windows NT switches between ARC hybrid and plain APM**. The title shows the active layout. Select at least one volume to continue. Switching modes keeps the other presets and their sizes intact.

- **ARC hybrid** starts with Windows NT enabled at 4 GiB or the largest size that fits, whichever is smaller. NT is limited to 8030 MiB. This mode reserves 1 MiB for boot support and 32 MiB for ARC System.
- **Plain APM** reserves sector 0 for the driver descriptor and sectors 1–63 for the Apple partition map. The first volume starts at sector 64, or sector 832 with Mac OS 9 enabled. The latter reserves two 128-sector ATA driver slots and 512 sectors for patches. No MBR, backup MBR, NT boot volume or ARC System is planned. Disks too small for NT start in this mode.

| Screen | Keys |
| --- | --- |
| Layout | Up and Down select a preset. Space toggles a preset. Left and Right adjust by 1 GiB within the limits. S opens exact size entry. Z undoes up to 16 edits. Enter accepts the draft. Esc cancels edits. |
| Exact size | Type a number with G or M in either case. Tab converts between units. Enter accepts the displayed MiB value. Esc cancels. |
| Preview | L reopens the draft. Z undoes the last acceptance. Esc discards the plan. R compares current and proposed sector ranges. |
| Review | Up and Down scroll current ranges. Esc returns to preview. When launched from Partition editor, Enter sends the plan to ARC for validation. |

For example, `12G` means 12,288 MiB and `512M` means 512 MiB. GiB amounts round to the nearest whole MiB after checking the limits. MiB input must be integral. Re-enabling a preset restores its size up to the available space. On an exact-fit hybrid, the final optional partition leaves four sectors for Apple_Free. Plain APM keeps the full requested size and lists any remaining sectors as Apple_Free, even below 1 MiB. The preview shows inclusive sector endpoints.

### Optional presets

Combine presets in either mode. The sizes below are starting values, capped by available space. ARC leaves these volumes for their installers to format. It clears the two HFS header locations in each Mac volume. Linux and OpenBSD receive map entries only.

| Preset | Initial size | Proposed APM entries |
| --- | --- | --- |
| Mac OS 9 | 1 GiB | One Apple_HFS volume |
| Mac OS X | 4 GiB | One Apple_HFS volume for the installer to format as HFS+ |
| Shared data | 1 GiB | One Apple_HFS volume |
| Linux | 8 GiB root | A 1 MiB Apple_Bootstrap, then root and 1 GiB swap as Apple_UNIX_SVR2. The size field controls root alone. |
| OpenBSD/macppc | 8 GiB | One OpenBSD entry. The installer manages the disklabel inside it. |

The OpenBSD entry follows [macppc pdisk](https://github.com/openbsd/src/blob/master/sbin/pdisk/partition_map.c). The [OpenBSD boot instructions](https://www.openbsd.org/macppc.html) describe a separate HFS or HFS+ bootloader requirement. The preview does not assume the ARC boot volume can host those files.

**Use matching firmware and arcpart.exe.** Request version 4 carries an explicit Mac preservation flag. Preserved partitions appear in the reviewed ranges and are excluded from the list of new volumes. ARC checks role groups, disk identity, required payloads and sector ranges before reporting the plan. Older firmware can only simulate these layouts with the new executable.

## Workspace

| Crate | What it is |
| --- | --- |
| `disk` | `no_std` reader for the MBR, Apple driver descriptor and Apple partition map, ARC hybrid recognition, the fresh-layout calculator and the request record handed to ARC. |
| `ui` | `no_std` screens, keys, baked Liberation Sans glyphs and the framebuffer rules. |
| `arcpart` | `arcpart.exe` for `powerpcle-pc-windows-msvc`. Firmware calls, disk discovery, blitting. |
| `host` | Linux harness: `inspect` and `render` against image files, read-only. |

## Screen sizes

Arcpart uses the framebuffer ARC supplies. At 1024×768 it draws edge to edge with 18 px body text, 16 px labels, a wider inspector and a Size column for both current and proposed ranges. Larger displays center the 1024×768 screen. The 800×600 and 640×480 layouts keep their original fonts.

## Build and test

```sh
cargo nextest run                 # disk + ui + host on Linux
cargo nextest run --run-ignored all   # adds the part-tables cross-check on ~/Documents images
tools/plan_test.sh                # ARC's C layout calculator against the same table
cargo run -p host -- inspect disk.img
cargo run -p host -- render -o shot.png -k down,enter,m disk.img [more.img ...]
cargo run -p host -- render --size 1024x768 -o review.png -k l,s,1,g,enter,down,space,s,5,1,2,m,enter,enter,r disk.img
cargo +nt-ppc build -p arcpart --target powerpcle-pc-windows-msvc --release
```

## Run it in QEMU

`tools/stage.sh <dir>` rebuilds stage2 and `arcpart.exe`, puts the exe into a copy of `drivers.img` and writes `<dir>/boot.iso` from a copy of the local release ISO. The scripts then boot private disk copies with a write trace (`ide_sector_write`, `blk_co_pwritev`):

| Script | Checks |
| --- | --- |
| `tools/smoke_planner.py` | Replays the same edits on Linux and QEMU with USB input. Compares screenshots except for the launch-specific review hint, checks the write trace and compares the disk byte for byte. Inspect `validation.png` and `cancel.png` for the ARC responses. |
| `tools/smoke_viewer.py` | Viewer screens, Esc back to ARC, a second launch, zero writes, disk byte-identical. |
| `tools/smoke_multi.py` | Two IDE disks and a USB disk, Tab between them, zero writes. |
| `tools/smoke_setup_after.py` | NT Setup still boots and reads `drivers.img` after arcpart ran. |
| `tools/smoke_setup_menu.py` | At 128 MiB: the old repartitioner and boot updater still open and cancel, and the shipping build reports nothing submitted. |
| `tools/smoke_handoff.py` | Firmware setup, then Partition editor, with `ARCPART_FEATURES=handoff-test`: a valid request, cancel, and each malformed request ARC must refuse. |
| `tools/trace_control.py` | Positive control: a repaired backup MBR shows up in the trace. |

Run each with `uv run tools/<script>.py <dir>` after staging into the same `<dir>`. Use `uv run tools/smoke_planner.py <dir> --size 1024x768` for the full-size QEMU replay. Add `--plain` to test Mac OS 9, Linux and OpenBSD without NT, or `--presets` to test Mac OS X, Linux and OpenBSD with NT. Both use small test sizes. The default is 800×600.

### Exercise the writer on disposable images

Run from this directory with `qemu-system-ppc-nt`, `uv` and `tesseract` with English data. Use a short path for QMP sockets. The scripts expect two local ISOs.

- `tools/stage.sh` reads `~/Documents/maciNTosh-releases/local/nt_arcfw_mac99_local.iso`.
- `tools/vm.py` attaches `~/Documents/Microsoft-Windows-NT-4.0-Workstation-PowerPC.iso` as the NT installation CD.

```sh
out=$(mktemp -d)
ARCPART_QEMU_TEST=1 ARCPART_FEATURES=handoff-test tools/stage.sh "$out"
uv run tools/smoke_writer.py "$out"
```

The test firmware builds in a separate tree. Keep this ISO off physical machines. Each case gets its own boot ISO, raw IDE disk, initial copy, monitor socket, screenshots and write trace. The editor path requires a disposable image marker in sector 63. ARC checks the reviewed target, asks for **Y** to replace all partitions and rechecks capacity and the sectors 0–64 fingerprint on the reopened disk. The map write consumes the marker.

Pass case names after the output directory to run a subset, for example `ntfs max mixed classic plain linux`. The 2049 MiB NTFS case checks that cleanup writes only sectors 4263938 and 5312510 on the 4 GiB test disk. The 8030 MiB case crosses 8 GiB and leaves four free sectors. The handoff fixtures exercise 54 and 55 volumes, an oversized NT request and invalid submissions.

The runner waits for firmware prompts on both sides of HFS cleanup. It checks the ordered IDE and block requests, including duplicates, then checks the raw metadata, boot files, driver checksums, FAT16 and NTFS structures, Rust parser output and unchanged bytes after QEMU exits. A successful NT-only write runs before any zero-write cases. A failed case leaves its directory in place for inspection.

### Test recovery on disposable images

```sh
out=$(mktemp -d)
ARCPART_RECOVERY_TEST=1 tools/stage.sh "$out"
uv run tools/smoke_recovery.py "$out"
uv run tools/smoke_recovery.py "$out" --reset
uv run tools/smoke_recovery.py "$out" --large
uv run tools/smoke_recovery.py "$out" --preserve
```

Use this test build only in QEMU. It accepts an emulated optical boot with a QEMU IDE target and pauses after the first IDE write. The script uses a disposable USB image, interrupts the first attempt, then retries with the original MBR and checks that the earlier backup survived. It compares the recorded CRCs to disk contents and the ordered sector list to the IDE trace. It also exercises cancellation, conflicting tail metadata and a deliberately damaged NTFS sector.

The `--preserve` run starts with HFS and HFSX records, checks opaque record bytes and partition contents, and verifies that every traced write stays inside the ARC prefix.

The `--reset` run starts with overlapping MBR entries on a sparse 512 GB disk, rejects the ordinary erase key and checks the new NT, Mac OS 9, OS X and free ranges.

The `--large` run uses a sparse 160 GiB disk and a 128 GiB Mac volume after NT. It checks the final sector for conflicting metadata and requires a traced write above the LBA28 boundary.

The 4 GiB recovery test with 3039 MiB NT and 1024 MiB Mac OS 9 matched all 9716 IDE sector writes. Interrupting after the backup MBR write left sectors 0–63 unchanged. ARC reported the interrupted operation after reboot. A completed run passed the reboot check and a copy with damage at sector 2048 failed at that sector. Some QEMU boots did not enumerate the IDE disk under concurrent load. Check the device list before interpreting a failed replay.

### Compatibility checks

With a disposable copy of the 2048 MiB NT layout with a free tail attached, NT 4.0 Setup from CD reached the OEM computer list in QEMU. ARC's Mac reboot option hid the MBR. The next ARC boot restored the original image byte for byte.

Mac OS 9.2.2 Drive Setup reported the following capacities with the MBR hidden. The legacy copy changed the declared counts in entries 1–9 to eight while retaining the ninth free record.

| NT-only image | Declared entries | Total capacity |
| --- | --- | --- |
| Corrected free tail | 9 | 4096 MB |
| Legacy free tail | 8 | 4096 MB |
| Exact fit | 8 | 2081 MB |

All three showed the 256 KB Windows NT HFS boot volume. The NT and ARC System ranges were unchanged after inspection. These checks did not install an OS. The OS X installer comparison, Linux and OpenBSD installer behavior and physical writes remain unverified.

## Launching

- **Run a program:** `multi(5)disk(0)fdisk(0)\arcpart.exe` on the current firmware. Supports viewing and simulation without submission.
- **Run firmware setup, then Partition editor:** ARC builds the path from the ramdisk's controller key and passes a request buffer. After explicit submission from Review, ARC independently recomputes the ranges and reports whether they match. Eligible USB boots offer the backup and confirmation workflow above. Cancelling leaves the request empty.

## Firmware changes this needed

- `arcload.c`: accepts standard PE images (lld-link output), takes the entry point as an RVA, zero-fills section tails such as `.bss`, and frees a program's memory when it returns so it can be launched again. The raw COFF path (SETUPLDR) is unchanged.
- `arcconfig.c`: the drivers.img ramdisk reports 512-byte sectors, so ARC can open files on it.
- `arcplan.c`, `arcpartreq.h`, `arcpart.c`, `fwsetup.c`: the Partition editor entry, shared sector plan, request checks and submission to the firmware writer.
- `arcrecovery.c` verifies disk identity, manages the off-target backup, records expected CRCs for every formatter write and checks the disk again on reopening the editor.
- `arcfs.c` generates both maps from the validated plan, formats ARC System as FAT16 and formats NT as NTFS above 2048 MiB. At or below 2048 MiB it clears the first sector for Setup. Plain APM skips all NT payloads.

## Not verified on hardware

The Sawtooth USB boot-path check, Zip filtering, USB recovery writes and physical IDE initialization still need a spare-drive test. Framebuffer byte order and stride on a real Rage 128 or GeForce, the USB keyboard, USB disk numbering with two or more sticks, and stack use are only tested in QEMU. The `nt-ppc` toolchain has no clippy, so the `arcpart` crate itself is not linted.
