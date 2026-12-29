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
	///
	/// Example: the balance is at least the existential deposit.
	Provider,
	/// Keeps the account alive, but only pays for itself, so [`ReferenceKind::EvictableConsumer`]
	/// references cannot rely on it.
	///
	/// An account can have many of them for the same reason. Example: the balance of a sufficient
	/// asset.
	Sufficient,
	/// Relies on the account, on behalf of the account or of the chain. As long as it is there,
	/// the account cannot lose its last provider.
	///
	/// Example: a held balance, or registered session keys.
	BlockingConsumer,
	/// Relies on the account, but anyone can place it there, and it can be removed if need be.
	///
	/// An account can have many of them for the same reason, up to a limit. Example: the balance
	/// of a non-sufficient asset.
	EvictableConsumer,
	/// The account is created and controlled by a pallet, and only that pallet can let it go.
	///
	/// Example: the pot of a crowdloan.
	SystemProvider {
		/// Whether [`ReferenceKind::EvictableConsumer`] references can be placed on the account.
		accept_evictable: bool,
	},
}

impl ReferenceKind {
	/// Whether this keeps the account alive, and any other reference can rely on it.
	///
	/// An account which is owned by the system does not need a balance to exist. It can still have
	/// a held balance or assets, and those need something to rely on.
	pub fn is_provider(&self) -> bool {
		match self {
			Self::Provider | Self::SystemProvider { .. } => true,
			Self::Sufficient | Self::BlockingConsumer | Self::EvictableConsumer => false,
		}
	}

	/// Whether this relies on the account.
	pub fn relies_on_account(&self) -> bool {
		match self {
			Self::BlockingConsumer | Self::EvictableConsumer => true,
			Self::Provider | Self::SystemProvider { .. } | Self::Sufficient => false,
		}
	}

	/// Whether an account can have more than one reference for the same reason.
	pub fn is_counted(&self) -> bool {
		match self {
			Self::Sufficient | Self::EvictableConsumer => true,
			Self::Provider | Self::BlockingConsumer | Self::SystemProvider { .. } => false,
		}
	}
}

/// A named reason for referencing an account.
///
/// Pallets implement [`AccountReference::kind`] for their `ReferenceReason`, which is declared with
/// [`composite_enum`](crate::pallet_macros::composite_enum). The runtime macros aggregate these into
/// `RuntimeReferenceReason`, just like `RuntimeHoldReason`. For a runtime with a few pallets, the
/// result looks like this:
///
/// ```ignore
/// pub enum RuntimeReferenceReason {
/// 	#[codec(index = 10)]
/// 	Balances(pallet_balances::ReferenceReason),
/// 	#[codec(index = 22)]
/// 	Session(pallet_session::ReferenceReason),
/// 	#[codec(index = 50)]
/// 	Assets(pallet_assets::ReferenceReason),
/// }
///
/// impl From<pallet_session::ReferenceReason> for RuntimeReferenceReason { .. }
/// // ..and so on for the others.
///
/// impl AccountReference for RuntimeReferenceReason {
/// 	fn kind(&self) -> ReferenceKind {
/// 		match self {
/// 			Self::Balances(reason) => reason.kind(),
/// 			Self::Session(reason) => reason.kind(),
/// 			Self::Assets(reason) => reason.kind(),
/// 		}
/// 	}
/// }
/// ```
///
/// An account then has, for example, `Balances(ExistentialDeposit)`, `Session(Keys)`, and
/// `Assets(Asset)` three times.
pub trait AccountReference: VariantCount + Encode + Decode + Copy + Eq {
	/// What this reference means for the account.
	fn kind(&self) -> ReferenceKind;
}

impl AccountReference for () {
	fn kind(&self) -> ReferenceKind {
		ReferenceKind::BlockingConsumer
	}
}
