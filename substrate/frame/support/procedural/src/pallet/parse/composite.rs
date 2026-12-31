// This file is part of Substrate.

// Copyright (C) Parity Technologies (UK) Ltd.
// SPDX-License-Identifier: Apache-2.0

// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// 	http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

use super::helper;
use quote::ToTokens;
use syn::spanned::Spanned;

pub mod keyword {
	use super::*;

	syn::custom_keyword!(FreezeReason);
	syn::custom_keyword!(HoldReason);
	syn::custom_keyword!(LockId);
	syn::custom_keyword!(SlashReason);
	syn::custom_keyword!(Task);
	syn::custom_keyword!(FlowLane);

	pub enum CompositeKeyword {
		FreezeReason(FreezeReason),
		HoldReason(HoldReason),
		LockId(LockId),
		SlashReason(SlashReason),
		Task(Task),
		FlowLane(FlowLane),
	}

	impl ToTokens for CompositeKeyword {
		fn to_tokens(&self, tokens: &mut proc_macro2::TokenStream) {
			use CompositeKeyword::*;
			match self {
				FreezeReason(inner) => inner.to_tokens(tokens),
				HoldReason(inner) => inner.to_tokens(tokens),
				LockId(inner) => inner.to_tokens(tokens),
				SlashReason(inner) => inner.to_tokens(tokens),
				Task(inner) => inner.to_tokens(tokens),
				FlowLane(inner) => inner.to_tokens(tokens),
			}
		}
	}

	impl syn::parse::Parse for CompositeKeyword {
		fn parse(input: syn::parse::ParseStream) -> syn::Result<Self> {
			let lookahead = input.lookahead1();
			if lookahead.peek(FreezeReason) {
				Ok(Self::FreezeReason(input.parse()?))
			} else if lookahead.peek(HoldReason) {
				Ok(Self::HoldReason(input.parse()?))
			} else if lookahead.peek(LockId) {
				Ok(Self::LockId(input.parse()?))
			} else if lookahead.peek(SlashReason) {
				Ok(Self::SlashReason(input.parse()?))
			} else if lookahead.peek(Task) {
				Ok(Self::Task(input.parse()?))
			} else if lookahead.peek(FlowLane) {
				Ok(Self::FlowLane(input.parse()?))
			} else {
				Err(lookahead.error())
			}
		}
	}

	impl std::fmt::Display for CompositeKeyword {
		fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
			use CompositeKeyword::*;
			write!(
				f,
				"{}",
				match self {
					FreezeReason(_) => "FreezeReason",
					HoldReason(_) => "HoldReason",
					Task(_) => "Task",
					LockId(_) => "LockId",
					SlashReason(_) => "SlashReason",
					FlowLane(_) => "FlowLane",
				}
			)
		}
	}
}

pub struct CompositeDef {
	/// The composite keyword used (contains span).
	pub composite_keyword: keyword::CompositeKeyword,
	/// Name of the associated type.
	pub ident: syn::Ident,
	/// Type parameters and where clause attached to a declaration of the pallet::composite_enum.
	pub generics: syn::Generics,
	/// The span of the pallet::composite_enum attribute.
	pub attr_span: proc_macro2::Span,
	/// Variant count of the pallet::composite_enum, or `None` if a variant has fields. The values
	/// of such an enum cannot be counted, so it does not implement `VariantCount`.
	pub variant_count: Option<u32>,
	/// Whether the enum is generic over the pallet's `T`, as in `HoldReason<T: Config>`.
	pub is_generic: bool,
}

impl CompositeDef {
	pub fn try_from(
		attr_span: proc_macro2::Span,
		scrate: &syn::Path,
		item: &mut syn::Item,
	) -> syn::Result<Self> {
		let syn::Item::Enum(item) = item else {
			return Err(syn::Error::new(
				item.span(),
				"Invalid pallet::composite_enum, expected enum item",
			));
		};

		if !matches!(item.vis, syn::Visibility::Public(_)) {
			let msg = format!("Invalid pallet::composite_enum, `{}` must be public", item.ident);
			return Err(syn::Error::new(item.span(), msg));
		}

		// Variants can have fields. The aggregate enum puts the whole pallet enum in one variant,
		// so this adds one level of data, as in `RuntimeHoldReason::Pallet(HoldReason::A(1))`.
		let has_fields = item.variants.iter().any(|v| !matches!(v.fields, syn::Fields::Unit));

		// Either no generics, `I: 'static = ()`, or the generics of the pallet, as in events.
		let (is_generic, instance) = match item.generics.params.first() {
			None => (false, None),
			Some(syn::GenericParam::Type(param)) if param.ident == "I" => {
				helper::check_config_def_gen(&item.generics, item.ident.span())?;
				(false, Some(quote::quote!(I)))
			},
			Some(_) => {
				let usage = helper::check_type_def_gen(&item.generics, item.ident.span())?;
				(true, usage.has_instance.then(|| quote::quote!(I)))
			},
		};

		let has_derive_attr = item.attrs.iter().any(|attr| {
			if let syn::Meta::List(syn::MetaList { path, .. }) = &attr.meta {
				path.get_ident().map(|ident| ident == "derive").unwrap_or(false)
			} else {
				false
			}
		});

		if !has_derive_attr {
			// A field may not be `Copy`, and `T` is not `Clone` or `Debug` in general.
			let copy = (!has_fields).then(|| quote::quote!(Copy,));
			let derive_attr: syn::Attribute = if is_generic {
				syn::parse_quote! {
					#[derive(
						#scrate::CloneNoBound,
						#scrate::EqNoBound,
						#scrate::PartialEqNoBound,
						#scrate::DebugNoBound,
						#scrate::__private::codec::Encode,
						#scrate::__private::codec::Decode,
						#scrate::__private::codec::DecodeWithMemTracking,
						#scrate::__private::codec::MaxEncodedLen,
						#scrate::__private::scale_info::TypeInfo,
					)]
				}
			} else {
				syn::parse_quote! {
					#[derive(
						#copy Clone, Eq, PartialEq,
						#scrate::__private::codec::Encode,
						#scrate::__private::codec::Decode,
						#scrate::__private::codec::DecodeWithMemTracking,
						#scrate::__private::codec::MaxEncodedLen,
						#scrate::__private::scale_info::TypeInfo,
						#scrate::__private::Debug,
					)]
				}
			};
			item.attrs.push(derive_attr);
		}

		if is_generic {
			let instance = instance.iter();
			item.attrs.push(syn::parse_quote! {
				#[scale_info(skip_type_params(T #(, #instance)*))]
			});
		} else if instance.is_some() {
			item.attrs.push(syn::parse_quote! {
				#[scale_info(skip_type_params(I))]
			});
		}

		// `I` is not used otherwise.
		if let Some(instance) = &instance {
			item.variants.push(syn::parse_quote! {
				#[doc(hidden)]
				#[codec(skip)]
				__Ignore(
					::core::marker::PhantomData<#instance>,
				)
			});
		}

		let composite_keyword =
			syn::parse2::<keyword::CompositeKeyword>(item.ident.to_token_stream())?;

		Ok(CompositeDef {
			composite_keyword,
			attr_span,
			generics: item.generics.clone(),
			variant_count: (!has_fields).then(|| item.variants.len() as u32),
			ident: item.ident.clone(),
			is_generic,
		})
	}
}
