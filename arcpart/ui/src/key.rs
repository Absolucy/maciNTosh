// SPDX-License-Identifier: GPL-2.0-only
//! ARC console input. Both the ADB and USB keyboard paths in arcunin's
//! adb_kbd.c send arrows and paging keys as 0x9B plus one letter, function
//! keys as 0x9B 'O' plus one letter, and Esc as a lone 0x1B.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
	Up,
	Down,
	Left,
	Right,
	Home,
	End,
	PageUp,
	PageDown,
	Enter,
	Esc,
	Tab,
	Char(u8),
}

#[derive(Default)]
pub struct Decoder {
	state: State,
}

#[derive(Default, Clone, Copy)]
enum State {
	#[default]
	Idle,
	Csi,
	Function,
}

impl Decoder {
	pub fn feed(&mut self, byte: u8) -> Option<Key> {
		match self.state {
			State::Idle => match byte {
				0x9B => {
					self.state = State::Csi;
					None
				}
				0x1B => Some(Key::Esc),
				b'\r' | b'\n' => Some(Key::Enter),
				b'\t' => Some(Key::Tab),
				other => Some(Key::Char(other)),
			},
			State::Csi => {
				self.state = State::Idle;
				match byte {
					b'A' => Some(Key::Up),
					b'B' => Some(Key::Down),
					b'C' => Some(Key::Right),
					b'D' => Some(Key::Left),
					b'H' => Some(Key::Home),
					b'K' => Some(Key::End),
					b'?' => Some(Key::PageUp),
					b'/' => Some(Key::PageDown),
					b'O' => {
						self.state = State::Function;
						None
					}
					_ => None,
				}
			}
			// function keys mean nothing here yet
			State::Function => {
				self.state = State::Idle;
				None
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::{Decoder, Key};

	fn decode(bytes: &[u8]) -> [Option<Key>; 4] {
		let mut d = Decoder::default();
		let mut out = [None; 4];
		let mut n = 0;
		for &b in bytes {
			if let Some(k) = d.feed(b) {
				out[n] = Some(k);
				n += 1;
			}
		}
		out
	}

	#[test]
	fn arrows_function_keys_and_esc() {
		assert_eq!(decode(b"\x9bA\x1b\x9bOPx"), [
			Some(Key::Up),
			Some(Key::Esc),
			Some(Key::Char(b'x')),
			None
		]);
	}
}
