// SPDX-License-Identifier: GPL-2.0-only
use crate::hw::{
	CMD_IDENTIFY, CMD_IDENTIFY_PACKET, CMD_INIT_DEV_PARAMS, CMD_SET_FEATURES, CMD_SET_MULTIPLE,
	CTL_NIEN, CTL_SRST, ChannelTiming, ControllerKind, DEV_BASE, DEV_LBA, DEV_SLAVE,
	FEAT_SET_XFER_MODE, IdeRegs, REG_COMMAND, REG_DEV_CTRL, REG_DEVICE, REG_FEATURES, REG_LBA_HIGH,
	REG_LBA_LOW, REG_LBA_MID, REG_SECTOR_COUNT, REG_STATUS, STAT_DRQ, STAT_ERR, TransferMode,
};
use nt4_drv::dbg_println;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
	None,
	Ata,
	Atapi,
}

#[derive(Clone, Copy, Debug)]
pub struct DriveInfo {
	pub kind: DeviceKind,
	pub target: u8,
	pub lba: bool,
	pub lba48: bool,
	pub removable: bool,
	pub int_drq: bool,
	pub atapi_16byte: bool,
	pub total_sectors: u64,
	pub cyls: u16,
	pub heads: u16,
	pub spt: u16,
	pub multi_sectors: u8,
	pub pio_mode: u8,
	pub dma_mode: Option<TransferMode>,
	pub dma_enabled: bool,
	pub timing: ChannelTiming,
	pub model: [u8; 40],
	pub revision: [u8; 8],
}

impl DriveInfo {
	#[must_use]
	pub const fn empty(target: u8, controller: ControllerKind) -> Self {
		Self {
			kind: DeviceKind::None,
			target,
			lba: false,
			lba48: false,
			removable: false,
			int_drq: false,
			atapi_16byte: false,
			total_sectors: 0,
			cyls: 0,
			heads: 0,
			spt: 0,
			multi_sectors: 1,
			pio_mode: 0,
			dma_mode: None,
			dma_enabled: false,
			timing: ChannelTiming::safe_default(controller),
			model: [b' '; 40],
			revision: [b' '; 8],
		}
	}

	#[must_use]
	pub const fn is_present(&self) -> bool {
		!matches!(self.kind, DeviceKind::None)
	}
}

/// Decodes byte-swapped ATA IDENTIFY ASCII strings into `dst`.
pub fn decode_ata_string(words: &[u16], dst: &mut [u8]) {
	let mut out = 0usize;
	for &w in words {
		if out >= dst.len() {
			break;
		}
		let hi = (w >> 8) as u8;
		let lo = w as u8;
		dst[out] = if (0x20..=0x7E).contains(&hi) {
			hi
		} else {
			b' '
		};
		out += 1;
		if out < dst.len() {
			dst[out] = if (0x20..=0x7E).contains(&lo) {
				lo
			} else {
				b' '
			};
			out += 1;
		}
	}
	while out < dst.len() {
		dst[out] = b' ';
		out += 1;
	}
}

/// Picks the best supported PIO mode and (if `allow_dma`) MWDMA/UDMA mode from
/// a 256-word IDENTIFY block and controller capabilities.
#[must_use]
pub fn pick_transfer_modes(
	controller: ControllerKind,
	id: &[u16; 256],
	allow_dma: bool,
) -> (u8, Option<TransferMode>) {
	let pio_mode = if (id[53] & 0x0002) != 0 {
		if (id[64] & 0x0002) != 0 {
			4
		} else if (id[64] & 0x0001) != 0 {
			3
		} else {
			2
		}
	} else {
		((id[51] >> 8) as u8).min(2)
	};

	if !allow_dma || (id[49] & (1 << 8)) == 0 {
		return (pio_mode, None);
	}

	// Check 80-conductor cable via IDENTIFY word 93 bit 13 (CBLID).
	let cable_80 = (id[93] & 0x2000) != 0;
	let max_udma: Option<u8> = match controller {
		ControllerKind::OHare | ControllerKind::Heathrow | ControllerKind::KeyLargoAta3 => None,
		ControllerKind::KeyLargoAta4 => Some(if cable_80 { 4 } else { 2 }),
		ControllerKind::KauaiAta6 => Some(if cable_80 { 5 } else { 2 }),
		ControllerKind::ShastaAta6 => Some(if cable_80 { 6 } else { 2 }),
	};

	if let Some(cap) = max_udma
		&& (id[53] & 0x0004) != 0
	{
		let udma_mask = id[88] & 0x00FF;
		for mode in (0..=cap).rev() {
			if (udma_mask & (1u16 << mode)) != 0 {
				return (pio_mode, Some(TransferMode::UDma(mode)));
			}
		}
	}

	let mwdma_mask = id[63] & 0x0007;
	for mode in (0..=2u8).rev() {
		if (mwdma_mask & (1u16 << mode)) != 0 {
			return (pio_mode, Some(TransferMode::MwDma(mode)));
		}
	}

	(pio_mode, None)
}

/// Parses a 256-word `IDENTIFY DEVICE` (0xEC) response into `DriveInfo`.
#[must_use]
pub fn parse_identify_ata(
	target: u8,
	controller: ControllerKind,
	id: &[u16; 256],
	allow_dma: bool,
) -> DriveInfo {
	let mut info = DriveInfo::empty(target, controller);
	info.kind = DeviceKind::Ata;
	info.removable = (id[0] & 0x0080) != 0;
	info.lba = (id[49] & (1 << 9)) != 0;
	info.cyls = id[1];
	info.heads = id[3];
	info.spt = id[6];

	let lba28 = u32::from(id[60]) | (u32::from(id[61]) << 16);
	let lba48_bit = (id[83] & (1 << 10)) != 0 && (id[83] & 0xC000) == 0x4000;
	let lba48_sectors = u64::from(id[100])
		| (u64::from(id[101]) << 16)
		| (u64::from(id[102]) << 32)
		| (u64::from(id[103]) << 48);

	if lba48_bit && lba48_sectors > 0 {
		info.lba = true;
		info.lba48 = true;
		info.total_sectors = lba48_sectors.max(u64::from(lba28));
	} else if info.lba && lba28 > 0 {
		info.total_sectors = u64::from(lba28);
	} else {
		info.total_sectors = u64::from(info.cyls) * u64::from(info.heads) * u64::from(info.spt);
	}

	let max_multi = (id[47] & 0x00FF) as u8;
	info.multi_sectors = if max_multi >= 16 {
		16
	} else if max_multi > 1 {
		max_multi
	} else {
		1
	};

	let (pio, dma) = pick_transfer_modes(controller, id, allow_dma);
	info.pio_mode = pio;
	info.dma_mode = dma;
	info.timing = ChannelTiming::for_modes(controller, pio, dma);

	decode_ata_string(&id[27..47], &mut info.model);
	decode_ata_string(&id[23..27], &mut info.revision);
	info
}

/// Parses a 256-word `IDENTIFY PACKET DEVICE` (0xA1) response into `DriveInfo`.
#[must_use]
pub fn parse_identify_atapi(target: u8, controller: ControllerKind, id: &[u16; 256]) -> DriveInfo {
	let mut info = DriveInfo::empty(target, controller);
	info.kind = DeviceKind::Atapi;
	info.removable = (id[0] & 0x0080) != 0;
	// Word 0 bits 6:5 == 1 indicates interrupt-DRQ for PACKET command.
	info.int_drq = ((id[0] >> 5) & 0x03) == 1;
	// Word 0 bits 1:0 == 1 indicates 16-byte CDBs (0 = 12-byte).
	info.atapi_16byte = (id[0] & 0x03) == 1;
	let (pio, _) = pick_transfer_modes(controller, id, false);
	info.pio_mode = pio;
	info.timing = ChannelTiming::for_modes(controller, pio, None);
	decode_ata_string(&id[27..47], &mut info.model);
	decode_ata_string(&id[23..27], &mut info.revision);
	info
}

/// Encoded ATA register writes for a read/write/verify command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Taskfile {
	pub lba48: bool,
	pub device: u8,
	pub count_hi: u8,
	pub lba3: u8,
	pub lba4: u8,
	pub lba5: u8,
	pub count_lo: u8,
	pub lba0: u8,
	pub lba1: u8,
	pub lba2: u8,
}

/// Builds a taskfile for an ATA block transfer (`lba`, `sectors`). Uses LBA48
/// whenever the drive supports it and the request crosses the 28-bit boundary
/// (`0x0FFF_FFFF`) or exceeds 256 sectors; falls back to CHS if LBA is absent.
#[must_use]
pub fn encode_taskfile(drive: &DriveInfo, lba: u64, sectors: u32) -> Taskfile {
	let dev_bit = if drive.target != 0 { DEV_SLAVE } else { 0 };
	let need_lba48 =
		drive.lba48 && (lba.saturating_add(u64::from(sectors)) > 0x0FFF_FFFF || sectors > 256);

	if need_lba48 {
		Taskfile {
			lba48: true,
			device: DEV_LBA | dev_bit,
			count_hi: (sectors >> 8) as u8,
			lba3: (lba >> 24) as u8,
			lba4: (lba >> 32) as u8,
			lba5: (lba >> 40) as u8,
			count_lo: sectors as u8,
			lba0: lba as u8,
			lba1: (lba >> 8) as u8,
			lba2: (lba >> 16) as u8,
		}
	} else if drive.lba {
		// In LBA28, sector count 0 encodes 256 sectors.
		let cnt = if sectors >= 256 { 0 } else { sectors as u8 };
		Taskfile {
			lba48: false,
			device: DEV_BASE | DEV_LBA | dev_bit | (((lba >> 24) as u8) & 0x0F),
			count_hi: 0,
			lba3: 0,
			lba4: 0,
			lba5: 0,
			count_lo: cnt,
			lba0: lba as u8,
			lba1: (lba >> 8) as u8,
			lba2: (lba >> 16) as u8,
		}
	} else {
		let spt = u64::from(drive.spt.max(1));
		let heads = u64::from(drive.heads.max(1));
		let sector = (lba % spt) + 1;
		let tmp = lba / spt;
		let head = tmp % heads;
		let cyl = tmp / heads;
		let cnt = if sectors >= 256 { 0 } else { sectors as u8 };
		Taskfile {
			lba48: false,
			device: DEV_BASE | dev_bit | ((head as u8) & 0x0F),
			count_hi: 0,
			lba3: 0,
			lba4: 0,
			lba5: 0,
			count_lo: cnt,
			lba0: sector as u8,
			lba1: cyl as u8,
			lba2: (cyl >> 8) as u8,
		}
	}
}

/// Writes `tf` and `cmd` to `regs` (caller must already have checked `!BSY`).
pub fn issue_taskfile(regs: IdeRegs, tf: &Taskfile, features: u8, cmd: u8) {
	regs.write8(REG_DEVICE, tf.device);
	regs.delay_400ns();
	if tf.lba48 {
		regs.write8(REG_FEATURES, 0);
		regs.write8(REG_SECTOR_COUNT, tf.count_hi);
		regs.write8(REG_LBA_LOW, tf.lba3);
		regs.write8(REG_LBA_MID, tf.lba4);
		regs.write8(REG_LBA_HIGH, tf.lba5);
	}
	regs.write8(REG_FEATURES, features);
	regs.write8(REG_SECTOR_COUNT, tf.count_lo);
	regs.write8(REG_LBA_LOW, tf.lba0);
	regs.write8(REG_LBA_MID, tf.lba1);
	regs.write8(REG_LBA_HIGH, tf.lba2);
	regs.write8(REG_COMMAND, cmd);
}

/// Quick check whether an IDE channel has live registers before spending time
/// probing devices.
#[must_use]
pub fn channel_responds(regs: IdeRegs) -> bool {
	regs.write8(REG_DEVICE, DEV_BASE);
	regs.write8(REG_LBA_MID, 0xAA);
	if regs.read8(REG_LBA_MID) == 0xAA {
		return true;
	}
	regs.write8(REG_DEVICE, DEV_BASE | DEV_SLAVE);
	regs.write8(REG_LBA_MID, 0xAA);
	regs.read8(REG_LBA_MID) == 0xAA
}

/// Performs an ATA software reset on the channel (interrupts masked if `nien`).
pub fn soft_reset_channel(regs: IdeRegs, nien: bool) {
	let base_ctl = if nien { CTL_NIEN } else { 0 };
	regs.write8(REG_DEV_CTRL, base_ctl | CTL_SRST);
	IdeRegs::stall_us(20);
	regs.write8(REG_DEV_CTRL, base_ctl);
	IdeRegs::stall_us(2000);
	let _ = regs.wait_not_busy(2_000_000);
}

/// Issues `SET FEATURES (0x03)` to configure PIO or DMA transfer mode on
/// `drive`.
fn set_transfer_mode(regs: IdeRegs, target: u8, mode: TransferMode) -> bool {
	let dev_bit = if target != 0 { DEV_SLAVE } else { 0 };
	regs.write8(REG_DEVICE, DEV_BASE | dev_bit);
	regs.delay_400ns();
	if regs.wait_not_busy(500_000).is_err() {
		return false;
	}
	regs.write8(REG_FEATURES, FEAT_SET_XFER_MODE);
	regs.write8(REG_SECTOR_COUNT, mode.ata_mode_code());
	regs.write8(REG_COMMAND, CMD_SET_FEATURES);
	regs.delay_400ns();
	match regs.wait_not_busy(500_000) {
		Ok(st) => {
			let _ = regs.read8(REG_STATUS);
			(st & STAT_ERR) == 0
		}
		Err(_) => false,
	}
}

/// Programs multi-sector PIO (`SET MULTIPLE MODE`) and legacy CHS parameters if
/// needed.
pub fn configure_drive(regs: IdeRegs, drive: &mut DriveInfo, has_dbdma: bool) {
	if !drive.is_present() {
		return;
	}

	let dev_bit = if drive.target != 0 { DEV_SLAVE } else { 0 };
	regs.write8(REG_DEV_CTRL, CTL_NIEN);
	regs.apply_timing(drive.timing, false);

	if matches!(drive.kind, DeviceKind::Ata) {
		// Initialize legacy CHS geometry for drives without LBA.
		if !drive.lba && drive.heads > 0 && drive.spt > 0 {
			regs.write8(
				REG_DEVICE,
				DEV_BASE | dev_bit | ((drive.heads as u8).saturating_sub(1) & 0x0F),
			);
			regs.write8(REG_SECTOR_COUNT, drive.spt as u8);
			regs.write8(REG_COMMAND, CMD_INIT_DEV_PARAMS);
			let _ = regs.wait_not_busy(500_000);
			let _ = regs.read8(REG_STATUS);
		}

		// Negotiate SET MULTIPLE MODE for faster PIO fallback.
		if drive.multi_sectors > 1 {
			regs.write8(REG_DEVICE, DEV_BASE | dev_bit);
			regs.delay_400ns();
			regs.write8(REG_SECTOR_COUNT, drive.multi_sectors);
			regs.write8(REG_COMMAND, CMD_SET_MULTIPLE);
			regs.delay_400ns();
			let ok = matches!(regs.wait_not_busy(500_000), Ok(st) if (st & STAT_ERR) == 0);
			let _ = regs.read8(REG_STATUS);
			if !ok {
				drive.multi_sectors = 1;
			}
		}

		// Negotiate DMA transfer mode if DBDMA is mapped and drive supports it.
		if has_dbdma && let Some(mode) = drive.dma_mode {
			if set_transfer_mode(regs, drive.target, mode) {
				drive.dma_enabled = true;
			} else {
				drive.dma_enabled = false;
				drive.timing = ChannelTiming::for_modes(regs.kind, drive.pio_mode, None);
			}
		}
	}

	regs.apply_timing(drive.timing, false);
}

/// Probes target `0` (master) and target `1` (slave) on `regs` using IDENTIFY
/// and IDENTIFY PACKET DEVICE. Returns `true` if at least one drive was found.
pub fn probe_devices(regs: IdeRegs, has_dbdma: bool, drives: &mut [DriveInfo; 2]) -> bool {
	// Mask IRQs while probing so IDENTIFY doesn't trigger spurious interrupts.
	regs.write8(REG_DEV_CTRL, CTL_NIEN);
	let safe = ChannelTiming::safe_default(regs.kind);
	regs.apply_timing(safe, false);

	let mut found_any = false;
	for target in 0..2u8 {
		drives[target as usize] = DriveInfo::empty(target, regs.kind);
		let dev_bit = if target != 0 { DEV_SLAVE } else { 0 };

		regs.write8(REG_DEVICE, DEV_BASE | dev_bit);
		regs.delay_400ns();

		let st0 = regs.read8(REG_STATUS);
		// 0xFF = floating bus, 0x7F = KeyLargo unpopulated pull-down on DD7.
		if st0 == 0xFF || st0 == 0x7F {
			continue;
		}
		if regs.wait_not_busy(500_000).is_err() {
			continue;
		}

		// Clear signature registers before IDENTIFY so a missing slave cannot
		// inherit master's ATAPI signature.
		regs.write8(REG_SECTOR_COUNT, 0);
		regs.write8(REG_LBA_LOW, 0);
		regs.write8(REG_LBA_MID, 0);
		regs.write8(REG_LBA_HIGH, 0);
		regs.write8(REG_COMMAND, CMD_IDENTIFY);
		regs.delay_400ns();

		let st = match regs.wait_not_busy(500_000) {
			Ok(s) => s,
			Err(_) => continue,
		};
		if st == 0x00 || st == 0xFF || st == 0x7F {
			continue;
		}

		let mut id = [0u16; 256];
		let is_ata = if (st & STAT_ERR) == 0 && (st & STAT_DRQ) != 0 {
			true
		} else {
			// Check for ATAPI signature left by aborted IDENTIFY.
			let mid = regs.read8(REG_LBA_MID);
			let hi = regs.read8(REG_LBA_HIGH);
			if !((mid == 0x14 && hi == 0xEB) || (mid == 0x69 && hi == 0x96)) {
				continue;
			}
			regs.write8(REG_DEVICE, DEV_BASE | dev_bit);
			regs.delay_400ns();
			regs.write8(REG_COMMAND, CMD_IDENTIFY_PACKET);
			if regs.wait_drq(500_000).is_err() {
				continue;
			}
			false
		};

		regs.read_data_words(&mut id);
		let _ = regs.read8(REG_STATUS);

		let mut info = if is_ata {
			parse_identify_ata(target, regs.kind, &id, has_dbdma)
		} else {
			parse_identify_atapi(target, regs.kind, &id)
		};

		// Sanity-check IDENTIFY isn't all zeros or all 0xFFFF.
		if id[0] == 0 && id[27] == 0 && info.total_sectors == 0 {
			continue;
		}

		configure_drive(regs, &mut info, has_dbdma);
		let model_str = core::str::from_utf8(&info.model).unwrap_or("?").trim();
		dbg_println!(
			"[atapimio] target {}: {:?} \"{}\" sectors={} lba48={} dma={:?} enabled={} multi={}",
			target,
			info.kind,
			model_str,
			info.total_sectors,
			info.lba48,
			info.dma_mode,
			info.dma_enabled,
			info.multi_sectors
		);
		drives[target as usize] = info;
		found_any = true;
	}

	found_any
}
