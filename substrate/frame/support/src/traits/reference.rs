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

//! Types for naming the reasons why an account must exist.

use crate::traits::VariantCount;
use codec::{Decode, Encode};

/// What a named reference means for the account it is placed on.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum ReferenceKind {
	/// Keeps the account alive. Other references may rely on it.
	Provider,
	/// Relies on the account. While it is there, the account cannot lose its last provider and is
	/// never deleted.
	Blocking,
	/// The account is created and controlled by a pallet, and only that pallet can let it go.
	///
	/// Keeps the account alive like [`ReferenceKind::Provider`], with no balance needed.
	SystemOwned {
		/// Whether items that anyone can send, such as a non-sufficient asset, may be placed on
		/// the account.
		accept_items: bool,
	},
}

impl ReferenceKind {
	/// Whether this kind keeps the account alive and can be relied on by other references.
	pub fn provides(&self) -> bool {
		matches!(self, Self::Provider | Self::SystemOwned { .. })
	}
}

/// A named reason for referencing an account.
///
/// Pallets implement [`AccountReference::kind`] for their `ReferenceReason`, which is declared with
/// [`composite_enum`](crate::pallet_macros::composite_enum). The runtime macros aggregate these into
/// `RuntimeReferenceReason`.
pub trait AccountReference: VariantCount + Encode + Decode + Copy + Eq {
	/// What this reference means for the account.
	fn kind(&self) -> ReferenceKind;

	/// The position of this reason among all reasons of its type.
	fn index(&self) -> u32 {
		self.using_encoded(|encoded| encoded.first().copied().unwrap_or_default())
			.into()
	}

	/// The inverse of [`AccountReference::index`].
	fn from_index(index: u32) -> Option<Self> {
		let index = u8::try_from(index).ok()?;
		Self::decode(&mut &[index][..]).ok()
	}
}

impl AccountReference for () {
	fn kind(&self) -> ReferenceKind {
		ReferenceKind::Blocking
	}

	fn from_index(_: u32) -> Option<Self> {
		None
	}
}

/// Handles the data that is left in an account when the account is deleted.
pub trait OnAccountDataDropped<AccountId, AccountData> {
	/// Whether left over data is handled.
	///
	/// If `false`, then whoever owns the data must not leave any behind that has a value.
	const ENABLED: bool;

	/// The account `who` was deleted while it contained `data`.
	///
	/// Called after the account is removed from storage.
	fn on_account_data_dropped(who: &AccountId, data: AccountData);
}

impl<AccountId, AccountData> OnAccountDataDropped<AccountId, AccountData> for () {
	const ENABLED: bool = false;

	fn on_account_data_dropped(_: &AccountId, _: AccountData) {}
}
