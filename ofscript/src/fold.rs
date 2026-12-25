// SPDX-License-Identifier: GPL-2.0-only

use self::Value::{Bool, Cell, Str};
use crate::{Ty, decl::parse_type};
use std::collections::BTreeMap;
use syn::{BinOp, Error, Expr, Ident, ItemConst, Lit, Result, UnOp, spanned::Spanned};

#[derive(Clone)]
pub(crate) enum Value {
	Cell { bits: i32, hex: bool },
	Bool(bool),
	Str(String),
}

impl Value {
	pub fn ty(&self) -> Ty {
		match self {
			Self::Cell { .. } => Ty::Cell,
			Self::Bool(_) => Ty::Bool,
			Self::Str(_) => Ty::Str,
		}
	}

	fn cell(bits: i32) -> Self {
		Self::Cell { bits, hex: false }
	}

	fn literal(lit: &Lit) -> Result<Self> {
		Ok(match lit {
			Lit::Int(n) if n.suffix().is_empty() => Self::Cell {
				bits: n.base10_parse::<u32>()? as i32,
				hex: n.to_string().starts_with("0x"),
			},
			Lit::Char(c) if c.suffix().is_empty() => Self::cell(c.value() as i32),
			Lit::Byte(b) if b.suffix().is_empty() => Self::cell(i32::from(b.value())),
			Lit::Bool(b) => Self::Bool(b.value),
			Lit::Str(s) if s.suffix().is_empty() => Self::Str(s.value()),
			_ => {
				return Err(Error::new_spanned(
					lit,
					"expected an unsuffixed 32-bit integer, character, byte, bool or string",
				));
			}
		})
	}
}

pub(crate) type Declarations<'a> = BTreeMap<String, Option<&'a ItemConst>>;

pub(crate) fn resolve(mut declarations: Declarations) -> Result<BTreeMap<String, Value>> {
	let mut constants = BTreeMap::new();
	let ids: Vec<_> = declarations
		.values()
		.flatten()
		.map(|item| &item.ident)
		.collect();
	for id in ids {
		resolve_one(id, &mut declarations, &mut constants)?;
	}
	Ok(constants)
}

fn resolve_one(
	id: &Ident,
	declarations: &mut Declarations,
	constants: &mut BTreeMap<String, Value>,
) -> Result<Value> {
	let name = id.to_string();
	if let Some(value) = constants.get(&name) {
		return Ok(value.clone());
	}
	// A declaration taken but not yet resolved is on the current path.
	let item = declarations
		.get_mut(&name)
		.ok_or_else(|| Error::new(id.span(), format!("unknown constant `{id}`")))?
		.take()
		.ok_or_else(|| Error::new(id.span(), format!("cyclic constant `{id}`")))?;
	let value = eval(&item.expr, Mode::Constant, &mut |other| {
		resolve_one(other, declarations, constants).map(Some)
	})?
	.ok_or_else(|| Error::new_spanned(&item.expr, "expected a constant expression"))?;
	value.ty().check(parse_type(&item.ty)?, item.expr.span())?;
	constants.insert(name, value.clone());
	Ok(value)
}

#[derive(Clone, Copy)]
enum Mode {
	Constant,
	Runtime,
	Skipped,
}

pub(crate) fn expression(
	expr: &Expr,
	lookup: impl Fn(&Ident) -> Option<Value>,
) -> Result<Option<Value>> {
	eval(expr, Mode::Runtime, &mut |id| Ok(lookup(id)))
}

fn eval(
	expr: &Expr,
	mode: Mode,
	lookup: &mut impl FnMut(&Ident) -> Result<Option<Value>>,
) -> Result<Option<Value>> {
	match expr {
		Expr::Lit(l) => Value::literal(&l.lit).map(Some),
		Expr::Path(path) => lookup(path.path.require_ident()?),
		Expr::Paren(p) => eval(&p.expr, mode, lookup),
		Expr::Unary(u) => Ok(match (&u.op, eval(&u.expr, mode, lookup)?) {
			(UnOp::Neg(_), Some(Cell { bits, .. })) => Some(Value::cell(bits.wrapping_neg())),
			(UnOp::Not(_), Some(Cell { bits, .. })) => Some(Value::cell(!bits)),
			(UnOp::Not(_), Some(Bool(b))) => Some(Bool(!b)),
			_ => None,
		}),
		Expr::Binary(b) => {
			let Some(left) = eval(&b.left, mode, lookup)? else {
				return Ok(None);
			};
			// Even a short-circuited operand must type-check. If it is impure,
			// let the normal emitter handle the entire logical expression.
			let right_mode = match (&b.op, &left) {
				(BinOp::And(_), Bool(false)) | (BinOp::Or(_), Bool(true)) => Mode::Skipped,
				_ => mode,
			};
			let Some(right) = eval(&b.right, right_mode, lookup)? else {
				return Ok(None);
			};
			binary(left, &b.op, right, mode)
		}
		_ => Ok(None),
	}
}

fn binary(left: Value, op: &BinOp, right: Value, mode: Mode) -> Result<Option<Value>> {
	let (a, b) = match (left, right) {
		(Cell { bits: a, .. }, Cell { bits: b, .. }) => (a, b),
		(Bool(a), Bool(b)) => {
			return Ok(match op {
				BinOp::And(_) => Some(Bool(a && b)),
				BinOp::Or(_) => Some(Bool(a || b)),
				BinOp::Eq(_) => Some(Bool(a == b)),
				BinOp::Ne(_) => Some(Bool(a != b)),
				_ => None,
			});
		}
		(Str(a), Str(b)) => {
			return Ok(match op {
				BinOp::Eq(_) => Some(Bool(a == b)),
				BinOp::Ne(_) => Some(Bool(a != b)),
				_ => None,
			});
		}
		_ => return Ok(None),
	};

	let result = match op {
		BinOp::Add(_) => Some(a.wrapping_add(b)),
		BinOp::Sub(_) => Some(a.wrapping_sub(b)),
		BinOp::Mul(_) => Some(a.wrapping_mul(b)),
		BinOp::Div(_) => a.checked_div(b),
		BinOp::Rem(_) => a.checked_rem(b),
		BinOp::BitAnd(_) => Some(a & b),
		BinOp::BitOr(_) => Some(a | b),
		BinOp::BitXor(_) => Some(a ^ b),
		BinOp::Shl(_) => a.checked_shl(b as u32),
		BinOp::Shr(_) => (a as u32).checked_shr(b as u32).map(|n| n as i32),
		BinOp::Eq(_) => return Ok(Some(Bool(a == b))),
		BinOp::Ne(_) => return Ok(Some(Bool(a != b))),
		BinOp::Lt(_) => return Ok(Some(Bool(a < b))),
		BinOp::Le(_) => return Ok(Some(Bool(a <= b))),
		BinOp::Gt(_) => return Ok(Some(Bool(a > b))),
		BinOp::Ge(_) => return Ok(Some(Bool(a >= b))),
		_ => return Ok(None),
	};
	match (result, mode) {
		(Some(n), _) => Ok(Some(Value::cell(n))),
		(None, Mode::Constant) => {
			let cause = match op {
				BinOp::Shl(_) | BinOp::Shr(_) => "shift count outside 0..32",
				_ if b == 0 => "division by zero",
				_ => "signed division overflow",
			};
			Err(Error::new_spanned(
				op,
				format!("{cause} in constant expression"),
			))
		}
		// Never introduce a fault on a path that may not run.
		(None, Mode::Runtime) => Ok(None),
		// Only the type matters to an already short-circuited operand.
		(None, Mode::Skipped) => Ok(Some(Value::cell(0))),
	}
}
