// SPDX-License-Identifier: GPL-2.0-only
//! Pure black panels, white text, amber accent. Panels stay at true black
//! because the Sawtooth's monitor shows dark grays washed out, but black as
//! black.

use crate::surface::rgb;
use disk::Role;

pub const BACKDROP: u32 = rgb(0x00, 0x00, 0x00);
pub const WINDOW: u32 = rgb(0x12, 0x12, 0x12);
pub const WINDOW_LIGHT: u32 = rgb(0x50, 0x50, 0x50);
pub const WINDOW_DARK: u32 = rgb(0x00, 0x00, 0x00);
pub const PANEL: u32 = rgb(0x00, 0x00, 0x00);
pub const PANEL_LIGHT: u32 = rgb(0x48, 0x48, 0x48);
pub const PANEL_DARK: u32 = rgb(0x00, 0x00, 0x00);
pub const ROW_ALT: u32 = rgb(0x0e, 0x0e, 0x0e);
pub const ROW_ACTIVE: u32 = rgb(0x5a, 0x42, 0x10);
pub const ROW_MARK: u32 = rgb(0xff, 0xb5, 0x3a);
pub const CAP: u32 = rgb(0x22, 0x22, 0x22);
pub const CAP_LIGHT: u32 = rgb(0x58, 0x58, 0x58);
pub const CAP_DARK: u32 = rgb(0x00, 0x00, 0x00);
pub const RULE: u32 = rgb(0x40, 0x40, 0x40);
pub const TITLE_STRIPE_DARK: u32 = rgb(0x00, 0x00, 0x00);
pub const TITLE_STRIPE_LIGHT: u32 = rgb(0x50, 0x50, 0x50);
pub const HEADER_RULE_DARK: u32 = rgb(0x00, 0x00, 0x00);
pub const HEADER_RULE_LIGHT: u32 = rgb(0x48, 0x48, 0x48);
pub const SEGMENT_EDGE: u32 = rgb(0x00, 0x00, 0x00);
pub const SEGMENT_ACTIVE: u32 = rgb(0xff, 0xff, 0xff);
pub const SEGMENT_ACTIVE_RIM: u32 = rgb(0x3a, 0x2a, 0x00);
pub const SWATCH_EDGE: u32 = rgb(0x00, 0x00, 0x00);

pub const TEXT: u32 = rgb(0xff, 0xff, 0xff);
pub const TEXT_DIM: u32 = rgb(0xc8, 0xc8, 0xc8);
pub const TEXT_KEYS: u32 = rgb(0xb8, 0xb8, 0xb8);
pub const TEXT_BRIGHT: u32 = rgb(0xff, 0xff, 0xff);
pub const WHITE: u32 = rgb(0xff, 0xff, 0xff);
pub const TITLE: u32 = rgb(0xff, 0xc0, 0x4d);
pub const ACCENT: u32 = rgb(0xff, 0xb5, 0x3a);
pub const ACTIVE_TEXT: u32 = rgb(0xff, 0xd8, 0x8a);
pub const KEY: u32 = rgb(0xff, 0xc0, 0x4d);
pub const BAR_TEXT: u32 = rgb(0x00, 0x00, 0x00);
pub const TAG: u32 = rgb(0x40, 0x40, 0x40);
pub const TAG_TEXT: u32 = rgb(0xff, 0xff, 0xff);
pub const WARN: u32 = rgb(0x3a, 0x2a, 0x16);
pub const WARN_TEXT: u32 = rgb(0xff, 0xcf, 0x8a);

pub const FREE_BASE: u32 = rgb(0x00, 0x00, 0x00);
pub const FREE_STRIPE: u32 = rgb(0x2c, 0x2c, 0x2c);
pub const FREE_TEXT: u32 = rgb(0xc8, 0xc8, 0xc8);

#[must_use]
pub fn role_color(role: Role) -> u32 {
	match role {
		Role::PartitionMap | Role::BootSupport => rgb(0xa8, 0xa8, 0xa8),
		Role::Nt => rgb(0x5a, 0xa0, 0xff),
		Role::ArcSystem => rgb(0x5f, 0xd0, 0xa0),
		Role::MacVolume => rgb(0xd0, 0xa0, 0xf0),
		Role::Other => rgb(0xe0, 0xc0, 0x80),
		Role::Free | Role::LegacyFree | Role::Unallocated => FREE_STRIPE,
	}
}

#[must_use]
pub fn is_free(role: Role) -> bool {
	matches!(role, Role::Free | Role::LegacyFree | Role::Unallocated)
}
