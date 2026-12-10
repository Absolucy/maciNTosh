// SPDX-License-Identifier: GPL-2.0-only
use nt4_drv::{
	DmaBuffer,
	mmio::{raw_read_u8, raw_read_u16, raw_read_u32, raw_write_u8, raw_write_u16, raw_write_u32},
	ppc,
	sys::scsi::ScsiPortStallExecution,
};

// Mac-IO IDE taskfile registers (16-byte stride).
pub const REG_DATA: usize = 0x00;
pub const REG_ERROR: usize = 0x10;
pub const REG_FEATURES: usize = 0x10;
pub const REG_SECTOR_COUNT: usize = 0x20;
pub const REG_LBA_LOW: usize = 0x30;
pub const REG_LBA_MID: usize = 0x40;
pub const REG_LBA_HIGH: usize = 0x50;
pub const REG_DEVICE: usize = 0x60;
pub const REG_STATUS: usize = 0x70;
pub const REG_COMMAND: usize = 0x70;
// Real Apple hardware puts AltStatus/DevCtrl at +0x160 (NOT +0x80).
pub const REG_ALT_STATUS: usize = 0x160;
pub const REG_DEV_CTRL: usize = 0x160;
pub const REG_TIMING: usize = 0x200;
pub const REG_KAUAI_UDMA: usize = 0x210;
pub const REG_INTERRUPT: usize = 0x300;

// ATA status register bits
pub const STAT_ERR: u8 = 0x01;
pub const STAT_DRQ: u8 = 0x08;
pub const STAT_DF: u8 = 0x20;
pub const STAT_BSY: u8 = 0x80;

// ATA error register bits
pub const ERR_AMNF: u8 = 0x01;
pub const ERR_TK0NF: u8 = 0x02;
pub const ERR_ABRT: u8 = 0x04;
pub const ERR_MCR: u8 = 0x08;
pub const ERR_IDNF: u8 = 0x10;
pub const ERR_MC: u8 = 0x20;
pub const ERR_UNC: u8 = 0x40;
pub const ERR_ICRC: u8 = 0x80;

// ATA device control bits
pub const CTL_NIEN: u8 = 0x02;
pub const CTL_SRST: u8 = 0x04;

// ATA device/head register bits
pub const DEV_BASE: u8 = 0xA0;
pub const DEV_SLAVE: u8 = 0x10;
pub const DEV_LBA: u8 = 0x40;

// ATAPI interrupt reason register (REG_SECTOR_COUNT during PACKET)
pub const IREASON_CD: u8 = 0x01;
pub const IREASON_IO: u8 = 0x02;

// ATA commands
pub const CMD_READ_SECTORS: u8 = 0x20;
pub const CMD_READ_SECTORS_EXT: u8 = 0x24;
pub const CMD_READ_DMA_EXT: u8 = 0x25;
pub const CMD_READ_MULTIPLE_EXT: u8 = 0x29;
pub const CMD_WRITE_SECTORS: u8 = 0x30;
pub const CMD_WRITE_SECTORS_EXT: u8 = 0x34;
pub const CMD_WRITE_DMA_EXT: u8 = 0x35;
pub const CMD_WRITE_MULTIPLE_EXT: u8 = 0x39;
pub const CMD_READ_VERIFY: u8 = 0x40;
pub const CMD_READ_VERIFY_EXT: u8 = 0x42;
pub const CMD_INIT_DEV_PARAMS: u8 = 0x91;
pub const CMD_PACKET: u8 = 0xA0;
pub const CMD_IDENTIFY_PACKET: u8 = 0xA1;
pub const CMD_READ_MULTIPLE: u8 = 0xC4;
pub const CMD_WRITE_MULTIPLE: u8 = 0xC5;
pub const CMD_SET_MULTIPLE: u8 = 0xC6;
pub const CMD_READ_DMA: u8 = 0xC8;
pub const CMD_WRITE_DMA: u8 = 0xCA;
pub const CMD_FLUSH_CACHE: u8 = 0xE7;
pub const CMD_FLUSH_CACHE_EXT: u8 = 0xEA;
pub const CMD_IDENTIFY: u8 = 0xEC;
pub const CMD_SET_FEATURES: u8 = 0xEF;

pub const FEAT_SET_XFER_MODE: u8 = 0x03;

// Kauai ATA-6 Feature Control Register (BAR0 + 0x0000)
pub const KAUAI_FCR_ENABLE: u32 = 0x0000_0007;

// DBDMA channel registers
const DBDMA_CONTROL: usize = 0x00;
const DBDMA_STATUS: usize = 0x04;
const DBDMA_CMDPTR: usize = 0x0C;

// DBDMA control/status flags (upper 16 bits of CONTROL are write mask)
const DBDMA_RUN: u32 = 0x8000;
const DBDMA_PAUSE: u32 = 0x4000;
const DBDMA_FLUSH: u32 = 0x2000;
const DBDMA_WAKE: u32 = 0x1000;
const DBDMA_DEAD: u32 = 0x0800;
const DBDMA_ACTIVE: u32 = 0x0400;

// DBDMA descriptor command words
const DBDMA_CMD_OUTPUT_MORE: u16 = 0x0000;
const DBDMA_CMD_OUTPUT_LAST: u16 = 0x1000;
const DBDMA_CMD_INPUT_MORE: u16 = 0x2000;
const DBDMA_CMD_INPUT_LAST: u16 = 0x3000;
const DBDMA_CMD_STOP: u16 = 0x7000;

pub const MAX_DMA_BYTES: usize = 0x10000; // 64 KiB
const PAGE_SIZE: usize = 4096;
const DMA_PAGES: usize = MAX_DMA_BYTES / PAGE_SIZE;
// Never push a single DBDMA descriptor to 64 KiB (0x0000 wraps to 0 on some
// cells).
const MAX_DBDMA_SEG: usize = 0xF000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControllerKind {
	OHare,
	Heathrow,
	KeyLargoAta3,
	KeyLargoAta4,
	KauaiAta6,
	ShastaAta6,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferMode {
	MwDma(u8),
	UDma(u8),
}

impl TransferMode {
	/// ATA SET FEATURES (0x03) sector-count encoding for this mode.
	#[must_use]
	pub const fn ata_mode_code(self) -> u8 {
		match self {
			Self::MwDma(m) => 0x20 | (m & 0x07),
			Self::UDma(m) => 0x40 | (m & 0x07),
		}
	}
}

/// Mac-IO timing register values `(reg1 @ +0x200, reg2 @ +0x210)` per drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelTiming {
	pub reg1: u32,
	pub reg2: u32,
	pub kl66_udma: bool,
}

impl ChannelTiming {
	#[must_use]
	pub const fn safe_default(kind: ControllerKind) -> Self {
		match kind {
			ControllerKind::ShastaAta6 => Self {
				reg1: 0x0A82_0C97,
				reg2: 0x0003_3031,
				kl66_udma: false,
			},
			ControllerKind::KauaiAta6 => Self {
				reg1: 0x0861_8A92,
				reg2: 0x0000_2921,
				kl66_udma: false,
			},
			ControllerKind::KeyLargoAta4 => Self {
				reg1: 0x0008_438C,
				reg2: 0,
				kl66_udma: false,
			},
			ControllerKind::KeyLargoAta3 => Self {
				reg1: 0x0008_4526,
				reg2: 0,
				kl66_udma: false,
			},
			ControllerKind::Heathrow | ControllerKind::OHare => Self {
				reg1: 0x0007_4526,
				reg2: 0,
				kl66_udma: false,
			},
		}
	}

	/// Computes timing register values for `pio_mode` + optional `dma_mode`
	/// using the Apple Mac-IO cell timing tables (from Linux `pata_macio.c`).
	#[must_use]
	pub const fn for_modes(
		kind: ControllerKind,
		pio_mode: u8,
		dma_mode: Option<TransferMode>,
	) -> Self {
		let mut t = Self::safe_default(kind);
		let pio = if pio_mode > 4 { 4 } else { pio_mode };

		match kind {
			ControllerKind::OHare | ControllerKind::Heathrow => {
				const PIO: [u32; 5] = [0x0526, 0x0085, 0x0025, 0x0025, 0x0025];
				const MDMA: [u32; 3] = [0x0007_4000, 0x0022_1000, 0x0021_1000];
				t.reg1 = (t.reg1 & !0x0000_07FF) | PIO[pio as usize];
				if let Some(TransferMode::MwDma(m)) = dma_mode {
					let idx = if m > 2 { 2 } else { m } as usize;
					t.reg1 = (t.reg1 & !0x003F_F800) | MDMA[idx];
				}
			}
			ControllerKind::KeyLargoAta3 => {
				const PIO: [u32; 5] = [0x0526, 0x0085, 0x0025, 0x0025, 0x0025];
				const MDMA: [u32; 3] = [0x0008_4000, 0x0002_1800, 0x0001_1800];
				t.reg1 = (t.reg1 & !0x0000_07FF) | PIO[pio as usize];
				if let Some(TransferMode::MwDma(m)) = dma_mode {
					let idx = if m > 2 { 2 } else { m } as usize;
					t.reg1 = (t.reg1 & !0x003F_F800) | MDMA[idx];
				}
			}
			ControllerKind::KeyLargoAta4 => {
				const PIO: [u32; 5] = [0x038C, 0x020A, 0x0127, 0x00C6, 0x0065];
				const MDMA: [u32; 3] = [0x0008_4000, 0x0002_9800, 0x0001_9400];
				const UDMA: [u32; 5] = [
					0x1910_0000,
					0x14D0_0000,
					0x1090_0000,
					0x0C70_0000,
					0x0C50_0000,
				];
				t.reg1 = (t.reg1 & !0xE000_03FF) | PIO[pio as usize];
				match dma_mode {
					Some(TransferMode::MwDma(m)) => {
						let idx = if m > 2 { 2 } else { m } as usize;
						t.reg1 = (t.reg1 & !0xFFF0_0000 & !0x000F_FC00) | MDMA[idx];
						t.kl66_udma = false;
					}
					Some(TransferMode::UDma(m)) => {
						let idx = if m > 4 { 4 } else { m } as usize;
						t.reg1 = (t.reg1 & !0xFFF0_0000) | UDMA[idx];
						t.kl66_udma = true;
					}
					_ => {}
				}
			}
			ControllerKind::KauaiAta6 => {
				const PIO: [u32; 5] = [
					0x0800_0A92,
					0x0800_060F,
					0x0800_038B,
					0x0500_0249,
					0x0400_0148,
				];
				const MDMA: [u32; 3] = [0x0061_8000, 0x0020_9000, 0x0014_8000];
				const UDMA: [u32; 6] = [
					0x0000_70C1,
					0x0000_5D81,
					0x0000_4A61,
					0x0000_3A51,
					0x0000_2A31,
					0x0000_2921,
				];
				t.reg1 = (t.reg1 & !0xFF00_0FFF) | PIO[pio as usize];
				match dma_mode {
					Some(TransferMode::MwDma(m)) => {
						let idx = if m > 2 { 2 } else { m } as usize;
						t.reg1 = (t.reg1 & !0x00FF_F000) | MDMA[idx];
						t.reg2 &= !0x0000_0001;
					}
					Some(TransferMode::UDma(m)) => {
						let idx = if m > 5 { 5 } else { m } as usize;
						t.reg2 = (t.reg2 & !0x0000_FFFF) | UDMA[idx];
					}
					_ => {}
				}
			}
			ControllerKind::ShastaAta6 => {
				const PIO: [u32; 5] = [
					0x0A00_0C97,
					0x0700_0712,
					0x0400_03CD,
					0x0400_028B,
					0x0400_010A,
				];
				const MDMA: [u32; 3] = [0x0082_0800, 0x0028_B000, 0x001C_B000];
				const UDMA: [u32; 7] = [
					0x0003_5901,
					0x0003_48B1,
					0x0003_3881,
					0x0003_3861,
					0x0003_3841,
					0x0003_3031,
					0x0003_3021,
				];
				t.reg1 = (t.reg1 & !0xFF00_0FFF) | PIO[pio as usize];
				match dma_mode {
					Some(TransferMode::MwDma(m)) => {
						let idx = if m > 2 { 2 } else { m } as usize;
						t.reg1 = (t.reg1 & !0x00FF_F800) | MDMA[idx];
						t.reg2 &= !0x0000_0001;
					}
					Some(TransferMode::UDma(m)) => {
						let idx = if m > 6 { 6 } else { m } as usize;
						t.reg2 = (t.reg2 & !0x0003_FFFF) | UDMA[idx];
					}
					_ => {}
				}
			}
		}

		t
	}
}

/// Thin wrapper over a `ScsiPortGetDeviceBase`-mapped Mac-IO ATA register bank.
#[derive(Clone, Copy)]
pub struct IdeRegs {
	pub base: *mut u8,
	pub kind: ControllerKind,
}

impl IdeRegs {
	#[inline]
	#[must_use]
	pub fn read8(self, offset: usize) -> u8 {
		unsafe { raw_read_u8(self.base.add(offset)) }
	}

	#[inline]
	pub fn write8(self, offset: usize, val: u8) {
		unsafe { raw_write_u8(self.base.add(offset), val) }
	}

	#[inline]
	#[must_use]
	pub fn read16(self, offset: usize) -> u16 {
		unsafe { raw_read_u16(self.base.add(offset).cast::<u16>()) }
	}

	#[inline]
	pub fn write16(self, offset: usize, val: u16) {
		unsafe { raw_write_u16(self.base.add(offset).cast::<u16>(), val) }
	}

	#[inline]
	pub fn write32(self, offset: usize, val: u32) {
		unsafe { raw_write_u32(self.base.add(offset).cast::<u32>(), val) }
	}

	#[inline]
	pub fn delay_400ns(self) {
		let _ = self.read8(REG_ALT_STATUS);
		let _ = self.read8(REG_ALT_STATUS);
		let _ = self.read8(REG_ALT_STATUS);
		let _ = self.read8(REG_ALT_STATUS);
	}

	#[inline]
	pub fn stall_us(us: u32) {
		unsafe { ScsiPortStallExecution(us) }
	}

	/// Polls status until `BSY` clears (or `timeout_us` elapses).
	pub fn wait_not_busy(self, timeout_us: u32) -> Result<u8, u8> {
		let mut waited = 0u32;
		loop {
			let st = self.read8(REG_ALT_STATUS);
			if (st & STAT_BSY) == 0 {
				return Ok(st);
			}
			if waited >= timeout_us {
				return Err(st);
			}
			let step = if waited < 100 { 1 } else { 10 };
			Self::stall_us(step);
			waited = waited.saturating_add(step);
		}
	}

	/// Polls until `!BSY && (DRQ || ERR)`.
	pub fn wait_drq(self, timeout_us: u32) -> Result<u8, u8> {
		self.delay_400ns();
		let mut waited = 0u32;
		loop {
			let st = self.read8(REG_ALT_STATUS);
			if (st & STAT_BSY) == 0 {
				if (st & STAT_ERR) != 0 {
					return Err(st);
				}
				if (st & STAT_DRQ) != 0 {
					return Ok(st);
				}
			}
			if waited >= timeout_us {
				return Err(st);
			}
			let step = if waited < 200 { 2 } else { 20 };
			Self::stall_us(step);
			waited = waited.saturating_add(step);
		}
	}

	pub fn apply_timing(self, timing: ChannelTiming, is_dma_read: bool) {
		let mut reg1 = timing.reg1;
		// KeyLargo 66 MHz UDMA reads need +60 ns write-data setup
		// (pata_macio.c).
		if timing.kl66_udma && is_dma_read {
			reg1 = reg1.wrapping_add(0x0080_0000);
		}
		self.write32(REG_TIMING, reg1);
		if matches!(
			self.kind,
			ControllerKind::KauaiAta6 | ControllerKind::ShastaAta6
		) {
			self.write32(REG_KAUAI_UDMA, timing.reg2);
		}
	}

	/// Reads `words.len()` 16-bit LE words from the ATA data register.
	pub fn read_data_words(self, words: &mut [u16]) {
		for w in words {
			*w = self.read16(REG_DATA);
		}
	}

	/// Reads `buf.len()` bytes from the 16-bit ATA data port (safe for any
	/// buffer alignment and odd lengths).
	pub fn read_data_bytes(self, buf: &mut [u8]) {
		let mut i = 0usize;
		while i + 2 <= buf.len() {
			let w = self.read16(REG_DATA);
			buf[i] = w as u8;
			buf[i + 1] = (w >> 8) as u8;
			i += 2;
		}
		if i < buf.len() {
			let w = self.read16(REG_DATA);
			buf[i] = w as u8;
		}
	}

	/// Writes `buf.len()` bytes to the 16-bit ATA data port (safe for any
	/// buffer alignment and odd lengths).
	pub fn write_data_bytes(self, buf: &[u8]) {
		let mut i = 0usize;
		while i + 2 <= buf.len() {
			let w = u16::from(buf[i]) | (u16::from(buf[i + 1]) << 8);
			self.write16(REG_DATA, w);
			i += 2;
		}
		if i < buf.len() {
			let w = u16::from(buf[i]);
			self.write16(REG_DATA, w);
		}
	}

	/// Drains `byte_count` excess bytes from the 16-bit ATA data port.
	pub fn discard_data_bytes(self, byte_count: usize) {
		let words = byte_count.div_ceil(2);
		for _ in 0..words {
			let _ = self.read16(REG_DATA);
		}
	}

	/// Pads `byte_count` zero bytes to the 16-bit ATA data port.
	pub fn pad_data_bytes(self, byte_count: usize) {
		let words = byte_count.div_ceil(2);
		for _ in 0..words {
			self.write16(REG_DATA, 0);
		}
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DbdmaEntry {
	pub req_count: u16,
	pub command: u16,
	pub phy_addr: u32,
}

/// Builds a coalesced DBDMA command list (plus trailing `DBDMA_STOP`) for a
/// transfer of `len` bytes spanning 4 KiB pages listed in `page_phys`.
#[must_use]
pub fn build_dbdma_entries(
	page_phys: &[u32],
	len: usize,
	is_write: bool,
	out: &mut [DbdmaEntry],
) -> usize {
	if len == 0 || out.len() < 2 {
		return 0;
	}
	let mut idx = 0usize;
	let mut rem = len;
	let mut page_i = 0usize;

	while rem > 0 && page_i < page_phys.len() {
		let seg_start = page_phys[page_i];
		let mut seg_len = rem.min(PAGE_SIZE);
		page_i += 1;
		rem -= seg_len;

		// Coalesce physically contiguous pages without hitting the 64 KiB cap.
		while rem > 0
			&& page_i < page_phys.len()
			&& seg_len + rem.min(PAGE_SIZE) <= MAX_DBDMA_SEG
			&& page_phys[page_i] == seg_start.wrapping_add(seg_len as u32)
		{
			let step = rem.min(PAGE_SIZE);
			seg_len += step;
			page_i += 1;
			rem -= step;
		}

		if idx + 1 >= out.len() {
			return 0;
		}
		out[idx] = DbdmaEntry {
			req_count: seg_len as u16,
			command: if is_write {
				DBDMA_CMD_OUTPUT_MORE
			} else {
				DBDMA_CMD_INPUT_MORE
			},
			phy_addr: seg_start,
		};
		idx += 1;
	}

	if idx == 0 || rem != 0 {
		return 0;
	}

	// Mark final data descriptor LAST, then append STOP.
	out[idx - 1].command = if is_write {
		DBDMA_CMD_OUTPUT_LAST
	} else {
		DBDMA_CMD_INPUT_LAST
	};
	out[idx] = DbdmaEntry {
		req_count: 0,
		command: DBDMA_CMD_STOP,
		phy_addr: 0,
	};
	idx + 1
}

/// KeyLargo / Mac-IO DBDMA engine for one IDE channel.
pub struct DbdmaEngine {
	regs: *mut u8,
	desc_buf: DmaBuffer,
	data_buf: DmaBuffer,
	page_phys: [u32; DMA_PAGES],
}

impl DbdmaEngine {
	pub fn new(regs: *mut u8) -> Option<Self> {
		let desc_buf = DmaBuffer::allocate(PAGE_SIZE).ok()?;
		let data_buf = DmaBuffer::allocate(MAX_DMA_BYTES).ok()?;
		let mut page_phys = [0u32; DMA_PAGES];
		for (i, slot) in page_phys.iter_mut().enumerate() {
			*slot = data_buf.phys_addr_at(i * PAGE_SIZE) as u32;
		}
		let eng = Self {
			regs,
			desc_buf,
			data_buf,
			page_phys,
		};
		eng.stop();
		Some(eng)
	}

	#[inline]
	fn read_reg(&self, offset: usize) -> u32 {
		unsafe { raw_read_u32(self.regs.add(offset).cast::<u32>()) }
	}

	#[inline]
	fn write_reg(&self, offset: usize, val: u32) {
		unsafe { raw_write_u32(self.regs.add(offset).cast::<u32>(), val) }
	}

	pub fn stop(&self) {
		self.write_reg(
			DBDMA_CONTROL,
			(DBDMA_RUN | DBDMA_PAUSE | DBDMA_FLUSH | DBDMA_WAKE | DBDMA_DEAD) << 16,
		);
		for _ in 0..1000u32 {
			if (self.read_reg(DBDMA_STATUS) & (DBDMA_RUN | DBDMA_ACTIVE)) == 0 {
				break;
			}
			IdeRegs::stall_us(1);
		}
	}

	/// Populates the DBDMA descriptor ring and (for writes) stages `src` into
	/// the uncached DMA buffer, then loads `CMDPTR`.
	pub fn prepare(&self, is_write: bool, data: &[u8]) -> bool {
		let len = data.len();
		if len == 0 || len > MAX_DMA_BYTES {
			return false;
		}

		let mut entries = [DbdmaEntry {
			req_count: 0,
			command: 0,
			phy_addr: 0,
		}; DMA_PAGES + 1];
		let count = build_dbdma_entries(&self.page_phys, len, is_write, &mut entries);
		if count == 0 {
			return false;
		}

		if is_write {
			self.data_buf.copy_to_dma(0, data);
		}

		for (i, e) in entries[..count].iter().enumerate() {
			let off = i * 16;
			self.desc_buf.write_u16_le(off, e.req_count);
			self.desc_buf.write_u16_le(off + 2, e.command);
			self.desc_buf.write_u32_le(off + 4, e.phy_addr);
			self.desc_buf.write_u32_le(off + 8, 0);
			self.desc_buf.write_u16_le(off + 12, 0);
			self.desc_buf.write_u16_le(off + 14, 0);
		}
		ppc::eieio();
		ppc::sync();

		self.stop();
		self.write_reg(DBDMA_CMDPTR, self.desc_buf.phys_addr() as u32);
		true
	}

	/// Kicks DBDMA execution after the ATA DMA command has been issued.
	pub fn start(&self) {
		self.write_reg(DBDMA_CONTROL, (DBDMA_RUN << 16) | DBDMA_RUN);
		let _ = self.read_reg(DBDMA_CONTROL);
	}

	/// Checks DBDMA status on IDE interrupt, flushes any lingering FIFO data
	/// to RAM, stops the engine, and returns `true` if no DMA error occurred.
	pub fn finish(&self) -> bool {
		let mut dstat = self.read_reg(DBDMA_STATUS);
		let mut ok = (dstat & (DBDMA_RUN | DBDMA_DEAD)) == DBDMA_RUN;

		if (dstat & DBDMA_ACTIVE) != 0 {
			// FIFO may still be draining to RAM when the disk IRQ arrives.
			IdeRegs::stall_us(1);
			self.write_reg(DBDMA_CONTROL, (DBDMA_FLUSH << 16) | DBDMA_FLUSH);
			let mut flushed = false;
			for _ in 0..1000u32 {
				IdeRegs::stall_us(1);
				dstat = self.read_reg(DBDMA_STATUS);
				if (dstat & DBDMA_FLUSH) == 0 {
					flushed = true;
					break;
				}
			}
			if !flushed {
				ok = false;
			}
		}

		self.stop();
		ok
	}

	/// Copies completed DMA read bytes out of the uncached DMA buffer into
	/// `dst`.
	pub fn copy_read_data(&self, dst: &mut [u8]) {
		self.data_buf.copy_from_dma(0, dst);
	}
}
