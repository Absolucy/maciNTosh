// SPDX-License-Identifier: GPL-2.0-only

use crate::{
	Format,
	Ty::{self, Bool, Cell, Never, Str, Unit},
	decl::{Function, Symbols, binding, parse_type},
	fold,
	forth::{self, Forth, literal},
};
use std::{collections::BTreeSet, fmt::Write};
use syn::{
	BinOp, Block, Error, Expr, ExprBinary, ExprCall, ExprIf, Ident, Local, Pat, PatIdent, Result,
	Stmt, UnOp, spanned::Spanned,
};

pub(crate) struct Definition {
	pub text: String,
	pub calls: Vec<Ident>,
	pub helpers: BTreeSet<&'static str>,
}

struct Slot {
	name: Ident,
	ty: Ty,
	mutable: bool,
	word: String,
}

impl Slot {
	fn store(&self, out: &mut Forth) {
		if self.ty == Str {
			out.push(&format!("to {}-n", self.word));
		}
		out.push(&format!("to {}", self.word));
	}

	fn load(&self, out: &mut Forth) {
		out.push(&self.word);
		if self.ty == Str {
			out.push(&format!("{}-n", self.word));
		}
	}
}

struct Body<'a> {
	symbols: &'a Symbols<'a>,
	function: &'a Function<'a>,
	format: Format,
	locals: Vec<Slot>,
	next_slot: usize,
	// Temporaries below the expression being evaluated, excluding the
	// caller's stack. An early return must discard exactly these cells.
	pending: usize,
	def: Definition,
	out: Forth,
}

pub(crate) fn compile(
	symbols: &Symbols,
	function: &Function,
	block: &Block,
	format: Format,
) -> Result<Definition> {
	let mut body = Body {
		symbols,
		function,
		format,
		locals: Vec::new(),
		next_slot: 0,
		pending: 0,
		def: Definition {
			text: String::new(),
			calls: Vec::new(),
			helpers: BTreeSet::new(),
		},
		out: Forth::new(format),
	};
	body.out.push(&format!(": {}", function.word));
	body.out.indent = 1;
	body.out.newline();
	// Calls evaluate left to right, so pop the last parameter first.
	for (id, ty) in function.params.iter().rev() {
		body.declare(id, *ty);
	}
	body.out.newline();
	body.block(block)?.check(function.result, block.span())?;
	body.out.indent = 0;
	body.out.push(";");
	body.out.newline();
	body.def.text.push_str(&body.out.text);
	Ok(body.def)
}

fn identifier(expr: &Expr) -> Result<&Ident> {
	if let Expr::Path(path) = expr
		&& let Some(id) = path.path.get_ident()
	{
		return Ok(id);
	}
	Err(Error::new_spanned(expr, "expected a simple name"))
}

impl Body<'_> {
	fn declare(&mut self, id: &PatIdent, ty: Ty) {
		let prefix = if self.format == Format::Chrp {
			self.function
				.word
				.split('-')
				.next()
				.unwrap_or(&self.function.word)
		} else {
			&self.function.word
		};
		let word = format!("{prefix}-{}", self.next_slot);
		self.next_slot += 1;
		writeln!(self.def.text, "0 value {word}").expect("writing to String");
		if ty == Str {
			writeln!(self.def.text, "0 value {word}-n").expect("writing to String");
		}
		let slot = Slot {
			name: id.ident.clone(),
			ty,
			mutable: id.mutability.is_some(),
			word,
		};
		slot.store(&mut self.out);
		self.locals.push(slot);
	}

	fn local(&mut self, local: &Local) -> Result<()> {
		let Some(init) = &local.init else {
			return Err(Error::new_spanned(local, "let requires an initializer"));
		};
		if init.diverge.is_some() {
			return Err(Error::new_spanned(local, "let-else is unsupported"));
		}
		let ty = self.expr(&init.expr)?;
		if ty.cells() == 0 {
			return Err(Error::new_spanned(
				&init.expr,
				"initializer must produce a value",
			));
		}
		let pat = if let Pat::Type(p) = &local.pat {
			ty.check(parse_type(&p.ty)?, init.expr.span())?;
			&p.pat
		} else {
			&local.pat
		};
		self.declare(binding(pat)?, ty);
		Ok(())
	}

	fn block(&mut self, block: &Block) -> Result<Ty> {
		let start = self.locals.len();
		let mut result = Unit;
		for (i, stmt) in block.stmts.iter().enumerate() {
			if result == Never {
				return Err(Error::new_spanned(
					stmt,
					"unreachable statement after return",
				));
			}
			match stmt {
				Stmt::Local(local) => self.local(local)?,
				Stmt::Expr(expr, semi) => {
					let ty = self.expr(expr)?;
					if ty == Never || (semi.is_none() && i + 1 == block.stmts.len()) {
						result = ty;
					} else if semi.is_none() {
						ty.check(Unit, expr.span())?;
					} else {
						match ty {
							Cell | Bool => self.out.push("drop"),
							Str => self.out.push("2drop"),
							Unit | Never => {}
						}
					}
				}
				_ => {
					return Err(Error::new_spanned(
						stmt,
						"expected a let binding or expression",
					));
				}
			}
			self.out.newline();
		}
		self.locals.truncate(start);
		Ok(result)
	}

	fn expr(&mut self, expr: &Expr) -> Result<Ty> {
		if let Some(value) = fold::expression(expr, |id| {
			if self.locals.iter().any(|slot| slot.name == *id) {
				return None;
			}
			self.symbols.constants.get(&id.to_string()).cloned()
		})? {
			self.out.push(&literal(&value, expr.span())?);
			return Ok(value.ty());
		}
		match expr {
			Expr::Path(_) => {
				let id = identifier(expr)?;
				let Some(slot) = self.locals.iter().rev().find(|s| s.name == *id) else {
					return Err(Error::new(id.span(), format!("unknown binding `{id}`")));
				};
				slot.load(&mut self.out);
				Ok(slot.ty)
			}
			Expr::Paren(p) => self.expr(&p.expr),
			Expr::Tuple(t) if t.elems.is_empty() => Ok(Unit),
			Expr::Block(b) if b.label.is_none() => self.block(&b.block),
			Expr::Unary(u) => {
				let ty = self.expr(&u.expr)?;
				self.out.push(match (&u.op, ty) {
					(UnOp::Neg(_), Cell) => "negate",
					(UnOp::Not(_), Cell) => "invert",
					(UnOp::Not(_), Bool) => "0=",
					_ => return Err(Error::new_spanned(u, "invalid unary operation")),
				});
				Ok(ty)
			}
			Expr::Binary(bin) => self.binary(bin),
			Expr::Assign(a) => self.assign(&a.left, &a.right, None),
			Expr::Call(call) => self.call(call),
			Expr::Return(ret) => {
				let pending = std::mem::take(&mut self.pending);
				for _ in 0..pending {
					self.out.push("drop");
				}
				let ty = match &ret.expr {
					Some(value) => self.expr(value)?,
					None => Unit,
				};
				ty.check(self.function.result, ret.span())?;
				self.out.push("exit");
				self.pending = pending;
				Ok(Never)
			}
			Expr::If(branch) => self.branch(branch),
			Expr::While(w) if w.label.is_none() => {
				self.out.push("begin");
				self.expr(&w.cond)?.check(Bool, w.cond.span())?;
				self.out.push("while");
				self.out.newline();
				self.out.indent += 1;
				self.block(&w.body)?.check(Unit, w.body.span())?;
				self.out.indent -= 1;
				self.out.push("repeat");
				Ok(Unit)
			}
			_ => Err(Error::new_spanned(expr, "unsupported expression")),
		}
	}

	fn branch(&mut self, branch: &ExprIf) -> Result<Ty> {
		self.expr(&branch.cond)?.check(Bool, branch.cond.span())?;
		self.out.push("if");
		self.out.newline();
		self.out.indent += 1;
		let left = self.block(&branch.then_branch)?;
		self.out.indent -= 1;
		let right = if let Some((_, other)) = &branch.else_branch {
			self.out.push("else");
			self.out.newline();
			self.out.indent += 1;
			let ty = self.expr(other)?;
			self.out.indent -= 1;
			ty
		} else {
			Unit
		};
		self.out.push("then");
		if right == Never {
			return Ok(left);
		}
		left.check(right, branch.then_branch.span())?;
		Ok(right)
	}

	fn assign(&mut self, left: &Expr, right: &Expr, op: Option<&str>) -> Result<Ty> {
		let id = identifier(left)?;
		let Some(index) = self.locals.iter().rposition(|s| s.name == *id) else {
			return Err(Error::new(id.span(), format!("unknown local `{id}`")));
		};
		let slot = &self.locals[index];
		if !slot.mutable {
			return Err(Error::new(
				id.span(),
				format!("cannot assign to immutable `{id}`"),
			));
		}
		let ty = slot.ty;
		if op.is_some() {
			ty.check(Cell, id.span())?;
			slot.load(&mut self.out);
			self.pending += 1;
		}
		self.expr(right)?.check(ty, right.span())?;
		if let Some(word) = op {
			self.pending -= 1;
			self.out.push(word);
		}
		self.locals[index].store(&mut self.out);
		Ok(Unit)
	}

	fn binary(&mut self, bin: &ExprBinary) -> Result<Ty> {
		let op = &bin.op;
		let (word, result) = match op {
			BinOp::Add(_) => ("+", Cell),
			BinOp::AddAssign(_) => ("+", Unit),
			BinOp::Sub(_) => ("-", Cell),
			BinOp::SubAssign(_) => ("-", Unit),
			BinOp::Mul(_) => ("*", Cell),
			BinOp::MulAssign(_) => ("*", Unit),
			// Native / rounds differently on Apple OF and OpenBIOS.
			// sm/rem truncates toward zero on both.
			BinOp::Div(_) => ("swap s>d rot sm/rem nip", Cell),
			BinOp::DivAssign(_) => ("swap s>d rot sm/rem nip", Unit),
			BinOp::Rem(_) => ("swap s>d rot sm/rem drop", Cell),
			BinOp::RemAssign(_) => ("swap s>d rot sm/rem drop", Unit),
			BinOp::BitAnd(_) => ("and", Cell),
			BinOp::BitAndAssign(_) => ("and", Unit),
			BinOp::BitOr(_) => ("or", Cell),
			BinOp::BitOrAssign(_) => ("or", Unit),
			BinOp::BitXor(_) => ("xor", Cell),
			BinOp::BitXorAssign(_) => ("xor", Unit),
			BinOp::Shl(_) => ("lshift", Cell),
			BinOp::ShlAssign(_) => ("lshift", Unit),
			BinOp::Shr(_) => ("rshift", Cell),
			BinOp::ShrAssign(_) => ("rshift", Unit),
			BinOp::Eq(_) => ("=", Bool),
			BinOp::Ne(_) => ("<>", Bool),
			BinOp::Lt(_) => ("<", Bool),
			BinOp::Le(_) => ("<=", Bool),
			BinOp::Gt(_) => (">", Bool),
			BinOp::Ge(_) => (">=", Bool),
			BinOp::And(_) | BinOp::Or(_) => {
				self.expr(&bin.left)?.check(Bool, bin.left.span())?;
				let and = matches!(op, BinOp::And(_));
				self.out.push(if and { "if" } else { "if true else" });
				self.expr(&bin.right)?.check(Bool, bin.right.span())?;
				self.out.push(if and { "else false then" } else { "then" });
				return Ok(Bool);
			}
			_ => return Err(Error::new_spanned(op, "unsupported operator")),
		};
		if result == Unit {
			return self.assign(&bin.left, &bin.right, Some(word));
		}
		let lhs = self.expr(&bin.left)?;
		if !(matches!(lhs, Bool | Str) && matches!(op, BinOp::Eq(_) | BinOp::Ne(_))) {
			lhs.check(Cell, bin.left.span())?;
		}
		self.pending += lhs.cells();
		self.expr(&bin.right)?.check(lhs, bin.right.span())?;
		self.pending -= lhs.cells();
		if lhs == Str {
			self.def.helpers.insert(forth::STR_EQ);
			self.out.push("ofs-str=");
			if matches!(op, BinOp::Ne(_)) {
				self.out.push("0=");
			}
		} else {
			self.out.push(word);
		}
		Ok(result)
	}

	fn call(&mut self, call: &ExprCall) -> Result<Ty> {
		let id = identifier(&call.func)?;
		let name = id.to_string();
		if self.locals.iter().any(|s| s.name == *id) {
			return Err(Error::new_spanned(id, "a local binding cannot be called"));
		}
		if matches!(name.as_str(), "print" | "println") {
			for arg in &call.args {
				let ty = self.expr(arg)?;
				self.out.push(match ty {
					Str => "type",
					Cell => {
						self.def.helpers.insert(forth::DECIMAL);
						"ofs-dec"
					}
					Bool => r#"if ." true" else ." false" then"#,
					Unit | Never => {
						return Err(Error::new_spanned(arg, "expected a printable value"));
					}
				});
			}
			if name == "println" {
				self.out.push("cr");
			}
			return Ok(Unit);
		}
		if let Some((params, result, words, helper)) = crate::stdlib::builtin(&name) {
			self.args(call, params.iter().copied())?;
			if let Some(definition) = helper {
				self.def.helpers.insert(definition);
			}
			self.out.push(words);
			return Ok(result);
		}
		let Some(function) = self.symbols.functions.get(&name) else {
			return Err(Error::new(id.span(), format!("unknown function `{id}`")));
		};
		self.args(call, function.params.iter().map(|(_, ty)| *ty))?;
		self.def.calls.push(id.clone());
		self.out.push(&function.word);
		Ok(function.result)
	}

	fn args(&mut self, call: &ExprCall, params: impl ExactSizeIterator<Item = Ty>) -> Result<()> {
		if call.args.len() != params.len() {
			return Err(Error::new_spanned(
				&call.func,
				format!(
					"expected {} argument{}, got {}",
					params.len(),
					if params.len() == 1 { "" } else { "s" },
					call.args.len()
				),
			));
		}
		let pending = self.pending;
		for (arg, ty) in call.args.iter().zip(params) {
			self.expr(arg)?.check(ty, arg.span())?;
			self.pending += ty.cells();
		}
		self.pending = pending;
		Ok(())
	}
}
