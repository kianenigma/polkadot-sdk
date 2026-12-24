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

use super::composite_helper;
use crate::construct_runtime::Pallet;
use proc_macro2::TokenStream;
use quote::quote;

/// Generates `RuntimeReferenceReason`, which aggregates the `ReferenceReason` of all pallets.
pub fn expand_outer_reference_reason(pallet_decls: &[Pallet], scrate: &TokenStream) -> TokenStream {
	let mut conversion_fns = Vec::new();
	let mut variants = Vec::new();
	let mut names = Vec::new();
	let mut counts = Vec::new();
	for decl in pallet_decls {
		if decl.find_part("ReferenceReason").is_some() {
			let name = &decl.name;
			let path = &decl.path;
			let instance = decl.instance.as_ref();

			conversion_fns.push(composite_helper::expand_conversion_fn(
				"ReferenceReason",
				path,
				instance,
				name,
			));
			variants.push(composite_helper::expand_variant(
				"ReferenceReason",
				decl.index,
				path,
				instance,
				name,
			));
			let reason = match instance {
				Some(instance) => quote!(#path::ReferenceReason<#path::#instance>),
				None => quote!(#path::ReferenceReason),
			};
			counts.push(quote!(<#reason as #scrate::traits::VariantCount>::VARIANT_COUNT));
			names.push(name);
		}
	}

	quote! {
		/// A named reason for referencing an account.
		#[derive(
			Copy, Clone, Eq, PartialEq,
			#scrate::__private::codec::Encode,
			#scrate::__private::codec::Decode,
			#scrate::__private::codec::DecodeWithMemTracking,
			#scrate::__private::codec::MaxEncodedLen,
			#scrate::__private::scale_info::TypeInfo,
			#scrate::__private::Debug,
		)]
		pub enum RuntimeReferenceReason {
			#( #variants )*
		}

		impl #scrate::traits::VariantCount for RuntimeReferenceReason {
			const VARIANT_COUNT: u32 = 0 #( + #counts )*;
		}

		impl #scrate::traits::AccountReference for RuntimeReferenceReason {
			fn kind(&self) -> #scrate::traits::ReferenceKind {
				match *self {
					#( Self::#names(ref inner) => #scrate::traits::AccountReference::kind(inner), )*
				}
			}

			#[allow(unused_mut, unused_variables, unused_assignments)]
			fn index(&self) -> u32 {
				let mut offset = 0u32;
				#(
					if let Self::#names(inner) = self {
						return offset + #scrate::traits::AccountReference::index(inner);
					}
					offset += #counts;
				)*
				offset
			}

			#[allow(unused_mut, unused_variables, unused_assignments)]
			fn from_index(index: u32) -> Option<Self> {
				let mut index = index;
				#(
					if index < #counts {
						return #scrate::traits::AccountReference::from_index(index).map(Self::#names);
					}
					index -= #counts;
				)*
				None
			}
		}

		#( #conversion_fns )*
	}
}
