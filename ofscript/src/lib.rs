// SPDX-License-Identifier: GPL-2.0-only

//! Compile a small, typed subset of Rust syntax to Open Firmware source.

mod body;
mod decl;
mod fold;
mod forth;
mod stdlib;

use body::Definition;
use decl::Symbols;
use proc_macro2::Span;
use std::{
	collections::{BTreeMap, BTreeSet},
	fmt::Write,
};
use syn::{Error, Ident, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
	Forth,
	Chrp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ty {
	Cell,
	Bool,
	Str,
	Unit,
	Never,
}

impl Ty {
	fn name(self) -> &'static str {
		match self {
			Self::Cell => "cell",
			Self::Bool => "bool",
			Self::Str => "&str",
			Self::Unit => "()",
			Self::Never => "!",
		}
	}

	fn cells(self) -> usize {
		match self {
			Self::Cell | Self::Bool => 1,
			Self::Str => 2,
			Self::Unit | Self::Never => 0,
		}
	}

	fn check(self, expected: Self, span: Span) -> Result<()> {
		if self == expected || self == Self::Never {
			Ok(())
		} else {
			Err(Error::new(
				span,
				format!("expected {}, found {}", expected.name(), self.name()),
			))
		}
	}
}

/// Forth words must exist when a caller is compiled. Static local slots also
/// require that a word can never be called while it's already running.
fn resolve(
	id: &Ident,
	definitions: &mut BTreeMap<String, Definition>,
	active: &mut BTreeSet<String>,
	ordered: &mut Vec<Definition>,
) -> Result<()> {
	let name = id.to_string();
	if active.contains(&name) {
		return Err(Error::new(
			id.span(),
			format!("recursive call to `{name}` is unsupported"),
		));
	}
	let Some(def) = definitions.remove(&name) else {
		return Ok(());
	};
	active.insert(name.clone());
	for callee in &def.calls {
		resolve(callee, definitions, active, ordered)?;
	}
	active.remove(&name);
	ordered.push(def);
	Ok(())
}

/// Compile a script with a parameterless `fn main()`. The returned program
/// defines its words and invokes main once, without changing the numeric base.
pub fn compile(source: &str, format: Format) -> Result<String> {
	compile_inner(source, format, "OFScript")
}

/// Compile a CHRP boot script with a custom `<DESCRIPTION>` tag.
pub fn compile_chrp(source: &str, description: &str) -> Result<String> {
	if description.is_empty()
		|| description.contains(['<', '>', '&', '\r', '\n'])
		|| !description.is_ascii()
	{
		return Err(Error::new(
			Span::call_site(),
			"CHRP description must be non-empty single-line ASCII without <, >, or &",
		));
	}
	compile_inner(source, Format::Chrp, description)
}

fn compile_inner(source: &str, format: Format, description: &str) -> Result<String> {
	let file = syn::parse_file(source)?;
	let symbols = Symbols::collect(&file)?;
	let mut defs = BTreeMap::new();
	for (name, function) in &symbols.functions {
		if let Some(block) = function.body {
			defs.insert(
				name.clone(),
				body::compile(&symbols, function, block, format)?,
			);
		}
	}

	// Check every function, but leave unreferenced words, their locals
	// and their firmware dependencies out of the ROM's dictionary.
	let main = &symbols.functions["main"];
	let mut active = BTreeSet::new();
	let mut ordered = Vec::new();
	resolve(main.name, &mut defs, &mut active, &mut ordered)?;
	while let Some(name) = defs.keys().next() {
		let id = symbols.functions[name].name;
		resolve(id, &mut defs, &mut active, &mut Vec::new())?;
	}

	let mut output = String::new();
	if format == Format::Chrp {
		writeln!(
			output,
			"<CHRP-BOOT>
<COMPATIBLE>
MacRISC MacRISC3 MacRISC4
</COMPATIBLE>
<DESCRIPTION>
{description}
</DESCRIPTION>
<BOOT-SCRIPT>"
		)
		.expect("writing to String");
	}
	let helpers: BTreeSet<_> = ordered.iter().flat_map(|def| &def.helpers).collect();
	let mut prelude = forth::Forth::new(format);
	for helper in helpers {
		for line in helper.lines() {
			prelude.push(line);
			prelude.newline();
		}
	}
	output.push_str(&prelude.text);
	for def in ordered {
		output.push_str(&def.text);
	}
	let main = &main.word;
	match format {
		Format::Forth => writeln!(output, "{main}"),
		// Apple mutes the console during auto-boot. Look up this Apple
		// extension at run time so other interpreters can still run main.
		Format::Chrp => writeln!(
			output,
			r#": ofs-run
  " ignore-output?" $find if
    execute &gt;r false " to ignore-output?" evaluate
    {main}
    r&gt; " to ignore-output?" evaluate
  else
    2drop {main}
  then
;
ofs-run
</BOOT-SCRIPT>
</CHRP-BOOT>"#
		),
	}
	.expect("writing to String");
	Ok(output)
}
