// SPDX-License-Identifier: GPL-2.0-only
//! The Rust layout calculator against the hand-derived table that ARC's C
//! calculator is also tested with (tools/plan_test.sh).

use disk::plan;
use std::{fs, path::Path};

struct Case {
	name: String,
	disk: u64,
	nt: u32,
	plain: Option<bool>,
	mac: Vec<u32>,
	reject: bool,
	count: usize,
	ranges: Vec<(usize, u64, u64)>,
}

fn cases() -> Vec<Case> {
	let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/layout_cases.txt");
	let text = fs::read_to_string(path).expect("shared layout table");
	let mut out = Vec::new();
	let mut current: Option<Case> = None;
	for line in text
		.lines()
		.filter(|l| !l.starts_with('#') && !l.is_empty())
	{
		let mut words = line.split_whitespace();
		let key = words.next().unwrap_or("");
		let nums: Vec<u64> = words.clone().filter_map(|w| w.parse().ok()).collect();
		match key {
			"case" => {
				current = Some(Case {
					name: words.next().unwrap_or("").to_owned(),
					disk: 0,
					nt: 0,
					plain: None,
					mac: Vec::new(),
					reject: false,
					count: 0,
					ranges: Vec::new(),
				});
			}
			"end" => out.push(current.take().expect("end without case")),
			_ => {
				let c = current.as_mut().expect("line outside a case");
				match key {
					"disk" => c.disk = nums[0],
					"plain" => c.plain = Some(nums[0] != 0),
					"nt" => c.nt = nums[0] as u32,
					"mac" => c.mac = nums.iter().map(|&n| n as u32).collect(),
					"reject" => c.reject = true,
					"count" => c.count = nums[0] as usize,
					"range" => c.ranges.push((nums[0] as usize, nums[1], nums[2])),
					other => panic!("unknown line {other:?}"),
				}
			}
		}
	}
	out
}

#[test]
fn matches_the_shared_table() {
	let cases = cases();
	assert!(cases.len() >= 21, "table went missing");
	for c in cases {
		let got = match c.plain {
			Some(classic) => plan::plain(c.disk, classic, &c.mac),
			None => plan::layout(c.disk, c.nt, &c.mac),
		};
		match (c.reject, got) {
			(true, Err(_)) => {}
			(true, Ok(l)) => panic!("{}: expected reject, got {} entries", c.name, l.len),
			(false, Err(e)) => panic!("{}: refused with {e:?}", c.name),
			(false, Ok(l)) => {
				assert_eq!(l.len, c.count, "{}: entry count", c.name);
				for (i, start, count) in c.ranges {
					let r = l.as_slice()[i];
					assert_eq!((r.start, r.count), (start, count), "{}: entry {i}", c.name);
				}
			}
		}
	}
}
