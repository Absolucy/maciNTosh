// SPDX-License-Identifier: GPL-2.0-only

use clap::Parser;
use color_eyre::eyre::{Result, WrapErr, ensure, eyre};
use ofscript::{Format, compile, compile_chrp};
use std::{
	fs,
	io::{self, Write},
	path::PathBuf,
	process::ExitCode,
};

#[derive(Parser)]
#[command(version, about)]
struct Args {
	/// Script containing fn main()
	input: PathBuf,
	/// Write to this file instead of stdout
	#[arg(short, long)]
	output: Option<PathBuf>,
	/// Wrap the program in a CHRP boot script for New World Macs
	#[arg(long)]
	chrp: bool,
	/// Custom <DESCRIPTION> text for --chrp output
	#[arg(long, requires = "chrp")]
	description: Option<String>,
}

fn main() -> ExitCode {
	match run(Args::parse()) {
		Ok(()) => ExitCode::SUCCESS,
		Err(error) => {
			eprintln!("{error:#}");
			ExitCode::FAILURE
		}
	}
}

fn run(args: Args) -> Result<()> {
	let path = args.input.display();
	let source = fs::read_to_string(&args.input).wrap_err_with(|| format!("reading {path}"))?;
	let program = match (&args.description, args.chrp) {
		(Some(desc), true) => compile_chrp(&source, desc),
		(None, true) => compile(&source, Format::Chrp),
		(_, false) => compile(&source, Format::Forth),
	}
	.map_err(|error| {
		let pos = error.span().start();
		let line = source
			.lines()
			.nth(pos.line.saturating_sub(1))
			.unwrap_or_default();
		let padding: String = line
			.chars()
			.take(pos.column)
			.map(|c| if c == '\t' { '\t' } else { ' ' })
			.collect();
		eyre!(
			"{path}:{}:{}: {error}\n{line}\n{padding}^",
			pos.line,
			pos.column + 1
		)
	})?;
	if let Some(output) = args.output {
		ensure!(
			!output.try_exists()? || !same_file::is_same_file(&args.input, &output)?,
			"input and output must be different files"
		);
		fs::write(&output, program).wrap_err_with(|| format!("writing {}", output.display()))?;
	} else {
		io::stdout().lock().write_all(program.as_bytes())?;
	}
	Ok(())
}
