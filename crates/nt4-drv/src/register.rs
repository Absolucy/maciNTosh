// SPDX-License-Identifier: GPL-2.0-only
use crate::mmio::IoMapping;

/// Primitive integer width supported by [`Register`] (`u8`, `u16`, `u32`).
pub trait RegWidth: Copy {
	fn read_from(io: &IoMapping, offset: usize) -> Self;
	fn write_to(io: &IoMapping, offset: usize, val: Self);
}

impl RegWidth for u8 {
	#[inline]
	fn read_from(io: &IoMapping, offset: usize) -> Self {
		io.read_u8(offset)
	}

	#[inline]
	fn write_to(io: &IoMapping, offset: usize, val: Self) {
		io.write_u8(offset, val);
	}
}

impl RegWidth for u16 {
	#[inline]
	fn read_from(io: &IoMapping, offset: usize) -> Self {
		io.read_u16(offset)
	}

	#[inline]
	fn write_to(io: &IoMapping, offset: usize, val: Self) {
		io.write_u16(offset, val);
	}
}

impl RegWidth for u32 {
	#[inline]
	fn read_from(io: &IoMapping, offset: usize) -> Self {
		io.read_u32(offset)
	}

	#[inline]
	fn write_to(io: &IoMapping, offset: usize, val: Self) {
		io.write_u32(offset, val);
	}
}

/// Typed MMIO register at a fixed byte offset within an [`IoMapping`].
///
/// Usually defined with [`register!`].
pub trait Register: Copy {
	type Raw: RegWidth;
	const OFFSET: usize;

	fn from_raw(raw: Self::Raw) -> Self;
	fn raw(self) -> Self::Raw;
}

/// Defines one or more typed MMIO registers with bitfield getters and optional
/// setters.
///
/// ```ignore
/// register! {
///     /// OHCI Host Controller Control register.
///     pub HcControl(u32) @ 0x04 {
///         1:0 cbsr / with_cbsr,
///         2 ple / with_ple: bool,
///         7:6 hcfs / with_hcfs,
///         10 rwe: bool,
///     }
/// }
/// ```
///
/// Omitting `/ setter_name` generates a read-only getter (handy for hardware
/// status/revision fields).
#[macro_export]
macro_rules! register {
	(
		$(
			$(#[$reg_meta:meta])*
			$vis:vis $name:ident($raw:ty) @ $offset:literal {
				$($field_tt:tt)*
			}
		)*
	) => {
		$(
			$(#[$reg_meta])*
			#[repr(transparent)]
			#[derive(Clone, Copy, PartialEq, Eq, Default)]
			$vis struct $name($raw);

			impl $name {
				#[inline]
				#[must_use]
				pub const fn zeroed() -> Self {
					Self(0)
				}

				#[inline]
				#[must_use]
				pub const fn from_raw(raw: $raw) -> Self {
					Self(raw)
				}

				#[inline]
				#[must_use]
				pub const fn raw(self) -> $raw {
					self.0
				}

				$crate::__register_fields!($raw; $($field_tt)*);
			}

			impl $crate::register::Register for $name {
				type Raw = $raw;
				const OFFSET: usize = $offset;

				#[inline]
				fn from_raw(raw: $raw) -> Self {
					Self(raw)
				}

				#[inline]
				fn raw(self) -> $raw {
					self.0
				}
			}

			impl core::fmt::Debug for $name {
				fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
					write!(f, "{}({:#x})", core::stringify!($name), self.0)
				}
			}
		)*
	};
}

#[doc(hidden)]
#[macro_export]
macro_rules! __register_fields {
	($raw:ty;) => {};
	// Read-write 1-bit bool field: `2 ple / with_ple: bool,`
	(
		$raw:ty;
		$(#[$meta:meta])*
		$bit:literal $field:ident / $setter:ident : bool $(, $($rest:tt)*)?
	) => {
		$(#[$meta])*
		#[inline]
		#[must_use]
		pub const fn $field(self) -> bool {
			((self.0 >> $bit) & 1) != 0
		}

		$(#[$meta])*
		#[inline]
		#[must_use]
		pub const fn $setter(self, val: bool) -> Self {
			let mask: $raw = 1 << $bit;
			if val {
				Self(self.0 | mask)
			} else {
				Self(self.0 & !mask)
			}
		}

		$crate::__register_fields!($raw; $($($rest)*)?);
	};
	// Read-only 1-bit bool field: `2 ple: bool,`
	(
		$raw:ty;
		$(#[$meta:meta])*
		$bit:literal $field:ident : bool $(, $($rest:tt)*)?
	) => {
		$(#[$meta])*
		#[inline]
		#[must_use]
		pub const fn $field(self) -> bool {
			((self.0 >> $bit) & 1) != 0
		}

		$crate::__register_fields!($raw; $($($rest)*)?);
	};
	// Read-write multi-bit range field: `7:6 hcfs / with_hcfs,`
	(
		$raw:ty;
		$(#[$meta:meta])*
		$hi:literal : $lo:literal $field:ident / $setter:ident $(, $($rest:tt)*)?
	) => {
		$(#[$meta])*
		#[inline]
		#[must_use]
		pub const fn $field(self) -> $raw {
			const WIDTH: u32 = ($hi - $lo) + 1;
			const MASK: $raw = if WIDTH >= <$raw>::BITS {
				<$raw>::MAX
			} else {
				(1 << WIDTH) - 1
			};
			(self.0 >> $lo) & MASK
		}

		$(#[$meta])*
		#[inline]
		#[must_use]
		pub const fn $setter(self, val: $raw) -> Self {
			const WIDTH: u32 = ($hi - $lo) + 1;
			const MASK: $raw = if WIDTH >= <$raw>::BITS {
				<$raw>::MAX
			} else {
				(1 << WIDTH) - 1
			};
			Self((self.0 & !(MASK << $lo)) | ((val & MASK) << $lo))
		}

		$crate::__register_fields!($raw; $($($rest)*)?);
	};
	// Read-only multi-bit range field: `7:0 rev,`
	(
		$raw:ty;
		$(#[$meta:meta])*
		$hi:literal : $lo:literal $field:ident $(, $($rest:tt)*)?
	) => {
		$(#[$meta])*
		#[inline]
		#[must_use]
		pub const fn $field(self) -> $raw {
			const WIDTH: u32 = ($hi - $lo) + 1;
			const MASK: $raw = if WIDTH >= <$raw>::BITS {
				<$raw>::MAX
			} else {
				(1 << WIDTH) - 1
			};
			(self.0 >> $lo) & MASK
		}

		$crate::__register_fields!($raw; $($($rest)*)?);
	};
}
