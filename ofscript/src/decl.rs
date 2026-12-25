// SPDX-License-Identifier: GPL-2.0-only

use crate::{Ty, fold, forth};
use std::collections::BTreeMap;
use syn::{
	Attribute, Block, Error, Expr, FnArg, ForeignItem, Ident, Item, Lit, Pat, PatIdent, Result,
	ReturnType, Signature, Type, spanned::Spanned, visit::Visit,
};

// syn preserves attributes without applying them. In particular we mustn't
// silently execute a statement that was hidden behind a cfg.
struct CheckAttributes(Option<Error>);

impl<'ast> Visit<'ast> for CheckAttributes {
	fn visit_attribute(&mut self, attr: &'ast Attribute) {
		if !attr.path().is_ident("doc") && self.0.is_none() {
			self.0 = Some(Error::new_spanned(attr, "unsupported attribute"));
		}
	}

	fn visit_foreign_item_fn(&mut self, f: &'ast syn::ForeignItemFn) {
		// external_word checks the attributes on the declaration itself.
		self.visit_signature(&f.sig);
	}
}

pub(crate) struct Function<'a> {
	pub name: &'a Ident,
	pub params: Vec<(&'a PatIdent, Ty)>,
	pub result: Ty,
	pub body: Option<&'a Block>,
	pub word: String,
}

#[derive(Default)]
pub(crate) struct Symbols<'a> {
	pub functions: BTreeMap<String, Function<'a>>,
	pub constants: BTreeMap<String, fold::Value>,
}

pub(crate) fn parse_type(ty: &Type) -> Result<Ty> {
	match ty {
		Type::Path(t) if t.path.is_ident("cell") => Ok(Ty::Cell),
		Type::Path(t) if t.path.is_ident("bool") => Ok(Ty::Bool),
		Type::Reference(t)
			if t.mutability.is_none()
				&& t.lifetime.is_none()
				&& matches!(t.elem.as_ref(), Type::Path(p) if p.path.is_ident("str")) =>
		{
			Ok(Ty::Str)
		}
		Type::Tuple(t) if t.elems.is_empty() => Ok(Ty::Unit),
		_ => Err(Error::new_spanned(ty, "expected cell, bool, &str or ()")),
	}
}

pub(crate) fn binding(pat: &Pat) -> Result<&PatIdent> {
	if let Pat::Ident(id) = pat
		&& id.by_ref.is_none()
		&& id.subpat.is_none()
	{
		return Ok(id);
	}
	Err(Error::new_spanned(
		pat,
		"expected a name, optionally prefixed with mut",
	))
}

fn external_word(attrs: &[Attribute], name: &Ident) -> Result<String> {
	let word = match attrs {
		[] => name.to_string(),
		[attr] if attr.path().is_ident("link_name") => {
			let meta = attr.meta.require_name_value()?;
			let Expr::Lit(syn::ExprLit {
				lit: Lit::Str(word),
				..
			}) = &meta.value
			else {
				return Err(Error::new_spanned(meta, "expected a quoted firmware word"));
			};
			word.value()
		}
		_ => {
			return Err(Error::new_spanned(
				&attrs[0],
				"expected #[link_name = \"word\"]",
			));
		}
	};
	validate_word(word, name)
}

fn validate_word(word: String, name: &Ident) -> Result<String> {
	if word.is_empty()
		|| word.len() > 31
		|| !word.bytes().all(|b| b.is_ascii_graphic())
		|| word.contains(['"', '&'])
		|| word.len() + 3 * word.matches(['<', '>']).count() > forth::LINE_LIMIT
	{
		return Err(Error::new(
			name.span(),
			"expected one ASCII firmware word up to 31 characters",
		));
	}
	Ok(word)
}

impl<'a> Symbols<'a> {
	fn check_name(&self, id: &Ident) -> Result<()> {
		let name = id.to_string();
		if self.functions.contains_key(&name)
			|| crate::stdlib::builtin(&name).is_some()
			|| matches!(name.as_str(), "print" | "println")
		{
			return Err(Error::new(
				id.span(),
				format!("duplicate or reserved name `{id}`"),
			));
		}
		Ok(())
	}

	fn function(
		&mut self,
		sig: &'a Signature,
		body: Option<&'a Block>,
		word: String,
	) -> Result<()> {
		self.check_name(&sig.ident)?;
		if sig.constness.is_some()
			|| sig.asyncness.is_some()
			|| !matches!(sig.safety, syn::Safety::Default)
			|| sig.abi.is_some()
			|| sig.variadic.is_some()
			|| !sig.generics.params.is_empty()
			|| sig.generics.where_clause.is_some()
		{
			return Err(Error::new_spanned(sig, "expected a plain fn signature"));
		}
		let mut params: Vec<(&PatIdent, Ty)> = Vec::new();
		for arg in &sig.inputs {
			let FnArg::Typed(arg) = arg else {
				return Err(Error::new_spanned(arg, "expected a named parameter"));
			};
			let id = binding(&arg.pat)?;
			let ty = parse_type(&arg.ty)?;
			if ty == Ty::Unit {
				return Err(Error::new_spanned(arg, "parameter cannot have type ()"));
			}
			if params.iter().any(|(p, _)| p.ident == id.ident) {
				return Err(Error::new_spanned(id, "duplicate parameter"));
			}
			params.push((id, ty));
		}
		let result = match &sig.output {
			ReturnType::Default => Ty::Unit,
			ReturnType::Type(_, ty) => parse_type(ty)?,
		};
		self.functions.insert(sig.ident.to_string(), Function {
			name: &sig.ident,
			params,
			result,
			body,
			word,
		});
		Ok(())
	}

	pub fn collect(file: &'a syn::File) -> Result<Self> {
		let mut check = CheckAttributes(None);
		check.visit_file(file);
		if let Some(error) = check.0 {
			return Err(error);
		}
		let mut symbols = Self::default();
		let mut declarations = fold::Declarations::new();
		for (index, item) in file.items.iter().enumerate() {
			match item {
				Item::Fn(f) => {
					// OF folds case and only guarantees short names. The index
					// distinguishes similar names even after truncation.
					let suffix: String = f
						.sig
						.ident
						.to_string()
						.chars()
						.filter(char::is_ascii_alphanumeric)
						.take(16)
						.collect();
					symbols.function(&f.sig, Some(&f.block), format!("of{index}-{suffix}"))?;
				}
				Item::Const(c) => {
					if declarations.insert(c.ident.to_string(), Some(c)).is_some() {
						return Err(Error::new(
							c.ident.span(),
							format!("duplicate constant `{}`", c.ident),
						));
					}
				}
				Item::ForeignMod(m)
					if m.abi.name.as_ref().is_some_and(|s| s.value() == "forth") =>
				{
					for f in &m.items {
						let ForeignItem::Fn(f) = f else {
							return Err(Error::new_spanned(
								f,
								"expected an external fn declaration",
							));
						};
						symbols.function(&f.sig, None, external_word(&f.attrs, &f.sig.ident)?)?;
					}
				}
				_ => {
					return Err(Error::new_spanned(
						item,
						"expected fn, const or extern \"forth\"",
					));
				}
			}
		}
		for c in declarations.values().flatten() {
			symbols.check_name(&c.ident)?;
		}
		symbols.constants = fold::resolve(declarations)?;
		let Some(main) = symbols.functions.get("main") else {
			return Err(Error::new(file.span(), "missing fn main()"));
		};
		if !main.params.is_empty() || main.result != Ty::Unit || main.body.is_none() {
			return Err(Error::new(
				main.name.span(),
				"expected fn main() with no arguments or result",
			));
		}
		Ok(symbols)
	}
}
