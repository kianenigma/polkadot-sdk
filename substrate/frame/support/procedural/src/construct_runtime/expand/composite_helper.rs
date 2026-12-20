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
// limitations under the License

use crate::construct_runtime::Pallet;
use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote};

/// What an aggregate composite enum derives and implements.
pub(crate) struct Aggregate {
	/// The name of the pallet enums, e.g. `HoldReason`. The aggregate is `Runtime` + this.
	pub name: &'static str,
	/// The docs of the aggregate.
	pub doc: &'static str,
	/// Whether the aggregate is `Copy`, which then needs every pallet enum to be `Copy`.
	pub copy: bool,
	/// Whether the aggregate implements `VariantCount`, which then needs every pallet enum to
	/// implement it, so to have no fields.
	pub variant_count: bool,
}

/// Expands the aggregate of the pallet enums `aggregate.name`: one variant per pallet that has
/// one, at the index of the pallet, and a `From` impl for each.
pub(crate) fn expand_aggregate(
	aggregate: Aggregate,
	runtime: &Ident,
	pallet_decls: &[Pallet],
	scrate: &TokenStream,
) -> TokenStream {
	let Aggregate { name, doc, copy, variant_count } = aggregate;
	let composite_name = format_ident!("{}", name);
	let runtime_composite_name = format_ident!("Runtime{}", name);

	let mut variants = Vec::new();
	let mut conversion_fns = Vec::new();
	let mut variant_counts = Vec::new();
	for decl in pallet_decls {
		let Some(part) = decl.find_part(name) else { continue };
		let variant_name = &decl.name;
		let path = &decl.path;
		let index = decl.index;

		let pallet_enum = match (decl.instance.as_ref(), !part.generics.params.is_empty()) {
			(Some(inst), true) => quote!(#path::#composite_name<#runtime, #path::#inst>),
			(None, true) => quote!(#path::#composite_name<#runtime>),
			(Some(inst), false) => quote!(#path::#composite_name<#path::#inst>),
			// An enum generic over the instance uses the default instance.
			(None, false) => quote!(#path::#composite_name),
		};

		variants.push(quote! {
			#[codec(index = #index)]
			#variant_name(#pallet_enum),
		});
		conversion_fns.push(quote! {
			impl From<#pallet_enum> for #runtime_composite_name {
				fn from(inner: #pallet_enum) -> Self {
					#runtime_composite_name::#variant_name(inner)
				}
			}
		});
		variant_counts.push(quote!(<#pallet_enum as #scrate::traits::VariantCount>::VARIANT_COUNT));
	}

	let copy = copy.then(|| quote!(Copy,));
	let variant_count = variant_count.then(|| {
		quote! {
			impl #scrate::traits::VariantCount for #runtime_composite_name {
				const VARIANT_COUNT: u32 = 0 #( + #variant_counts )*;
			}
		}
	});

	quote! {
		#[doc = #doc]
		#[derive(
			#copy Clone, Eq, PartialEq,
			#scrate::__private::codec::Encode,
			#scrate::__private::codec::Decode,
			#scrate::__private::codec::DecodeWithMemTracking,
			#scrate::__private::codec::MaxEncodedLen,
			#scrate::__private::scale_info::TypeInfo,
			#scrate::__private::Debug,
		)]
		pub enum #runtime_composite_name {
			#( #variants )*
		}

		#variant_count

		#( #conversion_fns )*
	}
}
