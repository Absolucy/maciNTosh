// SPDX-License-Identifier: GPL-2.0-only
use crate::{
	ata::{
		DeviceKind, DriveInfo, configure_drive, encode_taskfile, issue_taskfile, soft_reset_channel,
	},
	hw::{
		CMD_FLUSH_CACHE, CMD_FLUSH_CACHE_EXT, CMD_PACKET, CMD_READ_DMA, CMD_READ_DMA_EXT,
		CMD_READ_MULTIPLE, CMD_READ_MULTIPLE_EXT, CMD_READ_SECTORS, CMD_READ_SECTORS_EXT,
		CMD_READ_VERIFY, CMD_READ_VERIFY_EXT, CMD_WRITE_DMA, CMD_WRITE_DMA_EXT, CMD_WRITE_MULTIPLE,
		CMD_WRITE_MULTIPLE_EXT, CMD_WRITE_SECTORS, CMD_WRITE_SECTORS_EXT, ControllerKind, DEV_BASE,
		DEV_SLAVE, DbdmaEngine, ERR_ABRT, ERR_AMNF, ERR_ICRC, ERR_IDNF, ERR_MC, ERR_MCR, ERR_TK0NF,
		ERR_UNC, IREASON_CD, IREASON_IO, IdeRegs, MAX_DMA_BYTES, REG_ALT_STATUS, REG_COMMAND,
		REG_DEV_CTRL, REG_DEVICE, REG_ERROR, REG_FEATURES, REG_LBA_HIGH, REG_LBA_MID,
		REG_SECTOR_COUNT, REG_STATUS, STAT_BSY, STAT_DF, STAT_DRQ, STAT_ERR,
	},
};
use core::{ffi::c_void, ptr, slice};
use nt4_drv::{
	dbg_println,
	sys::{
		BOOLEAN,
		scsi::{
			DIRECT_ACCESS_DEVICE, INQUIRYDATABUFFERSIZE, SCSI_ADSENSE_ILLEGAL_BLOCK,
			SCSI_ADSENSE_ILLEGAL_COMMAND, SCSI_ADSENSE_INVALID_CDB, SCSI_ADSENSE_MEDIUM_CHANGED,
			SCSI_ADSENSE_NO_MEDIA_IN_DEVICE, SCSI_ADSENSE_NO_SENSE, SCSI_ADSENSE_SEEK_ERROR,
			SCSI_ADSENSE_TRACK_ERROR, SCSI_NOTIFICATION_TYPE, SCSI_REQUEST_BLOCK,
			SCSI_SENSE_ABORTED_COMMAND, SCSI_SENSE_HARDWARE_ERROR, SCSI_SENSE_ILLEGAL_REQUEST,
			SCSI_SENSE_MEDIUM_ERROR, SCSI_SENSE_NOT_READY, SCSI_SENSE_UNIT_ATTENTION,
			SCSIOP_INQUIRY, SCSIOP_MEDIUM_REMOVAL, SCSIOP_MODE_SELECT, SCSIOP_MODE_SELECT10,
			SCSIOP_MODE_SENSE, SCSIOP_MODE_SENSE10, SCSIOP_READ, SCSIOP_READ_CAPACITY,
			SCSIOP_READ6, SCSIOP_REQUEST_SENSE, SCSIOP_REZERO_UNIT, SCSIOP_SEEK, SCSIOP_SEEK6,
			SCSIOP_START_STOP_UNIT, SCSIOP_SYNCHRONIZE_CACHE, SCSIOP_TEST_UNIT_READY,
			SCSIOP_VERIFY, SCSIOP_WRITE, SCSIOP_WRITE_VERIFY, SCSIOP_WRITE6,
			SCSISTAT_CHECK_CONDITION, SCSISTAT_GOOD, SENSE_BUFFER_SIZE, SP_UNTAGGED,
			SRB_FLAGS_DATA_IN, SRB_FLAGS_DATA_OUT, SRB_FLAGS_DISABLE_AUTOSENSE,
			SRB_FUNCTION_ABORT_COMMAND, SRB_FUNCTION_CLAIM_DEVICE, SRB_FUNCTION_EXECUTE_SCSI,
			SRB_FUNCTION_FLUSH, SRB_FUNCTION_RELEASE_DEVICE, SRB_FUNCTION_RESET_BUS,
			SRB_FUNCTION_SHUTDOWN, SRB_STATUS_AUTOSENSE_VALID, SRB_STATUS_BAD_FUNCTION,
			SRB_STATUS_BUS_RESET, SRB_STATUS_BUSY, SRB_STATUS_ERROR, SRB_STATUS_INVALID_REQUEST,
			SRB_STATUS_SELECTION_TIMEOUT, SRB_STATUS_SUCCESS, ScsiPortCompleteRequest,
			ScsiPortNotification,
		},
	},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IoPhase {
	Idle,
	AtaDma { is_write: bool },
	AtaPioRead,
	AtaPioWrite,
	AtaNoData,
	AtapiSendPacket,
	AtapiData,
	AtapiAutoSense,
}

pub struct AdapterExt {
	pub regs: IdeRegs,
	pub dbdma: Option<DbdmaEngine>,
	pub drives: [DriveInfo; 2],
	pub active_srb: *mut SCSI_REQUEST_BLOCK,
	pub phase: IoPhase,
	pub xfer_offset: usize,
	pub xfer_rem_sectors: u32,
	pub xfer_block_sectors: u32,
	pub pending_packet: [u8; 16],
	pub pending_packet_len: usize,
	pub mode_sense_6_to_10: bool,
	pub mode_select_6_to_10: bool,
	pub mode_buf_len: usize,
	pub mode_buf: [u8; 264],
	pub autosense_offset: usize,
	pub autosense_len: usize,
	pub dma_errors: [u8; 2],
	pub last_target: u8,
	pub dma_transfers: u32,
	pub pio_transfers: u32,
}

impl AdapterExt {
	#[must_use]
	pub const fn empty(kind: ControllerKind) -> Self {
		Self {
			regs: IdeRegs {
				base: ptr::null_mut(),
				kind,
			},
			dbdma: None,
			drives: [DriveInfo::empty(0, kind), DriveInfo::empty(1, kind)],
			active_srb: ptr::null_mut(),
			phase: IoPhase::Idle,
			xfer_offset: 0,
			xfer_rem_sectors: 0,
			xfer_block_sectors: 1,
			pending_packet: [0; 16],
			pending_packet_len: 0,
			mode_sense_6_to_10: false,
			mode_select_6_to_10: false,
			mode_buf_len: 0,
			mode_buf: [0; 264],
			autosense_offset: 0,
			autosense_len: 0,
			dma_errors: [0; 2],
			last_target: 0xFF,
			dma_transfers: 0,
			pio_transfers: 0,
		}
	}

	fn reset_xfer_state(&mut self) {
		self.active_srb = ptr::null_mut();
		self.phase = IoPhase::Idle;
		self.xfer_offset = 0;
		self.xfer_rem_sectors = 0;
		self.xfer_block_sectors = 1;
		self.pending_packet_len = 0;
		self.mode_sense_6_to_10 = false;
		self.mode_select_6_to_10 = false;
		self.mode_buf_len = 0;
		self.autosense_offset = 0;
		self.autosense_len = 0;
	}

	fn select_timing(&mut self, target: u8, is_dma_read: bool) {
		let drive = &self.drives[target as usize];
		if self.last_target != target || drive.timing.kl66_udma {
			self.regs.apply_timing(drive.timing, is_dma_read);
			self.last_target = target;
		}
	}
}

/// Converts a 10-byte ATAPI `MODE_SENSE10` response into a 6-byte SCSI
/// `MODE_SENSE` response. Returns total bytes written into `dst6`.
#[must_use]
pub fn translate_mode_sense_10_to_6(src10: &[u8], dst6: &mut [u8]) -> usize {
	if src10.len() < 8 || dst6.len() < 4 {
		return 0;
	}
	let len10 = u16::from_be_bytes([src10[0], src10[1]]);
	let len6 = len10.saturating_sub(3).min(255) as u8;
	dst6[0] = len6;
	dst6[1] = src10[2];
	dst6[2] = src10[3];
	dst6[3] = src10[7];

	let payload_avail = src10.len() - 8;
	let payload_cap = dst6.len() - 4;
	let payload_copy = payload_avail.min(payload_cap);
	dst6[4..4 + payload_copy].copy_from_slice(&src10[8..8 + payload_copy]);
	4 + payload_copy
}

/// Converts a 6-byte SCSI `MODE_SELECT` buffer into a 10-byte ATAPI
/// `MODE_SELECT10` buffer. Returns total bytes written into `dst10`.
#[must_use]
pub fn translate_mode_select_6_to_10(src6: &[u8], dst10: &mut [u8]) -> usize {
	if src6.len() < 4 || dst10.len() < 8 {
		return 0;
	}
	dst10[0] = 0;
	dst10[1] = 0;
	dst10[2] = src6[1];
	dst10[3] = src6[2];
	dst10[4] = 0;
	dst10[5] = 0;
	dst10[6] = 0;
	dst10[7] = src6[3];

	let payload = (src6.len() - 4).min(dst10.len() - 8);
	dst10[8..8 + payload].copy_from_slice(&src6[4..4 + payload]);
	8 + payload
}

/// Translates a 6/10/12-byte SCSI CDB into a 12-byte ATAPI packet.
/// Returns `(packet, mode_sense_6_to_10, mode_select_6_to_10)`.
#[must_use]
pub fn build_atapi_packet(cdb: &[u8; 16], cdb_len: usize) -> ([u8; 16], bool, bool) {
	let mut pkt = [0u8; 16];
	match cdb[0] {
		SCSIOP_MODE_SENSE => {
			pkt[0] = SCSIOP_MODE_SENSE10;
			pkt[1] = cdb[1] & 0x1F;
			pkt[2] = cdb[2];
			let alloc_len = u16::from(cdb[4]).saturating_add(4);
			pkt[7] = (alloc_len >> 8) as u8;
			pkt[8] = alloc_len as u8;
			(pkt, true, false)
		}
		SCSIOP_MODE_SELECT => {
			pkt[0] = SCSIOP_MODE_SELECT10;
			pkt[1] = cdb[1] & 0x1F;
			let param_len = u16::from(cdb[4]).saturating_add(4);
			pkt[7] = (param_len >> 8) as u8;
			pkt[8] = param_len as u8;
			(pkt, false, true)
		}
		SCSIOP_READ6 => {
			pkt[0] = SCSIOP_READ;
			pkt[3] = cdb[1] & 0x1F;
			pkt[4] = cdb[2];
			pkt[5] = cdb[3];
			let blocks = if cdb[4] == 0 {
				256u16
			} else {
				u16::from(cdb[4])
			};
			pkt[7] = (blocks >> 8) as u8;
			pkt[8] = blocks as u8;
			(pkt, false, false)
		}
		SCSIOP_WRITE6 => {
			pkt[0] = SCSIOP_WRITE;
			pkt[3] = cdb[1] & 0x1F;
			pkt[4] = cdb[2];
			pkt[5] = cdb[3];
			let blocks = if cdb[4] == 0 {
				256u16
			} else {
				u16::from(cdb[4])
			};
			pkt[7] = (blocks >> 8) as u8;
			pkt[8] = blocks as u8;
			(pkt, false, false)
		}
		_ => {
			let n = cdb_len.min(16);
			pkt[..n].copy_from_slice(&cdb[..n]);
			// Clear LUN bits in byte 1 for ATAPI devices (they ignore or choke
			// on non-zero).
			if n >= 2 {
				pkt[1] &= 0x1F;
			}
			(pkt, false, false)
		}
	}
}

/// Builds a standard 36-byte SCSI `INQUIRY` response for an ATA disk.
pub fn build_ata_inquiry(drive: &DriveInfo, out: &mut [u8]) -> usize {
	let len = out.len().min(INQUIRYDATABUFFERSIZE);
	out[..len].fill(0);
	let mut full = [0u8; INQUIRYDATABUFFERSIZE];
	full[0] = DIRECT_ACCESS_DEVICE;
	full[1] = if drive.removable { 0x80 } else { 0x00 };
	full[2] = 0x02; // SCSI-2
	full[3] = 0x02; // Response data format 2
	full[4] = (INQUIRYDATABUFFERSIZE - 5) as u8;
	full[8..32].copy_from_slice(&drive.model[..24]);
	full[32..36].copy_from_slice(&drive.revision[..4]);
	out[..len].copy_from_slice(&full[..len]);
	len
}

fn fill_sense(srb: &mut SCSI_REQUEST_BLOCK, sense_key: u8, asc: u8, ascq: u8) {
	if (srb.srb_flags & SRB_FLAGS_DISABLE_AUTOSENSE) != 0
		|| srb.sense_info_buffer.is_null()
		|| usize::from(srb.sense_info_buffer_length) < SENSE_BUFFER_SIZE
	{
		return;
	}
	let buf = unsafe {
		slice::from_raw_parts_mut(
			srb.sense_info_buffer.cast::<u8>(),
			usize::from(srb.sense_info_buffer_length),
		)
	};
	buf.fill(0);
	buf[0] = 0x70; // Current error, fixed format
	buf[2] = sense_key & 0x0F;
	buf[7] = (SENSE_BUFFER_SIZE - 8) as u8;
	buf[12] = asc;
	buf[13] = ascq;
	srb.srb_status |= SRB_STATUS_AUTOSENSE_VALID;
}

fn map_ata_error(srb: &mut SCSI_REQUEST_BLOCK, status: u8, err: u8) {
	srb.scsi_status = SCSISTAT_CHECK_CONDITION;
	srb.srb_status = SRB_STATUS_ERROR;

	let (key, asc) = if (status & STAT_DF) != 0 {
		(SCSI_SENSE_HARDWARE_ERROR, SCSI_ADSENSE_NO_SENSE)
	} else if (err & ERR_ICRC) != 0 {
		(SCSI_SENSE_ABORTED_COMMAND, SCSI_ADSENSE_NO_SENSE)
	} else if (err & ERR_UNC) != 0 {
		(SCSI_SENSE_MEDIUM_ERROR, SCSI_ADSENSE_NO_SENSE)
	} else if (err & ERR_MC) != 0 {
		(SCSI_SENSE_UNIT_ATTENTION, SCSI_ADSENSE_MEDIUM_CHANGED)
	} else if (err & ERR_IDNF) != 0 {
		(SCSI_SENSE_ILLEGAL_REQUEST, SCSI_ADSENSE_ILLEGAL_BLOCK)
	} else if (err & ERR_MCR) != 0 {
		(SCSI_SENSE_NOT_READY, SCSI_ADSENSE_NO_MEDIA_IN_DEVICE)
	} else if (err & ERR_ABRT) != 0 {
		(SCSI_SENSE_ABORTED_COMMAND, SCSI_ADSENSE_ILLEGAL_COMMAND)
	} else if (err & ERR_TK0NF) != 0 {
		(SCSI_SENSE_HARDWARE_ERROR, SCSI_ADSENSE_SEEK_ERROR)
	} else if (err & ERR_AMNF) != 0 {
		(SCSI_SENSE_MEDIUM_ERROR, SCSI_ADSENSE_TRACK_ERROR)
	} else {
		(SCSI_SENSE_HARDWARE_ERROR, SCSI_ADSENSE_NO_SENSE)
	};

	fill_sense(srb, key, asc, 0);
}

#[inline]
unsafe fn complete_srb(dev_ext: *mut c_void, srb: *mut SCSI_REQUEST_BLOCK) {
	#[cfg(feature = "diag")]
	crate::probe::completed(dev_ext);
	unsafe {
		ScsiPortNotification(SCSI_NOTIFICATION_TYPE::RequestComplete, dev_ext, srb);
		ScsiPortNotification(SCSI_NOTIFICATION_TYPE::NextRequest, dev_ext);
	}
}

unsafe fn srb_data_slice<'a>(srb: &SCSI_REQUEST_BLOCK) -> &'a [u8] {
	if srb.data_buffer.is_null() || srb.data_transfer_length == 0 {
		&[]
	} else {
		unsafe {
			slice::from_raw_parts(
				srb.data_buffer.cast::<u8>(),
				srb.data_transfer_length as usize,
			)
		}
	}
}

unsafe fn srb_data_slice_mut<'a>(srb: &mut SCSI_REQUEST_BLOCK) -> &'a mut [u8] {
	if srb.data_buffer.is_null() || srb.data_transfer_length == 0 {
		&mut []
	} else {
		unsafe {
			slice::from_raw_parts_mut(
				srb.data_buffer.cast::<u8>(),
				srb.data_transfer_length as usize,
			)
		}
	}
}

fn decode_rw_cdb(cdb: &[u8; 16]) -> Option<(u64, u32)> {
	match cdb[0] {
		SCSIOP_READ6 | SCSIOP_WRITE6 => {
			let lba =
				(u64::from(cdb[1] & 0x1F) << 16) | (u64::from(cdb[2]) << 8) | u64::from(cdb[3]);
			let blocks = if cdb[4] == 0 {
				256u32
			} else {
				u32::from(cdb[4])
			};
			Some((lba, blocks))
		}
		SCSIOP_READ | SCSIOP_WRITE | SCSIOP_WRITE_VERIFY | SCSIOP_VERIFY => {
			let lba = u64::from(u32::from_be_bytes([cdb[2], cdb[3], cdb[4], cdb[5]]));
			let blocks = u32::from(u16::from_be_bytes([cdb[7], cdb[8]]));
			Some((lba, blocks))
		}
		_ => None,
	}
}

fn start_ata_rw(ext: &mut AdapterExt, srb: &mut SCSI_REQUEST_BLOCK, is_write: bool) -> bool {
	let target = srb.target_id;
	let Some((lba, blocks)) = decode_rw_cdb(&srb.cdb) else {
		srb.srb_status = SRB_STATUS_INVALID_REQUEST;
		return false;
	};
	if blocks == 0 {
		srb.srb_status = SRB_STATUS_SUCCESS;
		srb.scsi_status = SCSISTAT_GOOD;
		srb.data_transfer_length = 0;
		return false;
	}

	let byte_len = (blocks as usize).saturating_mul(512);
	if byte_len > srb.data_transfer_length as usize || srb.data_buffer.is_null() {
		srb.srb_status = SRB_STATUS_INVALID_REQUEST;
		return false;
	}

	let drive = ext.drives[target as usize];
	if drive.total_sectors > 0 && lba.saturating_add(u64::from(blocks)) > drive.total_sectors {
		srb.scsi_status = SCSISTAT_CHECK_CONDITION;
		srb.srb_status = SRB_STATUS_ERROR;
		fill_sense(
			srb,
			SCSI_SENSE_ILLEGAL_REQUEST,
			SCSI_ADSENSE_ILLEGAL_BLOCK,
			0,
		);
		return false;
	}

	let tf = encode_taskfile(&drive, lba, blocks);
	if ext.regs.wait_not_busy(500_000).is_err() {
		srb.srb_status = SRB_STATUS_BUSY;
		return false;
	}

	// Prefer DBDMA when enabled on this drive and transfer fits our 64 KiB DMA
	// buffer.
	let use_dma = drive.dma_enabled && byte_len <= MAX_DMA_BYTES && ext.dbdma.is_some();
	if use_dma {
		let data = unsafe { &srb_data_slice(srb)[..byte_len] };
		let prepared = ext
			.dbdma
			.as_ref()
			.is_some_and(|d| d.prepare(is_write, data));
		if prepared {
			ext.select_timing(target, !is_write);
			let cmd = match (is_write, tf.lba48) {
				(false, false) => CMD_READ_DMA,
				(false, true) => CMD_READ_DMA_EXT,
				(true, false) => CMD_WRITE_DMA,
				(true, true) => CMD_WRITE_DMA_EXT,
			};
			issue_taskfile(ext.regs, &tf, 0, cmd);
			if let Some(dma) = ext.dbdma.as_ref() {
				dma.start();
			}
			ext.active_srb = srb;
			ext.phase = IoPhase::AtaDma { is_write };
			ext.xfer_offset = byte_len;
			ext.dma_transfers = ext.dma_transfers.wrapping_add(1);
			return true;
		}
	}

	// PIO fallback (multi-sector when negotiated, single-sector otherwise).
	ext.select_timing(target, false);
	let block_sectors = u32::from(drive.multi_sectors.max(1));
	let use_multi = block_sectors > 1;
	let cmd = match (is_write, use_multi, tf.lba48) {
		(false, false, false) => CMD_READ_SECTORS,
		(false, false, true) => CMD_READ_SECTORS_EXT,
		(false, true, false) => CMD_READ_MULTIPLE,
		(false, true, true) => CMD_READ_MULTIPLE_EXT,
		(true, false, false) => CMD_WRITE_SECTORS,
		(true, false, true) => CMD_WRITE_SECTORS_EXT,
		(true, true, false) => CMD_WRITE_MULTIPLE,
		(true, true, true) => CMD_WRITE_MULTIPLE_EXT,
	};

	issue_taskfile(ext.regs, &tf, 0, cmd);
	ext.active_srb = srb;
	ext.xfer_offset = 0;
	ext.xfer_rem_sectors = blocks;
	ext.xfer_block_sectors = block_sectors;
	ext.pio_transfers = ext.pio_transfers.wrapping_add(1);

	if !is_write {
		ext.phase = IoPhase::AtaPioRead;
		return true;
	}

	// ATA PIO WRITE does not interrupt for the first block: poll DRQ and send
	// it now.
	match ext.regs.wait_drq(500_000) {
		Ok(_) => {
			let first = blocks.min(block_sectors);
			let chunk_bytes = (first as usize) * 512;
			let src = unsafe { &srb_data_slice(srb)[..chunk_bytes] };
			ext.regs.write_data_bytes(src);
			ext.xfer_offset = chunk_bytes;
			ext.xfer_rem_sectors = blocks - first;
			ext.phase = IoPhase::AtaPioWrite;
			true
		}
		Err(st) => {
			let err = ext.regs.read8(REG_ERROR);
			let _ = ext.regs.read8(REG_STATUS);
			ext.reset_xfer_state();
			map_ata_error(srb, st, err);
			false
		}
	}
}

fn start_ata_verify(ext: &mut AdapterExt, srb: &mut SCSI_REQUEST_BLOCK) -> bool {
	let target = srb.target_id;
	let Some((lba, blocks)) = decode_rw_cdb(&srb.cdb) else {
		srb.srb_status = SRB_STATUS_INVALID_REQUEST;
		return false;
	};
	if blocks == 0 {
		srb.srb_status = SRB_STATUS_SUCCESS;
		srb.scsi_status = SCSISTAT_GOOD;
		return false;
	}

	let drive = ext.drives[target as usize];
	let tf = encode_taskfile(&drive, lba, blocks);
	if ext.regs.wait_not_busy(500_000).is_err() {
		srb.srb_status = SRB_STATUS_BUSY;
		return false;
	}
	ext.select_timing(target, false);
	let cmd = if tf.lba48 {
		CMD_READ_VERIFY_EXT
	} else {
		CMD_READ_VERIFY
	};
	issue_taskfile(ext.regs, &tf, 0, cmd);
	ext.active_srb = srb;
	ext.phase = IoPhase::AtaNoData;
	true
}

fn start_ata_flush(ext: &mut AdapterExt, srb: &mut SCSI_REQUEST_BLOCK) -> bool {
	let target = srb.target_id;
	let drive = ext.drives[target as usize];
	if ext.regs.wait_not_busy(500_000).is_err() {
		srb.srb_status = SRB_STATUS_BUSY;
		return false;
	}
	ext.select_timing(target, false);
	let dev_bit = if target != 0 { DEV_SLAVE } else { 0 };
	ext.regs.write8(REG_DEVICE, DEV_BASE | dev_bit);
	ext.regs.delay_400ns();
	let cmd = if drive.lba48 {
		CMD_FLUSH_CACHE_EXT
	} else {
		CMD_FLUSH_CACHE
	};
	ext.regs.write8(REG_COMMAND, cmd);
	ext.active_srb = srb;
	ext.phase = IoPhase::AtaNoData;
	true
}

/// Handles an ATA disk SCSI SRB. Returns `true` if the command is now in flight
/// (waiting for `HwInterrupt`), or `false` if `srb` is already ready to
/// complete.
fn start_ata_srb(ext: &mut AdapterExt, srb: &mut SCSI_REQUEST_BLOCK) -> bool {
	let target = srb.target_id as usize;
	let drive = ext.drives[target];

	match srb.cdb[0] {
		SCSIOP_INQUIRY => {
			let dst = unsafe { srb_data_slice_mut(srb) };
			let n = build_ata_inquiry(&drive, dst);
			srb.data_transfer_length = n as u32;
			srb.srb_status = SRB_STATUS_SUCCESS;
			srb.scsi_status = SCSISTAT_GOOD;
			false
		}
		SCSIOP_READ_CAPACITY => {
			let dst = unsafe { srb_data_slice_mut(srb) };
			if dst.len() < 8 {
				srb.srb_status = SRB_STATUS_INVALID_REQUEST;
				return false;
			}
			let last_lba = drive
				.total_sectors
				.saturating_sub(1)
				.min(u64::from(u32::MAX)) as u32;
			dst[0..4].copy_from_slice(&last_lba.to_be_bytes());
			dst[4..8].copy_from_slice(&512u32.to_be_bytes());
			srb.data_transfer_length = 8;
			srb.srb_status = SRB_STATUS_SUCCESS;
			srb.scsi_status = SCSISTAT_GOOD;
			false
		}
		SCSIOP_TEST_UNIT_READY
		| SCSIOP_REZERO_UNIT
		| SCSIOP_START_STOP_UNIT
		| SCSIOP_MEDIUM_REMOVAL
		| SCSIOP_SEEK
		| SCSIOP_SEEK6 => {
			srb.srb_status = SRB_STATUS_SUCCESS;
			srb.scsi_status = SCSISTAT_GOOD;
			false
		}
		SCSIOP_MODE_SENSE => {
			let dst = unsafe { srb_data_slice_mut(srb) };
			dst.fill(0);
			if dst.len() >= 4 {
				dst[0] = 3; // 4-byte mode header, no block descriptors, writable
				srb.data_transfer_length = 4;
			}
			srb.srb_status = SRB_STATUS_SUCCESS;
			srb.scsi_status = SCSISTAT_GOOD;
			false
		}
		SCSIOP_REQUEST_SENSE => {
			let dst = unsafe { srb_data_slice_mut(srb) };
			dst.fill(0);
			if dst.len() >= SENSE_BUFFER_SIZE {
				dst[0] = 0x70;
				dst[7] = (SENSE_BUFFER_SIZE - 8) as u8;
				srb.data_transfer_length = SENSE_BUFFER_SIZE as u32;
			}
			srb.srb_status = SRB_STATUS_SUCCESS;
			srb.scsi_status = SCSISTAT_GOOD;
			false
		}
		SCSIOP_READ6 | SCSIOP_READ => start_ata_rw(ext, srb, false),
		SCSIOP_WRITE6 | SCSIOP_WRITE | SCSIOP_WRITE_VERIFY => start_ata_rw(ext, srb, true),
		SCSIOP_VERIFY => start_ata_verify(ext, srb),
		SCSIOP_SYNCHRONIZE_CACHE => start_ata_flush(ext, srb),
		_ => {
			srb.scsi_status = SCSISTAT_CHECK_CONDITION;
			srb.srb_status = SRB_STATUS_ERROR;
			fill_sense(srb, SCSI_SENSE_ILLEGAL_REQUEST, SCSI_ADSENSE_INVALID_CDB, 0);
			false
		}
	}
}

fn issue_atapi_packet_cmd(
	ext: &mut AdapterExt,
	target: u8,
	packet: &[u8; 16],
	packet_len: usize,
	byte_limit: usize,
	next_phase: IoPhase,
) -> Result<(), u8> {
	let drive = ext.drives[target as usize];
	if ext.regs.wait_not_busy(500_000).is_err() {
		return Err(ext.regs.read8(REG_ALT_STATUS));
	}
	ext.select_timing(target, false);
	let dev_bit = if target != 0 { DEV_SLAVE } else { 0 };
	ext.regs.write8(REG_DEVICE, DEV_BASE | dev_bit);
	ext.regs.delay_400ns();

	// Byte count limit: 0xFFFE max (must be even and non-zero for data
	// transfers).
	let limit = if byte_limit == 0 {
		0x8000u16
	} else {
		(byte_limit.min(0xFFFE) as u16) & !1u16
	};
	ext.regs.write8(REG_FEATURES, 0); // PIO packet mode
	ext.regs.write8(REG_SECTOR_COUNT, 0);
	ext.regs.write8(REG_LBA_MID, limit as u8);
	ext.regs.write8(REG_LBA_HIGH, (limit >> 8) as u8);
	ext.regs.write8(REG_COMMAND, CMD_PACKET);

	if drive.int_drq {
		ext.pending_packet = *packet;
		ext.pending_packet_len = packet_len;
		ext.phase = IoPhase::AtapiSendPacket;
		return Ok(());
	}

	ext.regs.wait_drq(500_000)?;
	ext.regs.write_data_bytes(&packet[..packet_len]);
	ext.phase = next_phase;
	Ok(())
}

fn start_atapi_srb(ext: &mut AdapterExt, srb: &mut SCSI_REQUEST_BLOCK) -> bool {
	let target = srb.target_id;
	let drive = ext.drives[target as usize];
	let (pkt, ms6_to_10, msel6_to_10) = build_atapi_packet(&srb.cdb, usize::from(srb.cdb_length));

	ext.mode_sense_6_to_10 = ms6_to_10;
	ext.mode_select_6_to_10 = msel6_to_10;
	ext.xfer_offset = 0;

	let byte_limit = if ms6_to_10 {
		let alloc = (srb.data_transfer_length as usize)
			.saturating_add(4)
			.min(ext.mode_buf.len());
		ext.mode_buf[..alloc].fill(0);
		ext.mode_buf_len = alloc;
		alloc
	} else if msel6_to_10 {
		let src = unsafe { srb_data_slice(srb) };
		let n = translate_mode_select_6_to_10(src, &mut ext.mode_buf);
		ext.mode_buf_len = n;
		n
	} else {
		srb.data_transfer_length as usize
	};

	let pkt_len = if drive.atapi_16byte { 16 } else { 12 };
	ext.active_srb = srb;
	if let Err(st) =
		issue_atapi_packet_cmd(ext, target, &pkt, pkt_len, byte_limit, IoPhase::AtapiData)
	{
		let _ = ext.regs.read8(REG_STATUS);
		ext.reset_xfer_state();
		srb.scsi_status = SCSISTAT_CHECK_CONDITION;
		srb.srb_status = SRB_STATUS_ERROR;
		fill_sense(
			srb,
			if (st & STAT_ERR) != 0 {
				SCSI_SENSE_ILLEGAL_REQUEST
			} else {
				SCSI_SENSE_HARDWARE_ERROR
			},
			SCSI_ADSENSE_NO_SENSE,
			0,
		);
		return false;
	}
	true
}

fn handle_atapi_interrupt(ext: &mut AdapterExt, dev_ext: *mut c_void) -> bool {
	let srb_ptr = ext.active_srb;
	let srb = unsafe { &mut *srb_ptr };
	let status = ext.regs.read8(REG_STATUS);
	let reason = ext.regs.read8(REG_SECTOR_COUNT);

	if ext.phase == IoPhase::AtapiSendPacket {
		if (status & STAT_ERR) != 0 {
			ext.reset_xfer_state();
			srb.scsi_status = SCSISTAT_CHECK_CONDITION;
			srb.srb_status = SRB_STATUS_ERROR;
			unsafe { complete_srb(dev_ext, srb_ptr) };
			return true;
		}
		if (status & STAT_DRQ) != 0 {
			let n = ext.pending_packet_len;
			let pkt = ext.pending_packet;
			ext.regs.write_data_bytes(&pkt[..n]);
			ext.phase = if ext.autosense_len > 0 {
				IoPhase::AtapiAutoSense
			} else {
				IoPhase::AtapiData
			};
		}
		return true;
	}

	// Data phase: DRQ set and CoD == 0.
	if (status & STAT_DRQ) != 0 && (reason & IREASON_CD) == 0 {
		let bc = (usize::from(ext.regs.read8(REG_LBA_HIGH)) << 8)
			| usize::from(ext.regs.read8(REG_LBA_MID));
		let to_host = (reason & IREASON_IO) != 0;

		if ext.phase == IoPhase::AtapiAutoSense {
			if to_host && !srb.sense_info_buffer.is_null() {
				let sense_buf = unsafe {
					slice::from_raw_parts_mut(srb.sense_info_buffer.cast::<u8>(), ext.autosense_len)
				};
				let rem = ext.autosense_len.saturating_sub(ext.autosense_offset);
				let take = bc.min(rem);
				if take > 0 {
					ext.regs.read_data_bytes(
						&mut sense_buf[ext.autosense_offset..ext.autosense_offset + take],
					);
					ext.autosense_offset += take;
				}
				if bc > take {
					ext.regs.discard_data_bytes(bc - take);
				}
			} else {
				ext.regs.discard_data_bytes(bc);
			}
			return true;
		}

		if to_host {
			if ext.mode_sense_6_to_10 {
				let rem = ext.mode_buf_len.saturating_sub(ext.xfer_offset);
				let take = bc.min(rem);
				if take > 0 {
					ext.regs.read_data_bytes(
						&mut ext.mode_buf[ext.xfer_offset..ext.xfer_offset + take],
					);
					ext.xfer_offset += take;
				}
				if bc > take {
					ext.regs.discard_data_bytes(bc - take);
				}
			} else {
				let dst = unsafe { srb_data_slice_mut(srb) };
				let rem = dst.len().saturating_sub(ext.xfer_offset);
				let take = bc.min(rem);
				if take > 0 {
					ext.regs
						.read_data_bytes(&mut dst[ext.xfer_offset..ext.xfer_offset + take]);
					ext.xfer_offset += take;
				}
				if bc > take {
					ext.regs.discard_data_bytes(bc - take);
				}
			}
		} else if ext.mode_select_6_to_10 {
			let rem = ext.mode_buf_len.saturating_sub(ext.xfer_offset);
			let give = bc.min(rem);
			if give > 0 {
				ext.regs
					.write_data_bytes(&ext.mode_buf[ext.xfer_offset..ext.xfer_offset + give]);
				ext.xfer_offset += give;
			}
			if bc > give {
				ext.regs.pad_data_bytes(bc - give);
			}
		} else {
			let src = unsafe { srb_data_slice(srb) };
			let rem = src.len().saturating_sub(ext.xfer_offset);
			let give = bc.min(rem);
			if give > 0 {
				ext.regs
					.write_data_bytes(&src[ext.xfer_offset..ext.xfer_offset + give]);
				ext.xfer_offset += give;
			}
			if bc > give {
				ext.regs.pad_data_bytes(bc - give);
			}
		}
		return true;
	}

	// Completion phase (DRQ == 0 or CoD == 1).
	if ext.phase == IoPhase::AtapiAutoSense {
		let sense_ok = (status & STAT_ERR) == 0 && ext.autosense_offset > 0;
		ext.reset_xfer_state();
		srb.scsi_status = SCSISTAT_CHECK_CONDITION;
		srb.srb_status = if sense_ok {
			SRB_STATUS_ERROR | SRB_STATUS_AUTOSENSE_VALID
		} else {
			SRB_STATUS_ERROR
		};
		srb.data_transfer_length = 0;
		unsafe { complete_srb(dev_ext, srb_ptr) };
		return true;
	}

	if (status & STAT_ERR) != 0 {
		let want_autosense = (srb.srb_flags & SRB_FLAGS_DISABLE_AUTOSENSE) == 0
			&& !srb.sense_info_buffer.is_null()
			&& srb.sense_info_buffer_length > 0
			&& srb.cdb[0] != SCSIOP_REQUEST_SENSE;

		if want_autosense {
			let target = srb.target_id;
			let sense_len = usize::from(srb.sense_info_buffer_length).min(252);
			let mut pkt = [0u8; 16];
			pkt[0] = SCSIOP_REQUEST_SENSE;
			pkt[4] = sense_len as u8;
			let pkt_len = if ext.drives[target as usize].atapi_16byte {
				16
			} else {
				12
			};
			ext.autosense_offset = 0;
			ext.autosense_len = sense_len;
			if issue_atapi_packet_cmd(
				ext,
				target,
				&pkt,
				pkt_len,
				sense_len,
				IoPhase::AtapiAutoSense,
			)
			.is_ok()
			{
				return true;
			}
		}

		ext.reset_xfer_state();
		srb.scsi_status = SCSISTAT_CHECK_CONDITION;
		srb.srb_status = SRB_STATUS_ERROR;
		srb.data_transfer_length = 0;
		unsafe { complete_srb(dev_ext, srb_ptr) };
		return true;
	}

	// Success!
	if ext.mode_sense_6_to_10 {
		let dst = unsafe { srb_data_slice_mut(srb) };
		let written = translate_mode_sense_10_to_6(&ext.mode_buf[..ext.xfer_offset], dst);
		srb.data_transfer_length = written as u32;
	} else if (srb.srb_flags & (SRB_FLAGS_DATA_IN | SRB_FLAGS_DATA_OUT)) != 0 {
		srb.data_transfer_length = ext.xfer_offset as u32;
	}
	ext.reset_xfer_state();
	srb.srb_status = SRB_STATUS_SUCCESS;
	srb.scsi_status = SCSISTAT_GOOD;
	unsafe { complete_srb(dev_ext, srb_ptr) };
	true
}

pub extern "C" fn hw_initialize(dev_ext: *mut c_void) -> BOOLEAN {
	let ext = unsafe { &mut *dev_ext.cast::<AdapterExt>() };
	// Re-apply timings and unmask IDE interrupts now that ScsiPort connected
	// our ISR.
	for i in 0..2 {
		if ext.drives[i].is_present() {
			ext.regs.apply_timing(ext.drives[i].timing, false);
			ext.last_target = i as u8;
			break;
		}
	}
	ext.regs.write8(REG_DEV_CTRL, 0);
	let _ = ext.regs.read8(REG_STATUS);
	#[cfg(feature = "diag")]
	crate::probe::ready(dev_ext);
	1
}

pub extern "C" fn hw_start_io(dev_ext: *mut c_void, srb_ptr: *mut SCSI_REQUEST_BLOCK) -> BOOLEAN {
	let ext = unsafe { &mut *dev_ext.cast::<AdapterExt>() };
	let srb = unsafe { &mut *srb_ptr };
	#[cfg(feature = "diag")]
	crate::probe::started(dev_ext, srb.target_id, srb.cdb[0]);

	match srb.function {
		SRB_FUNCTION_EXECUTE_SCSI => {}
		SRB_FUNCTION_CLAIM_DEVICE | SRB_FUNCTION_RELEASE_DEVICE => {
			if srb.lun != 0
				|| srb.target_id >= 2
				|| !ext.drives[srb.target_id as usize].is_present()
			{
				srb.srb_status = SRB_STATUS_SELECTION_TIMEOUT;
			} else {
				srb.srb_status = SRB_STATUS_SUCCESS;
				srb.scsi_status = SCSISTAT_GOOD;
			}
			unsafe { complete_srb(dev_ext, srb_ptr) };
			return 1;
		}
		SRB_FUNCTION_FLUSH | SRB_FUNCTION_SHUTDOWN => {
			if srb.lun != 0
				|| srb.target_id >= 2
				|| !ext.drives[srb.target_id as usize].is_present()
			{
				srb.srb_status = SRB_STATUS_SUCCESS;
				unsafe { complete_srb(dev_ext, srb_ptr) };
				return 1;
			}
			if ext.active_srb.is_null()
				&& matches!(ext.drives[srb.target_id as usize].kind, DeviceKind::Ata)
				&& start_ata_flush(ext, srb)
			{
				#[cfg(feature = "pio-timer")]
				arm_poll(ext, dev_ext);
				return 1;
			}
			srb.srb_status = SRB_STATUS_SUCCESS;
			srb.scsi_status = SCSISTAT_GOOD;
			unsafe { complete_srb(dev_ext, srb_ptr) };
			return 1;
		}
		SRB_FUNCTION_RESET_BUS => {
			reset_bus_inner(ext, dev_ext, u32::from(srb.path_id));
			srb.srb_status = SRB_STATUS_SUCCESS;
			unsafe { complete_srb(dev_ext, srb_ptr) };
			return 1;
		}
		SRB_FUNCTION_ABORT_COMMAND => {
			srb.srb_status = SRB_STATUS_SUCCESS;
			unsafe { complete_srb(dev_ext, srb_ptr) };
			return 1;
		}
		_ => {
			srb.srb_status = SRB_STATUS_BAD_FUNCTION;
			unsafe { complete_srb(dev_ext, srb_ptr) };
			return 1;
		}
	}

	if srb.lun != 0 || srb.target_id >= 2 || !ext.drives[srb.target_id as usize].is_present() {
		srb.srb_status = SRB_STATUS_SELECTION_TIMEOUT;
		unsafe { complete_srb(dev_ext, srb_ptr) };
		return 1;
	}

	if !ext.active_srb.is_null() {
		srb.srb_status = SRB_STATUS_BUSY;
		unsafe { complete_srb(dev_ext, srb_ptr) };
		return 1;
	}

	let in_flight = match ext.drives[srb.target_id as usize].kind {
		DeviceKind::Ata => start_ata_srb(ext, srb),
		DeviceKind::Atapi => start_atapi_srb(ext, srb),
		DeviceKind::None => {
			srb.srb_status = SRB_STATUS_SELECTION_TIMEOUT;
			false
		}
	};

	if !in_flight {
		unsafe { complete_srb(dev_ext, srb_ptr) };
	} else {
		#[cfg(feature = "pio-timer")]
		arm_poll(ext, dev_ext);
	}
	1
}

pub extern "C" fn hw_interrupt(dev_ext: *mut c_void) -> BOOLEAN {
	#[cfg(feature = "diag")]
	crate::probe::interrupt(dev_ext);
	service(dev_ext)
}

// pio-timer: a ScsiPort timer that finishes PIO commands whose interrupt never
// shows up. It was the Sawtooth's only way to Setup before the MPIC fix.
#[cfg(feature = "pio-timer")]
fn arm_poll(ext: &AdapterExt, dev_ext: *mut c_void) {
	if ext.active_srb.is_null()
		|| ext.dbdma.is_some()
		|| !matches!(
			ext.regs.kind,
			ControllerKind::KeyLargoAta3 | ControllerKind::KeyLargoAta4
		) {
		return;
	}
	// with diag, wait longer before the first sample so a working IRQ wins
	let first = cfg_select! {
		feature = "diag" => crate::probe::quiet(dev_ext),
		_ => false,
	};
	unsafe {
		ScsiPortNotification(
			SCSI_NOTIFICATION_TYPE::RequestTimerCall,
			dev_ext,
			poll_timer as *const (),
			if first { 200_000u32 } else { 10_000u32 },
		);
	}
}

// NT4 ScsiPort runs the timer synchronized with HwInterrupt. Never count
// a timer call as an IRQ, or infer successful DMA from a non-busy drive.
#[cfg(feature = "pio-timer")]
extern "C" fn poll_timer(dev_ext: *mut c_void) -> BOOLEAN {
	let ext = unsafe { &*dev_ext.cast::<AdapterExt>() };
	if ext.active_srb.is_null() || ext.dbdma.is_some() {
		return 0;
	}
	let alt = ext.regs.read8(REG_ALT_STATUS);
	let intr =
		unsafe { nt4_drv::mmio::raw_read_u32(ext.regs.base.add(crate::hw::REG_INTERRUPT).cast()) };
	#[cfg(feature = "diag")]
	crate::probe::sampled(dev_ext, alt, intr);
	let ready = if alt & STAT_BSY != 0 || alt == 0 || alt == 0x7f {
		false
	} else if alt & (STAT_ERR | STAT_DF) != 0 {
		true
	} else {
		let asserted = intr & 0x4000_0000 != 0;
		let drq = alt & STAT_DRQ != 0;
		match ext.phase {
			IoPhase::Idle | IoPhase::AtaDma { .. } => false,
			IoPhase::AtaPioRead => drq,
			IoPhase::AtaPioWrite if ext.xfer_rem_sectors != 0 => drq,
			IoPhase::AtaPioWrite | IoPhase::AtaNoData => asserted && !drq,
			IoPhase::AtapiSendPacket => drq && ext.regs.read8(REG_SECTOR_COUNT) & 3 == IREASON_CD,
			IoPhase::AtapiData | IoPhase::AtapiAutoSense => {
				let reason = ext.regs.read8(REG_SECTOR_COUNT) & 3;
				if drq {
					reason & IREASON_CD == 0
				} else {
					reason == (IREASON_CD | IREASON_IO)
				}
			}
		}
	};
	if ready {
		#[cfg(feature = "diag")]
		crate::probe::serviced(dev_ext);
		service(dev_ext);
	}
	arm_poll(unsafe { &*dev_ext.cast::<AdapterExt>() }, dev_ext);
	1
}

fn service(dev_ext: *mut c_void) -> BOOLEAN {
	let ext = unsafe { &mut *dev_ext.cast::<AdapterExt>() };
	let alt = ext.regs.read8(REG_ALT_STATUS);

	if ext.active_srb.is_null() {
		// Clear any stray level-sensitive IDE IRQ so MPIC doesn't re-fire.
		if (alt & STAT_BSY) == 0 {
			let _ = ext.regs.read8(REG_STATUS);
		}
		return 0;
	}

	if (alt & STAT_BSY) != 0 {
		return 0;
	}

	let srb_ptr = ext.active_srb;
	let srb = unsafe { &mut *srb_ptr };

	match ext.phase {
		IoPhase::Idle => {
			let _ = ext.regs.read8(REG_STATUS);
			return 0;
		}
		IoPhase::AtaDma { is_write } => {
			let dma_ok = ext.dbdma.as_ref().is_some_and(DbdmaEngine::finish);
			let status = ext.regs.read8(REG_STATUS);
			let target = srb.target_id as usize;
			let byte_len = ext.xfer_offset;

			if !dma_ok || (status & (STAT_ERR | STAT_DF)) != 0 {
				let err = ext.regs.read8(REG_ERROR);
				ext.reset_xfer_state();
				if !dma_ok {
					ext.dma_errors[target] = ext.dma_errors[target].saturating_add(1);
					dbg_println!(
						"[atapimio] target {} DBDMA error (count={}, st={:#04x}, err={:#04x})",
						target,
						ext.dma_errors[target],
						status,
						err
					);
					if ext.dma_errors[target] >= 2 {
						ext.drives[target].dma_enabled = false;
						dbg_println!("[atapimio] target {} downgraded to PIO", target);
					}
					srb.srb_status = SRB_STATUS_ERROR;
					srb.scsi_status = SCSISTAT_CHECK_CONDITION;
					fill_sense(srb, SCSI_SENSE_ABORTED_COMMAND, SCSI_ADSENSE_NO_SENSE, 0);
				} else {
					map_ata_error(srb, status, err);
				}
				unsafe { complete_srb(dev_ext, srb_ptr) };
				return 1;
			}

			if !is_write && let Some(dma) = ext.dbdma.as_ref() {
				let dst = unsafe { &mut srb_data_slice_mut(srb)[..byte_len] };
				dma.copy_read_data(dst);
			}
			ext.reset_xfer_state();
			srb.srb_status = SRB_STATUS_SUCCESS;
			srb.scsi_status = SCSISTAT_GOOD;
			unsafe { complete_srb(dev_ext, srb_ptr) };
			1
		}
		IoPhase::AtaPioRead => {
			let status = ext.regs.read8(REG_STATUS);
			if (status & (STAT_ERR | STAT_DF)) != 0 {
				let err = ext.regs.read8(REG_ERROR);
				ext.reset_xfer_state();
				map_ata_error(srb, status, err);
				unsafe { complete_srb(dev_ext, srb_ptr) };
				return 1;
			}
			if (status & STAT_DRQ) == 0 {
				return 1;
			}
			let sectors_now = ext.xfer_rem_sectors.min(ext.xfer_block_sectors);
			let bytes_now = (sectors_now as usize) * 512;
			let dst = unsafe { srb_data_slice_mut(srb) };
			ext.regs
				.read_data_bytes(&mut dst[ext.xfer_offset..ext.xfer_offset + bytes_now]);
			ext.xfer_offset += bytes_now;
			ext.xfer_rem_sectors -= sectors_now;

			if ext.xfer_rem_sectors == 0 {
				ext.regs.delay_400ns();
				ext.reset_xfer_state();
				srb.srb_status = SRB_STATUS_SUCCESS;
				srb.scsi_status = SCSISTAT_GOOD;
				unsafe { complete_srb(dev_ext, srb_ptr) };
			}
			1
		}
		IoPhase::AtaPioWrite => {
			let status = ext.regs.read8(REG_STATUS);
			if (status & (STAT_ERR | STAT_DF)) != 0 {
				let err = ext.regs.read8(REG_ERROR);
				ext.reset_xfer_state();
				map_ata_error(srb, status, err);
				unsafe { complete_srb(dev_ext, srb_ptr) };
				return 1;
			}
			if ext.xfer_rem_sectors == 0 {
				ext.reset_xfer_state();
				srb.srb_status = SRB_STATUS_SUCCESS;
				srb.scsi_status = SCSISTAT_GOOD;
				unsafe { complete_srb(dev_ext, srb_ptr) };
				return 1;
			}
			if (status & STAT_DRQ) == 0 {
				return 1;
			}
			let sectors_now = ext.xfer_rem_sectors.min(ext.xfer_block_sectors);
			let bytes_now = (sectors_now as usize) * 512;
			let src = unsafe { srb_data_slice(srb) };
			ext.regs
				.write_data_bytes(&src[ext.xfer_offset..ext.xfer_offset + bytes_now]);
			ext.xfer_offset += bytes_now;
			ext.xfer_rem_sectors -= sectors_now;
			1
		}
		IoPhase::AtaNoData => {
			let status = ext.regs.read8(REG_STATUS);
			ext.reset_xfer_state();
			if (status & (STAT_ERR | STAT_DF)) != 0 {
				let err = ext.regs.read8(REG_ERROR);
				map_ata_error(srb, status, err);
			} else {
				srb.srb_status = SRB_STATUS_SUCCESS;
				srb.scsi_status = SCSISTAT_GOOD;
			}
			unsafe { complete_srb(dev_ext, srb_ptr) };
			1
		}
		IoPhase::AtapiSendPacket | IoPhase::AtapiData | IoPhase::AtapiAutoSense => {
			if handle_atapi_interrupt(ext, dev_ext) {
				1
			} else {
				0
			}
		}
	}
}

fn reset_bus_inner(ext: &mut AdapterExt, dev_ext: *mut c_void, path_id: u32) {
	#[cfg(feature = "diag")]
	crate::probe::reset(dev_ext);
	dbg_println!("[atapimio] reset bus path={}", path_id);

	if let Some(dma) = ext.dbdma.as_ref() {
		dma.stop();
	}

	soft_reset_channel(ext.regs, true);

	let has_dbdma = ext.dbdma.is_some();
	for i in 0..2 {
		if ext.drives[i].is_present() {
			let mut info = ext.drives[i];
			configure_drive(ext.regs, &mut info, has_dbdma);
			ext.drives[i] = info;
		}
	}
	ext.last_target = 0xFF;

	// Re-enable interrupts after reset and reconfigure.
	ext.regs.write8(REG_DEV_CTRL, 0);
	let _ = ext.regs.read8(REG_STATUS);

	ext.reset_xfer_state();
	unsafe {
		ScsiPortCompleteRequest(
			dev_ext,
			path_id as u8,
			SP_UNTAGGED,
			SP_UNTAGGED,
			SRB_STATUS_BUS_RESET,
		);
	}
}

pub extern "C" fn hw_reset_bus(dev_ext: *mut c_void, path_id: u32) -> BOOLEAN {
	let ext = unsafe { &mut *dev_ext.cast::<AdapterExt>() };
	reset_bus_inner(ext, dev_ext, path_id);
	unsafe {
		ScsiPortNotification(SCSI_NOTIFICATION_TYPE::NextRequest, dev_ext);
	}
	1
}
